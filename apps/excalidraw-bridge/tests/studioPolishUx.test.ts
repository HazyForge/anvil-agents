import test from "node:test";
import assert from "node:assert/strict";

import {
  baseSnapshot,
  skipBrowser as skip,
  withStudio,
  type ApiHandler,
} from "./support/studioHarness.ts";

const MANY_WORK_ITEMS = Array.from({ length: 160 }, (_, idx) => {
  const n = idx + 1;
  const proj = n % 2 === 0 ? "anvil-agents" : "wishlist";
  return {
    project_id: proj,
    project_name: proj === "anvil-agents" ? "Anvil Agents" : "Wishlist",
    work_item_id: `wi-${n}`,
    permanent_uri: `anvil://${proj}/work/wi-${n}`,
    title: `Work item number ${n} (${proj})`,
    status: n % 3 === 0 ? "completed" : "queued",
    review_status: n % 3 === 0 ? "pending_review" : "none",
    priority: 5,
    agent_name: "agy",
    assigned_machine: null,
    evidence_count: 0,
    files_modified_count: 1,
    created_at: "2026-12-22T10:00:00Z",
    updated_at: "2026-12-22T10:05:00Z",
  };
});

const LONG_STEWARD_SUMMARY =
  "Bundled 14 completed verification summaries across anvil-agents and wishlist, hid 9 superseded duplicate alerts after operator confirmation, and retained 65 active attention items requiring follow-up before release verification completes across the cluster.";

const MANY_INBOX_ENTRIES = Array.from({ length: 65 }, (_, idx) => {
  const n = idx + 1;
  const proj = n % 3 === 0 ? "wishlist" : "anvil-agents";
  return {
    id: `entry-${n}`,
    category: "blocked_agent",
    severity: n <= 2 ? "critical" : "warning",
    title: n === 60 ? "Unique Needle Alert #60" : `Attention card #${n}`,
    summary: `Summary for card #${n} on ${proj}`,
    detail: "",
    project_id: proj,
    created_at: "2026-12-22T10:00:00Z",
    metadata: { project_name: proj === "wishlist" ? "Wishlist" : "Anvil Agents" },
    actions: [{ kind: "dismiss_inbox_entry", label: "Dismiss", style: "secondary", payload: {} }],
  };
});

test("Work Items sidebar paginates large lists and filters cleanly (Obs #8)", { skip }, async () => {
    const MANY_WITH_ACTIVE = [
      ...MANY_WORK_ITEMS,
      {
        ...MANY_WORK_ITEMS[0],
        project_id: "wishlist",
        project_name: "Wishlist",
        work_item_id: "wi-999",
        permanent_uri: "anvil://wishlist/work/wi-999",
        title: "Active urgent task",
        status: "active",
        updated_at: "2026-12-23T12:00:00Z",
      },
    ];
    const api: ApiHandler = (_method, pathname) => {
      if (pathname === "/api/work-items") return [200, { ok: true, items: MANY_WITH_ACTIVE }];
      if (pathname === "/api/checkpoints") return [200, { ok: true, checkpoints: [] }];
      return [200, {}];
    };

    await withStudio({ path: "/?view=work", api }, async (page) => {
      await page.locator('[data-testid="work-items-pagination"]').waitFor();
      assert.equal(await page.locator(".wb-master-row").count(), 50);
      // Active item sorts to the very top of page 1 ahead of older completed/queued items.
      assert.match((await page.locator(".wb-master-row").first().textContent()) ?? "", /wi-999/);
      // Filter comboboxes expose explicit accessible names.
      await page.getByLabel("Filter work items by project").waitFor();
      await page.getByLabel("Filter work items by status").waitFor();

      await page
        .locator('[data-testid="work-items-pagination"]')
        .getByRole("button", { name: "Next →" })
        .click();
      assert.equal(await page.locator(".wb-master-row").count(), 50);
      await page.getByText("51–100 of 161").waitFor();

      await page.getByPlaceholder("Search title, ID, or anvil:// URI…").fill("wi-155");
      await page.waitForFunction(() => document.querySelectorAll(".wb-master-row").length === 1);
      assert.match((await page.locator(".wb-master-row").first().textContent()) ?? "", /wi-155/);
    });
});

test(
  "Execution Inbox All Cards paginates, filters by search/project, and clarifies Steward counts + wrap (Obs #8 & #10)",
  { skip },
  async () => {
    const api: ApiHandler = (_method, pathname) => {
      if (pathname.startsWith("/api/inbox")) {
        return [
          200,
          {
            ok: true,
            inbox: {
              generated_at: "2026-12-22T10:00:00Z",
              total_count: MANY_INBOX_ENTRIES.length,
              critical_count: 2,
              counts_by_category: { blocked_agent: MANY_INBOX_ENTRIES.length },
              curated_entries: [],
              entries: MANY_INBOX_ENTRIES,
              steward_status: {
                enabled: true,
                running: false,
                active_model: "gemini-4-hydrogen",
                total_passes: 4,
                total_zero_llm_skips: 2,
                active_curations_count: 60,
                last_run_at: "2026-12-22T09:59:00Z",
                last_summary: LONG_STEWARD_SUMMARY,
              },
            },
          },
        ];
      }
      return [200, {}];
    };

    await withStudio({ path: "/?view=inbox&layout=cards", api }, async (page) => {
      await page.locator('[data-testid="inbox-cards-pagination"]').waitFor();
      // Bounded to 24 cards on page 1 instead of mounting all 65.
      assert.equal(await page.locator(".wb-inbox-card").count(), 24);

      // Steward counts clarify live open vs curated by Steward, and long summary wraps with expand toggle.
      const stripText = (await page.locator(".wb-steward-strip").textContent()) ?? "";
      assert.match(stripText, /65 open · 60 curated by Steward/);
      const summaryWs = await page
        .locator(".wb-steward-summary")
        .evaluate((el) => getComputedStyle(el).whiteSpace);
      assert.equal(summaryWs, "normal");
      const expandBtn = page.locator(".wb-steward-strip").getByRole("button", { name: "Show full" });
      await expandBtn.click();
      assert.match(
        (await page.locator(".wb-steward-summary").textContent()) ?? "",
        /across the cluster\./
      );
      await page.locator(".wb-steward-strip").getByRole("button", { name: "Show less" }).click();

      // Project filter & search filter narrow results cleanly.
      await page.getByLabel("Filter inbox by project").selectOption("wishlist");
      await page.waitForFunction(() => document.querySelectorAll(".wb-inbox-card").length === 21);
      await page.getByLabel("Search inbox").fill("Unique Needle Alert #60");
      await page.waitForFunction(() => document.querySelectorAll(".wb-inbox-card").length === 1);
      assert.match(
        (await page.locator(".wb-inbox-card").first().textContent()) ?? "",
        /Unique Needle Alert #60/
      );
    });
  }
);

test(
  "Resources has no nested buttons on active task cards and keeps health pills single-line (Obs #9 & #13)",
  { skip },
  async () => {
    const api: ApiHandler = (_method, pathname) => {
      if (pathname.startsWith("/api/capacity")) {
        return [
          200,
          {
            ok: true,
            report: {
              generated_at: "2026-12-22T10:00:00Z",
              shared_hardware_pools: [],
              provider_quotas: [],
              recent_placements: [],
              machines: [
                {
                  node_id: "node-1",
                  node_label: "worker-alpha",
                  os: "linux",
                  arch: "x86_64",
                  environment: "wsl",
                  role: "leader",
                  online: true,
                  pressure_level: "high",
                  availability_score: 5,
                  estimated_availability: "Busy",
                  logical_cpus: 24,
                  cpu_usage_percent: 82,
                  mem_used_mib: 12000,
                  mem_total_mib: 16384,
                  mem_used_percent: 73,
                  disk_available_gib: 120,
                  disk_total_gib: 500,
                  disk_used_gib: 380,
                  disk_used_percent: 76,
                  disk_available_percent: 24,
                  active_builders: 1,
                  waiting_agents_count: 0,
                  available_harnesses: ["agy"],
                  capabilities: ["rust"],
                  active_agents: [
                    {
                      project_id: "anvil-agents",
                      harness: "agy",
                      model: "gemini-4-neon-xhigh",
                      status: "running",
                      work_item_id: "wi-144",
                      work_title: "Polish Studio UI",
                    },
                  ],
                },
                {
                  node_id: "node-2",
                  node_label: "worker-beta",
                  os: "linux",
                  arch: "x86_64",
                  environment: "native",
                  role: "follower",
                  online: true,
                  pressure_level: "healthy",
                  availability_score: 86,
                  estimated_availability: "Ready",
                  logical_cpus: 16,
                  cpu_usage_percent: 12,
                  mem_used_mib: 4096,
                  mem_total_mib: 16384,
                  mem_used_percent: 25,
                  disk_available_gib: 300,
                  disk_total_gib: 500,
                  disk_used_gib: 200,
                  disk_used_percent: 40,
                  disk_available_percent: 60,
                  active_builders: 0,
                  waiting_agents_count: 0,
                  available_harnesses: ["codex"],
                  capabilities: ["rust"],
                  active_agents: [],
                },
              ],
            },
          },
        ];
      }
      return [200, {}];
    };

    await withStudio({ path: "/?view=resources", viewport: { width: 1280, height: 800 }, api }, async (page) => {
      await page.getByRole("button", { name: "Work wi-144" }).waitFor();
      const nestedCount = await page.evaluate(() => {
        const interactive = Array.from(document.querySelectorAll('button, [role="button"]'));
        return interactive.filter((el) => Boolean(el.parentElement?.closest('button, [role="button"]'))).length;
      });
      assert.equal(nestedCount, 0, "must have zero nested interactive buttons");

      const badges = await page.locator(".wb-pressure-badge").evaluateAll((els) =>
        els.map((el) => {
          const style = getComputedStyle(el);
          const rect = el.getBoundingClientRect();
          return {
            text: el.textContent?.trim(),
            whiteSpace: style.whiteSpace,
            height: rect.height,
          };
        })
      );
      assert.deepEqual(
        badges.map((b) => b.text),
        ["High pressure · CPU 82%", "Healthy · Disk 60.0% free"]
      );
      assert.match(
        (await page.locator(".wb-pressure-badge").first().getAttribute("title")) ?? "",
        /CPU 82% · RAM 73% · Disk 24\.0% free[\s\S]*Availability score 5\/100/
      );
      if (process.env.STUDIO_SHOTS) await page.screenshot({ path: `${process.env.STUDIO_SHOTS}/resources.png` });
      for (const b of badges) {
        assert.equal(b.whiteSpace, "nowrap", `badge ${b.text} must stay single-line`);
        assert.ok(b.height < 30, `badge ${b.text} wrapped vertically (height=${b.height})`);
      }
    });
  }
);

test(
  "Agent Hall uses Opus 5.6, hides Delete on protected built-in cards, and renders backticks as code chips (Obs #11)",
  { skip },
  async () => {
    const api: ApiHandler = (_method, pathname) => {
      if (pathname.startsWith("/api/projects/agents")) {
        return [
          200,
          {
            ok: true,
            profiles: [
              {
                id: "human_trier",
                project_id: "*",
                bound_projects: [],
                origin: "builtin",
                agent_kind: "human_trier",
                name: "Human Trier",
                description: "Exercises `anvil-agents` like a real user.",
                pm_context: "Run against `anvil-agents` after changes to `apps/excalidraw-bridge`.",
                job_instructions: "Test UI flows.",
                enabled: true,
              },
              {
                id: "custom_auditor",
                project_id: "*",
                bound_projects: ["anvil-agents"],
                origin: "project_manager",
                created_by_project: "anvil-agents",
                agent_kind: "specialist",
                name: "Custom Auditor",
                description: "Audits `crates/anvil-runtime`.",
                pm_context: "Check `event_log.rs`.",
                job_instructions: "Audit.",
                enabled: true,
              },
            ],
          },
        ];
      }
      return [200, {}];
    };

    await withStudio({ path: "/?view=automation&tab=agents", api }, async (page) => {
      const builtinCard = page.locator('[data-agent-id="human_trier"]');
      await builtinCard.waitFor();
      // Agent Hall cards expose semantic headings for agent names.
      assert.equal(
        await builtinCard.getByRole("heading", { name: "Human Trier" }).count(),
        1,
        "Agent Hall card must expose semantic heading for agent name"
      );
      assert.equal(
        await builtinCard.getByRole("button", { name: "Delete" }).count(),
        0,
        "BUILT-IN · PROTECTED card must hide Delete"
      );

      const pmCard = page.locator('[data-agent-id="custom_auditor"]');
      assert.equal(await pmCard.getByRole("button", { name: "Delete" }).count(), 1);

      // Model override dropdown advertises Claude Opus 5.6, not stale 5.5.
      const options = await builtinCard
        .getByLabel("Run model override")
        .locator("option")
        .allTextContents();
      assert.ok(options.some((o) => o.includes("Claude Opus 5.6")));
      assert.equal(options.some((o) => o.includes("Claude Opus 5.5")), false);

      // PM Context renders inline backtick spans as <code> chips without raw backticks.
      const pmCtx = builtinCard.locator(".agent-hall-pm-context");
      assert.deepEqual(await pmCtx.locator("code").allTextContents(), [
        "anvil-agents",
        "apps/excalidraw-bridge",
      ]);
      assert.doesNotMatch((await pmCtx.textContent()) ?? "", /`/);
    });
  }
);

test(
  "Agent Forge Deck syncs selection on filter change, sets ARIA tabs, and renders code chips (Obs #11 & #12)",
  { skip },
  async () => {
    const api: ApiHandler = (_method, pathname) => {
      if (pathname === "/api/agents/directory") {
        return [
          200,
          {
            ok: true,
            directory: {
              entities: [
                {
                  entity_id: "goal_director",
                  display_name: "Goal Director",
                  category: "control_plane",
                  role_id: "goal_director",
                  building_id: "goal_director",
                  icon_glyph: "GD",
                  accent_color: "#2563eb",
                  description: "Coordinates goals across `anvil-agents`.",
                  effective_model: "gemini-4-neon",
                  live_status: "idle",
                  prompt_ids: [],
                  capabilities: ["goals"],
                  privileges: [],
                  tools: [],
                  attached_tools: [],
                  skills: [],
                  process_contexts: [],
                  recent_runs: 1,
                  recent_errors: 0,
                  avg_cache_hit_pct: 90,
                  total_recent_tokens: 1_153_100_000,
                  has_prompt_override: false,
                  prompt_pinned_by_operator: false,
                },
                {
                  entity_id: "hall:human_trier",
                  display_name: "Human Trier",
                  category: "agent_hall",
                  role_id: "human_trier",
                  building_id: "agent_hall",
                  icon_glyph: "HT",
                  accent_color: "#059669",
                  description: "Runs QA against `apps/excalidraw-bridge`.",
                  effective_model: "gemini-4-neon-xhigh",
                  live_status: "idle",
                  prompt_ids: [],
                  capabilities: ["qa"],
                  privileges: [],
                  tools: [],
                  attached_tools: [],
                  skills: [],
                  process_contexts: [],
                  recent_runs: 2,
                  recent_errors: 0,
                  avg_cache_hit_pct: 88,
                  total_recent_tokens: 12_631_640_000,
                  has_prompt_override: false,
                  prompt_pinned_by_operator: false,
                },
              ],
            },
          },
        ];
      }
      if (pathname === "/api/context/system-prompts") {
        return [200, { ok: true, catalog: { entries: [] } }];
      }
      if (pathname.startsWith("/api/context/composition")) {
        return [
          200,
          {
            ok: true,
            report: {
              target_role: "human_trier",
              context_policy: "strict",
              token_breakdown: {
                total_estimated_tokens: 1200,
                instructions_tokens: 600,
                kb_tokens: 200,
                project_history_tokens: 100,
                skills_tokens: 100,
                conversations_tokens: 200,
                excluded_estimated_tokens: 0,
              },
              active_instructions: [
                {
                  id: "law-1",
                  category: "law",
                  title: "Product Spec Governance",
                  source: "global",
                  origin_location: "docs/PRODUCT_SPEC.md",
                  selection_reason: "Active law for `anvil-agents` via `product-spec-governance`.",
                  chars: 400,
                  estimated_tokens: 100,
                  preview: "Anchor product behavior to docs/PRODUCT_SPEC.md",
                },
              ],
              included_kb_docs: [],
              project_history: [],
              selected_skills: [],
              relevant_conversations: [],
              excluded_context: [],
            },
          },
        ];
      }
      return [200, {}];
    };

    await withStudio({ path: "/", api }, async (page) => {
      await page.getByRole("button", { name: /Agent Deck/ }).click();
      await page.locator(".fd-unit-hero").waitFor();

      // Category filter buttons have proper role="tab", unit counts, and aria-selected inside role="tablist".
      const filterStrip = page.locator('.fd-filter-strip[role="tablist"]');
      const tabs = filterStrip.getByRole("tab");
      assert.equal(await tabs.count(), 7);
      assert.equal(
        await filterStrip.getByRole("tab", { name: /^ALL \(2\)$/ }).getAttribute("aria-selected"),
        "true"
      );
      // Modal sets aria-modal="true" and avoids duplicate banner/main landmarks inside dialog.
      const dialog = page.getByRole("dialog", { name: "Anvil Forge Deck Agent Game Menu" });
      assert.equal(await dialog.getAttribute("aria-modal"), "true");
      assert.equal(await dialog.locator("header, main").count(), 0);

      // Hero description renders inline backticks as <code>, and billion tokens render with B suffix.
      assert.deepEqual(
        await page.locator(".fd-hero-desc code").allTextContents(),
        ["anvil-agents"]
      );
      assert.match((await page.locator(".fd-stage-scroll").textContent()) ?? "", /1\.15B recent tok/);

      // Switching category to HALL auto-selects Human Trier (since Goal Director is filtered out).
      await filterStrip.getByRole("tab", { name: "HALL" }).click();
      assert.equal(
        await filterStrip.getByRole("tab", { name: "HALL" }).getAttribute("aria-selected"),
        "true"
      );
      await page.locator(".fd-hero-title", { hasText: "Human Trier" }).waitFor();
      assert.deepEqual(
        await page.locator(".fd-hero-desc code").allTextContents(),
        ["apps/excalidraw-bridge"]
      );
      assert.match((await page.locator(".fd-stage-scroll").textContent()) ?? "", /12\.63B recent tok/);

      // Context tab renders backtick identifiers in selection_reason as <code> chips.
      await page.locator(".fd-tab-bar").getByRole("tab", { name: /CONTEXT/ }).click();
      await page.locator(".fd-ctx-meta-line").first().waitFor();
      assert.deepEqual(
        await page.locator(".fd-ctx-meta-line span code").allTextContents(),
        ["anvil-agents", "product-spec-governance"]
      );
      assert.doesNotMatch((await page.locator(".fd-ctx-meta-line span").first().textContent()) ?? "", /`/);

      // Switching to an empty category (CUST) clears the hidden unit and displays a clean empty stage.
      await filterStrip.getByRole("tab", { name: "CUST" }).click();
      await page.getByText("NO UNITS MATCH THE CURRENT FILTER").waitFor();
    });
  }
);

test(
  "Cold deep-link Automation load shows loading placeholders instead of flashing 0, and Goals decision expands (Obs #10 & #13)",
  { skip },
  async () => {
    let releaseGoals!: () => void;
    const goalsGate = new Promise<void>((resolve) => {
      releaseGoals = resolve;
    });
    const LONG_DECISION =
      "Maintained high-priority builder pool allocation across `anvil-agents` while deferring speculative background sweeps until the 5-hour quota window resets, keeping reserve margin above the landing floor across all configured subscription pools for predictable throughput.";

    await withStudio(
      {
        path: "/?view=automation&tab=goals",
        snapshot: {
          ...baseSnapshot([], []),
          // Omit scheduled_tasks on cold load to verify Schedules placeholder until loaded
        },
        api: (_method, pathname) => {
          if (pathname.startsWith("/api/goals")) {
            return [
              200,
              {
                ok: true,
                overview: {
                  config: {
                    enabled: true,
                    veto_window_secs: 60,
                    reserve_floor_percent: 20,
                    last_decision_summary: LONG_DECISION,
                  },
                  cluster_idle: false,
                  idle_secs: 0,
                  active_builders_count: 1,
                  goals: [
                    {
                      id: "g-1",
                      title: "Harden Studio",
                      description: "Keep UI fast",
                      kind: "evergreen",
                      status: "active",
                      priority: 10,
                      target_projects: [],
                      autonomy: "immediate",
                      cooldown_secs: 1800,
                      dispatch_count: 0,
                      completed_count: 0,
                      vetoed_count: 0,
                      preferred_providers: [],
                      created_at: "2026-12-22T09:00:00Z",
                      updated_at: "2026-12-22T09:00:00Z",
                    },
                  ],
                  dispatches: [],
                  project_allocations: [],
                  analytics: {
                    pace_insights: [],
                    model_daily: [
                      {
                        date: "2026-12-22",
                        provider: "google-ai-ultra",
                        model: "gemini-4-neon",
                        runs_count: 42,
                        input_tokens: 1_153_100_000,
                        output_tokens: 12_631_640_000,
                        cached_input_tokens: 900_000_000,
                      },
                    ],
                  },
                },
              },
            ];
          }
          return [200, {}];
        },
      },
      async (page) => {
        // Intercept /api/goals on a fresh cold navigation with delayed response to verify placeholders.
        await page.route("**/api/goals**", async (route) => {
          await goalsGate;
          await route.fallback();
        });
        await page.reload({ waitUntil: "domcontentloaded" });
        await page.locator(".wb-subtabs").waitFor();

        // Before goals/schedules hydrate, show "—" instead of flashing "(0)".
        await page.locator(".wb-subtabs button", { hasText: "Goals (—)" }).waitFor();
        await page.locator(".wb-subtabs button", { hasText: "Schedules (—)" }).waitFor();

        // Release goals fetch and verify live count, B-formatted tokens, + expandable Latest decision box.
        releaseGoals();
        await page.locator(".wb-subtabs button", { hasText: "Goals (1)" }).waitFor();
        const decisionBox = page.locator(".wb-latest-decision-box");
        await decisionBox.waitFor();
        await decisionBox.getByRole("button", { name: "Show full" }).click();
        assert.match((await decisionBox.textContent()) ?? "", /predictable throughput\./);
        await decisionBox.getByRole("button", { name: "Show less" }).click();
        const pageText = (await page.locator(".wb-view-scroll").textContent()) ?? "";
        assert.match(pageText, /1\.15B/);
        assert.match(pageText, /12\.63B/);
      }
    );
  }
);

test(
  "Token Breakdown modal dismisses on Escape, renders Title Case lanes and B-scale counts (Obs #6)",
  { skip },
  async () => {
    const events = [
      {
        type: "llm_usage_recorded",
        seq: 1,
        call_id: "c1",
        lane: "quota_strategist",
        source_label: "Quota Strategist",
        model: "gemini-4-neon",
        input_tokens: 1_153_100_000,
        output_tokens: 500_000,
        cached_input_tokens: 0,
      },
      {
        type: "llm_usage_recorded",
        seq: 2,
        call_id: "c2",
        lane: "human_trier",
        source_label: "Human Trier",
        model: "gemini-4-neon-xhigh",
        input_tokens: 250_000,
        output_tokens: 50_000,
        cached_input_tokens: 0,
      },
    ];
    await withStudio({ path: "/", snapshot: baseSnapshot(events, []) }, async (page) => {
      const pill = page.locator(".token-metric-pill").first();
      await pill.waitFor();
      await page.waitForFunction(() =>
        (document.querySelector(".token-metric-pill")?.textContent ?? "").includes("1.15B")
      );
      await pill.click();
      const dialog = page.getByRole("dialog", { name: "Run Total Token Breakdown" });
      await dialog.waitFor();
      assert.equal(await dialog.getAttribute("aria-modal"), "true");
      const text = (await dialog.textContent()) ?? "";
      assert.match(text, /Quota Strategist/);
      assert.match(text, /Human Trier/);
      assert.match(text, /1\.15B/);
      await page.keyboard.press("Escape");
      await dialog.waitFor({ state: "detached" });
    });
  }
);

test(
  "Time Travel wraps branch inputs cleanly in Split View, fixes 1 worktree grammar, and shows cold hydration (Obs #12, #13, #16)",
  { skip },
  async () => {
    const snapEvents = [
      {
        type: "project_upserted",
        project_id: "anvil-agents",
        name: "Anvil Agents",
        summary: "Local-first Rust harness",
        default_agent: "agy",
      },
      {
        type: "workspace_worktrees_snapshot",
        project_id: "anvil-agents",
        active_workspace_path: "/repo/anvil-agents",
        worktrees: [
          {
            path: "/repo/anvil-agents",
            name: "anvil-agents",
            branch: "master",
            is_main: true,
          },
        ],
      },
    ];
    await withStudio(
      {
        path: "/?view=time_travel",
        viewport: { width: 1140, height: 800 },
        snapshot: baseSnapshot(snapEvents, []),
      },
      async (page) => {
        await page.locator(".wb-branch-bar").waitFor();
        // Turn on Split Factory to squeeze Time Travel into ~550px pane.
        await page.locator(".studio-nav-bar").getByRole("button", { name: "Split Factory" }).click();
        await page.locator(".split-factory-pane").waitFor();
        const widths = await page.locator(".wb-branch-bar input[type='text']").evaluateAll((els) =>
          els.map((el) => el.getBoundingClientRect().width)
        );
        assert.equal(widths.length, 2);
        for (const w of widths) {
          assert.ok(w >= 130, `branch input crushed too narrow in Split View: ${w}px`);
        }
        // Singular worktree grammar when count === 1.
        await page.locator('[data-testid="tt-project-anvil-agents"]').waitFor();
        const chips = await page
          .locator('[data-testid="tt-project-anvil-agents"] .wb-chip-wrap span')
          .allTextContents();
        assert.ok(chips.includes("1 worktree"), `expected "1 worktree" chip, got ${JSON.stringify(chips)}`);
        assert.equal(chips.includes("1 worktrees"), false);
      }
    );
  }
);

test(
  "Execution Inbox Split View avoids horizontal overflow and disambiguates Open work item from Technical details (Obs #2, #3, #14)",
  { skip },
  async () => {
    const completedEntry = {
      id: "completed:wi-55",
      category: "completed_awaiting_inspection",
      severity: "normal",
      title: "Shipped long verification item with_very_long_unbroken_identifier_path_segment_for_overflow_check",
      summary: "Completed work on apps/excalidraw-bridge/src/ExecutionInboxView.tsx",
      detail: "Commit sha abcdef1234567890 verified across all suites",
      project_id: "anvil-agents",
      work_item_id: "wi-55",
      created_at: "2026-12-22T10:00:00Z",
      metadata: { project_name: "Anvil Agents" },
      operator_brief: {
        headline: "Completed work summary",
        what_was_done: "Updated UI layout.",
        why_it_matters: "Prevents horizontal scrollbars in Split View.",
        results: [],
        risks: [],
        attention_level: "fyi_review",
        attention_reason: "",
        technical_details: "Commit sha abcdef1234567890 verified across all suites",
      },
      actions: [
        { kind: "approve_work", label: "Acknowledge", style: "primary", payload: { project_id: "anvil-agents", work_item_id: "wi-55" } },
        { kind: "inspect_work", label: "Technical Details", style: "secondary", payload: { project_id: "anvil-agents", work_item_id: "wi-55" } },
      ],
    };
    const api: ApiHandler = (_method, pathname) => {
      if (pathname.startsWith("/api/inbox")) {
        return [
          200,
          {
            ok: true,
            inbox: {
              generated_at: "2026-12-22T10:00:00Z",
              total_count: 1,
              critical_count: 0,
              counts_by_category: { completed_awaiting_inspection: 1 },
              curated_entries: [],
              entries: [completedEntry],
            },
          },
        ];
      }
      return [200, {}];
    };
    await withStudio(
      { path: "/?view=inbox", viewport: { width: 1280, height: 800 }, api },
      async (page) => {
        await page.locator(".wb-inbox-card").first().waitFor();
        await page.locator(".studio-nav-bar").getByRole("button", { name: "Split Factory" }).click();
        await page.locator(".split-factory-pane").waitFor();

        // Zero horizontal overflow inside Split View Inbox scroll container.
        const overflowX = await page
          .locator(".wb-view-scroll")
          .evaluate((el) => el.scrollWidth - el.clientWidth);
        assert.ok(overflowX <= 1, `Split View Inbox overflowed horizontally by ${overflowX}px`);

        // Single Technical details disclosure + unambiguous Open work item button (no duplicate pair).
        assert.equal(await page.getByRole("button", { name: "▸ Technical details" }).count(), 1);
        assert.equal(await page.getByRole("button", { name: "Open work item" }).count(), 1);
        assert.equal(
          await page.getByRole("button", { name: "Technical Details", exact: true }).count(),
          0
        );
      }
    );
  }
);

test(
  "Forge Deck HALL filter includes both built-in and custom Agent Hall personas with distinct origin badges (Obs #15)",
  { skip },
  async () => {
    const api: ApiHandler = (_method, pathname) => {
      if (pathname === "/api/agents/directory") {
        return [
          200,
          {
            ok: true,
            directory: {
              entities: [
                {
                  entity_id: "human_trier",
                  display_name: "Human Trier QA",
                  category: "control_plane",
                  role_id: "human_trier",
                  building_id: "human_trier",
                  icon_glyph: "QA",
                  accent_color: "#fb923c",
                  description: "Control-plane QA engine.",
                  effective_model: "gemini-4-neon",
                  live_status: "idle",
                  prompt_ids: [],
                  capabilities: ["qa"],
                  privileges: [],
                  tools: [],
                  attached_tools: [],
                  skills: [],
                  process_contexts: [],
                  recent_runs: 1,
                  recent_errors: 0,
                  avg_cache_hit_pct: 90,
                  total_recent_tokens: 1000,
                  has_prompt_override: false,
                  prompt_pinned_by_operator: false,
                },
                {
                  entity_id: "agent_hall:human_trier",
                  display_name: "Human Trier",
                  category: "agent_hall",
                  role_id: "human_trier",
                  building_id: "agent_hall:human_trier",
                  custom_profile_id: "human_trier",
                  icon_glyph: "QA",
                  accent_color: "#fb923c",
                  description: "Built-in Agent Hall trier persona.",
                  effective_model: "gemini-4-neon-xhigh",
                  live_status: "idle",
                  prompt_ids: [],
                  capabilities: ["human_trier"],
                  privileges: [],
                  tools: [],
                  attached_tools: [],
                  skills: [],
                  process_contexts: [],
                  recent_runs: 1,
                  recent_errors: 0,
                  avg_cache_hit_pct: 90,
                  total_recent_tokens: 1000,
                  has_prompt_override: false,
                  prompt_pinned_by_operator: false,
                },
                {
                  entity_id: "agent_hall:videographer",
                  display_name: "Videographer",
                  category: "custom",
                  role_id: "artifact_producer",
                  building_id: "agent_hall:videographer",
                  custom_profile_id: "videographer",
                  icon_glyph: "ART",
                  accent_color: "#e879f9",
                  description: "Produces walkthrough videos for `anvil-agents`.",
                  effective_model: "gemini-4-neon",
                  live_status: "idle",
                  prompt_ids: [],
                  capabilities: ["artifact_producer"],
                  privileges: [],
                  tools: [],
                  attached_tools: [],
                  skills: [],
                  process_contexts: [],
                  recent_runs: 0,
                  recent_errors: 0,
                  avg_cache_hit_pct: 0,
                  total_recent_tokens: 0,
                  has_prompt_override: false,
                  prompt_pinned_by_operator: false,
                },
              ],
            },
          },
        ];
      }
      if (pathname === "/api/context/system-prompts") {
        return [200, { ok: true, catalog: { entries: [] } }];
      }
      return [200, {}];
    };
    await withStudio({ path: "/", api }, async (page) => {
      await page.getByRole("button", { name: /Agent Deck/ }).click();
      const filterStrip = page.locator('.fd-filter-strip[role="tablist"]');
      await filterStrip.getByRole("tab", { name: /^AGENT HALL \(2\)$/ }).waitFor();
      await filterStrip.getByRole("tab", { name: /^CUST \(1\)$/ }).waitFor();

      // Control-plane engine shows CTRL ENGINE badge distinct from HALL · BUILT-IN.
      assert.match((await page.locator(".fd-roster-list").textContent()) ?? "", /CTRL ENGINE/);
      assert.match((await page.locator(".fd-roster-list").textContent()) ?? "", /HALL · BUILT-IN/);
      assert.match((await page.locator(".fd-roster-list").textContent()) ?? "", /HALL · CUSTOM/);

      // HALL filter shows BOTH built-in Human Trier AND custom Videographer.
      await filterStrip.getByRole("tab", { name: /^AGENT HALL \(2\)$/ }).click();
      assert.equal(await page.locator(".fd-unit-card").count(), 2);
      const rosterText = (await page.locator(".fd-roster-list").textContent()) ?? "";
      assert.match(rosterText, /Human Trier/);
      assert.match(rosterText, /Videographer/);
      await page.getByRole("heading", { name: "Agent Hall", exact: true }).waitFor();

      // Reopening from the header starts from every unit; searching "agent hall" finds the personas.
      await page.keyboard.press("Escape");
      await page.getByRole("button", { name: /Agent Deck/ }).click();
      await page.waitForFunction(() => document.querySelectorAll(".fd-unit-card").length === 3);
      await page.getByLabel("Filter units").fill("agent hall");
      await page.waitForFunction(() => document.querySelectorAll(".fd-unit-card").length === 2);
      await page.keyboard.press("Escape");
      await page.locator(".fd-roster-list").waitFor({ state: "detached" });

      // The Command Palette opens the deck already filtered to Agent Hall.
      await page.locator(".cmd-topbar-btn").click();
      await page.locator(".cmd-palette-input").fill("agent hall");
      await page.locator(".cmd-palette-list button").first().getByText("Open Agent Hall").waitFor();
      await page.locator(".cmd-palette-input").press("Enter");
      const hallTab = filterStrip.getByRole("tab", { name: /^AGENT HALL \(2\)$/, selected: true });
      await hallTab.waitFor();
      assert.equal(await page.locator(".fd-unit-card").count(), 2);
      assert.equal(await page.getByLabel("Filter units").inputValue(), "");
      if (process.env.STUDIO_SHOTS) await page.screenshot({ path: `${process.env.STUDIO_SHOTS}/agent-hall.png` });
      await page.keyboard.press("Escape");

      // The Automation tab links to the same place.
      await page.goto(new URL("/?view=automation&tab=agents", page.url()).href);
      await page.getByRole("button", { name: "Open in Forge Deck" }).click();
      await hallTab.waitFor();
    });
  }
);
