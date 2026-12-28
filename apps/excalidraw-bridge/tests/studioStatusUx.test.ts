import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";

import { baseSnapshot, skipBrowser as skip, withStudio, type ApiHandler } from "./support/studioHarness.ts";

type Page = import("playwright").Page;

const shot = async (page: Page, name: string) => {
  const dir = process.env.STUDIO_SHOTS;
  if (dir) await page.screenshot({ path: path.join(dir, `${name}.png`) });
};

function gate() {
  let open = () => {};
  const opened = new Promise<void>((resolve) => (open = resolve));
  return { opened, open: () => open() };
}

const inboxOf = (entries: unknown[]) => ({
  generated_at: "2026-12-22T10:00:00Z",
  total_count: entries.length,
  critical_count: 0,
  counts_by_category: {},
  curated_entries: [],
  entries,
});

const review = (id: string, project: string) => ({
  id: `review:${id}`,
  category: "completed_awaiting_inspection",
  severity: "normal",
  title: `Done ${id}`,
  summary: "Finished",
  project_id: project,
  work_item_id: id,
  created_at: "2026-12-22T10:00:00Z",
  metadata: {},
  actions: [],
});

const bundle = {
  ...review("bundle", "atlas"),
  id: "bundle:atlas",
  work_item_id: null,
  bundled_entry_ids: ["a", "b"],
  actions: [
    {
      kind: "approve_bundle",
      label: "Acknowledge All (2)",
      style: "primary",
      payload: { items: ["wi-2", "wi-3"].map((w) => ({ project_id: "atlas", work_item_id: w })) },
    },
  ],
};

const LONG_REASON = `Dispatch to claude failed: ${"provider returned 401 unauthorized; ".repeat(12)}last line`;
const failedGroup = {
  id: "goal_failed_group:g1",
  category: "failed_task",
  severity: "normal",
  title: "Goal dispatch failed (3 runs): Harden",
  summary: LONG_REASON,
  project_id: "atlas",
  created_at: "2026-12-22T10:00:00Z",
  bundled_entry_ids: ["x", "y", "z"],
  metadata: {
    bundle_members: [
      { id: "x", title: "Run 3", summary: LONG_REASON },
      { id: "y", title: "Run 2", summary: LONG_REASON },
      { id: "z", title: "Run 1", summary: "Build failed" },
    ],
  },
  operator_brief: {
    headline: "Goal dispatch failed (3 runs): Harden",
    what_was_done: LONG_REASON.slice(0, 340),
    why_it_matters: "",
    results: ["3 related events grouped together"],
    risks: [],
    attention_level: "informational",
    attention_reason: "A task or command failed.",
  },
  actions: [{ kind: "dismiss_inbox_entry", label: "Dismiss All (3)", style: "secondary", payload: {} }],
};

const goalsOverview = (over: Record<string, unknown> = {}) => ({
  ok: true,
  overview: {
    config: {
      enabled: true,
      veto_window_secs: 60,
      reserve_floor_percent: 20,
      max_concurrent_goal_runs: 2,
      evaluation_interval_secs: 900,
      idle_grace_secs: 300,
      target_landing_buffer_hours: 3,
    },
    cluster_idle: false,
    idle_secs: 0,
    active_builders_count: 0,
    goals: [],
    dispatches: [],
    project_allocations: [],
    analytics: { pace_insights: [], model_daily: [] },
    ...over,
  },
});

test("Inbox shows a loading state, then an error with retry, and only then Inbox zero", { skip }, async () => {
  const first = gate();
  let fail = true;
  await withStudio({ path: "/", api: (_m, p) => (p === "/api/inbox" ? [200, { ok: true, inbox: inboxOf([]) }] : [200, {}]) }, async (page) => {
    await page.route("**/api/inbox", async (route) => {
      await first.opened;
      if (fail) await route.fulfill({ status: 500, contentType: "application/json", body: '{"error":"boom"}' });
      else await route.fallback();
    });
    await page.goto(new URL("/?view=inbox", page.url()).href);
    await page.getByText("Loading inbox…").waitFor();
    assert.equal(await page.getByText("Inbox zero").count(), 0);
    assert.equal(await page.getByText("0 total").count(), 0);
    assert.doesNotMatch((await page.locator(".wb-filter-pills").textContent()) ?? "", /\d/);
    await shot(page, "inbox-loading");

    first.open();
    await page.getByRole("heading", { name: "Couldn't load the inbox" }).waitFor();
    assert.equal(await page.getByText("Inbox zero").count(), 0);
    fail = false;
    await page.getByRole("button", { name: "Try again" }).click();
    await page.getByRole("heading", { name: "Inbox zero" }).waitFor();
    await page.getByText("0 total").waitFor();
  });
});

test("Goals says it is loading until the list is confirmed empty", { skip }, async () => {
  const goals = gate();
  await withStudio({ path: "/", api: (_m, p) => (p.startsWith("/api/goals") ? [200, goalsOverview()] : [200, {}]) }, async (page) => {
    await page.route("**/api/goals**", async (route) => {
      await goals.opened;
      await route.fallback();
    });
    await page.goto(new URL("/?view=automation&tab=goals", page.url()).href);
    await page.getByText("Loading Global Goals…").waitFor();
    assert.equal(await page.getByText("No Global Goals yet").count(), 0);
    goals.open();
    await page.getByText("No Global Goals yet").waitFor();
    assert.equal(await page.getByText("Loading Global Goals…").count(), 0);
  });
});

test("Goal Log and token ledger say how much is shown and page through the rest", { skip }, async () => {
  const notes = Array.from({ length: 25 }, (_, i) => ({
    id: `n${i}`,
    timestamp: new Date(Date.UTC(2026, 11, 22, 10, i)).toISOString(),
    kind: "completed",
    summary: `Note ${i + 1}`,
  }));
  const overview = goalsOverview({
    goals: [
      {
        id: "g1", title: "Harden", description: "", kind: "evergreen", status: "active", priority: 1,
        target_projects: [], autonomy: "immediate", cooldown_secs: 60, dispatch_count: 25, completed_count: 25,
        vetoed_count: 0, progress_notes: notes, created_at: "2026-12-22T09:00:00Z", updated_at: "2026-12-22T09:00:00Z",
      },
    ],
    analytics: {
      pace_insights: [
        {
          provider: "openai-codex", display_name: "Codex", window_id: "weekly", window_kind: "weekly", window_label: "Weekly",
          remaining_percent: 60, today_burn_percent: 2, avg_daily_burn_percent_7d: 5, above_reserve_floor: true,
          projected_unspent_at_reset_percent: 40, required_burn_per_hour_percent: 0.5,
          projected_remaining_at_landing_percent: 55, landing_target_percent: 5,
        },
      ],
      model_daily: Array.from({ length: 141 }, (_, i) => ({
        date: "2026-12-22", provider: "p", harness: "codex", model: `model-${i}`,
        runs_count: 1, input_tokens: 10, output_tokens: 10, cached_input_tokens: 0,
      })),
    },
  });
  await withStudio(
    { path: "/?view=automation&tab=goals", api: (_m, p) => (p.startsWith("/api/goals") ? [200, overview] : [200, {}]) },
    async (page) => {
      await page.getByRole("button", { name: "Log (25)" }).click();
      const rows = page.locator(".goal-log-row");
      assert.equal(await rows.count(), 8);
      assert.match((await rows.first().textContent()) ?? "", /Dec 22.*Note 25$/);
      await page.getByText("Showing 8 of 25 log entries").waitFor();
      await page.getByRole("button", { name: "Show all" }).first().click();
      assert.equal(await rows.count(), 25);

      await page.getByText("Daily Per-Model Token Ledger (141 rows)").click();
      await page.getByText("Showing 14 of 141 rows").waitFor();
      await page.getByRole("button", { name: "Show 14 more" }).click();
      await page.getByText("Showing 28 of 141 rows").waitFor();

      const text = (await page.locator(".wb-view-scroll").textContent()) ?? "";
      assert.match(text, /At the 7d average pace, unused at reset: 40\.0%/);
      assert.match(text, /At the last-3h pace, left at landing \(3h before reset\): 55\.0%/);

      await page.getByText("Quota Strategist Pacing & Autopilot Policy").click();
      const baseRuns = page.getByRole("spinbutton", {
        name: "Base Concurrent Runs (Cluster-Wide)",
        exact: true,
      });
      assert.equal(await baseRuns.inputValue(), "2");
      assert.equal(await page.getByText("Max Concurrent Runs").count(), 0);
      assert.equal(await baseRuns.getAttribute("aria-describedby"), "max-concurrent-runs-help");
      assert.match(
        (await page.locator("#max-concurrent-runs-help").textContent()) ?? "",
        /Not a hard cap: adaptive pacing and drain campaigns can raise the limit as high as 6\./
      );
      for (const name of ["+ New Global Goal", "Save Strategy Policy"]) {
        const css = await page
          .getByRole("button", { name })
          .evaluate((el) => [getComputedStyle(el).backgroundColor, getComputedStyle(el).borderRadius]);
        assert.deepEqual(css, ["rgb(29, 78, 216)", "7px"], name);
      }
      await baseRuns.scrollIntoViewIfNeeded();
      await shot(page, "goals-policy");
      await page.getByText("Codex · Weekly").scrollIntoViewIfNeeded();
      await shot(page, "goals");
    }
  );
});

test("failed-task bundles are warnings that show the full recorded reason", { skip }, async () => {
  const noReason = { ...failedGroup, id: "failed:2", title: "Bare", operator_brief: null, bundled_entry_ids: [], summary: "Work item failed", metadata: {} };
  await withStudio(
    { path: "/?view=inbox&layout=cards", api: (_m, p) => (p === "/api/inbox" ? [200, { ok: true, inbox: inboxOf([failedGroup, noReason]) }] : [200, {}]) },
    async (page) => {
      const card = page.locator(".wb-inbox-card", { hasText: "Harden" });
      await card.waitFor();
      const text = (await card.textContent()) ?? "";
      assert.match(text, /Review recommended/);
      assert.doesNotMatch(text, /Informational|🟢|✅|What happened/);
      assert.equal(await card.evaluate((el) => getComputedStyle(el).borderLeftColor), "rgb(234, 88, 12)");
      assert.match(text, /\(2 times\)/);
      assert.match(text, /Build failed/);
      assert.doesNotMatch(text, /last line/);
      await shot(page, "inbox-failed");
      await card.getByRole("button", { name: "Show full reason" }).click();
      assert.match((await card.textContent()) ?? "", /last line/);
      await page.locator(".wb-inbox-card", { hasText: "Bare" }).getByText("No reason was recorded").waitFor();
    }
  );
});

test("Acknowledge names updates and cards, and stays inside the active filters", { skip }, async () => {
  const acknowledged: string[] = [];
  let entries: { id: string }[] = [review("wi-1", "atlas"), bundle, review("wi-9", "zephyr")];
  const api: ApiHandler = (method, p) => {
    if (p === "/api/inbox") return [200, { ok: true, inbox: inboxOf(entries) }];
    const hit = p.match(/^\/api\/work-items\/([^/]+)\/([^/]+)\/review$/);
    if (hit && method === "POST") {
      acknowledged.push(`${hit[1]}:${hit[2]}`);
      if (acknowledged.length === 3) entries = [review("wi-9", "zephyr")];
    }
    return [200, { ok: true }];
  };
  await withStudio({ path: "/?view=inbox", api }, async (page) => {
    await page.getByRole("button", { name: "Acknowledge 4 updates in 3 cards" }).waitFor();
    await page.getByLabel("Filter inbox by project").selectOption("atlas");
    const button = page.getByRole("button", { name: "Acknowledge 3 updates in 2 cards" });
    await button.waitFor();
    await shot(page, "inbox-ack");
    await button.click();
    await page.getByText("Acknowledged 3 completed work items.").waitFor();
    assert.deepEqual(acknowledged.sort(), ["atlas:wi-1", "atlas:wi-2", "atlas:wi-3"]);
    await page.getByLabel("Filter inbox by project").selectOption("all");
    await page.getByText("2 addressed").waitFor();
  });
});

const NODE = { node_id: "node-a", label: "studio-build-host-01", created_at: "2026-12-01T00:00:00Z" };
const ROLE = { role: "leader", term: 4 };
const SUBS = [
  ["google-ai-ultra", "Gemini"], ["antigravity-3p", "3P"], ["google-ai-ultra-external", "Ext"],
  ["openai-codex", "Codex"], ["anthropic-claude", "Claude"],
].map(([provider, display_name]) => ({
  provider, display_name, harnesses: ["agy"], source_node: "local", status: "ok", fetched_at: "",
  windows: [{ id: "weekly", label: "Weekly", window: "weekly", remaining_percent: 83, used_percent: 17 }],
  model_availability: provider === "antigravity-3p" ? { "claude-opus-5-5": true, "claude-sonnet-5-5": true } : {},
}));
const headerApi: ApiHandler = (_m, p) => {
  if (p === "/api/daemon/status")
    return [200, { attached: true, daemon: { ok: true, node: NODE, role: ROLE, head_cursor: { term: 4, seq: 1 } } }];
  if (p === "/api/quotas") return [200, { ok: true, quotas: { fetched_at: "", subscriptions: SUBS } }];
  return [200, {}];
};

for (const width of [860, 1131, 1440, 1680]) {
  test(`header node pill and Admin menu fit at ${width}x774`, { skip }, async () => {
    await withStudio({ path: "/", viewport: { width, height: 774 }, api: headerApi }, async (page) => {
      const pill = page.getByRole("img", { name: "Live on studio-build-host-01" });
      await pill.waitFor();
      const state = await pill.evaluate((el) => {
        const name = el.querySelector<HTMLElement>(".node-pill-name")!;
        const group = el.parentElement!.getBoundingClientRect();
        return {
          named: getComputedStyle(name).display !== "none",
          cut: name.scrollWidth - name.clientWidth,
          inside: el.getBoundingClientRect().right <= group.right + 1,
        };
      });
      assert.equal(state.named, width >= 1440, "the name is either readable or deliberately absent");
      assert.ok(state.cut <= 0, "the name is never cut short");
      assert.ok(state.inside);

      await page.getByRole("button", { name: /^Admin/ }).click();
      const menu = page.locator("#studio-admin-panel");
      await menu.getByText("Quota: G 83%").waitFor();
      const fit = await menu.evaluate((el) => {
        const box = el.getBoundingClientRect();
        return {
          overflow: el.scrollWidth - el.clientWidth,
          onScreen: box.left >= 0 && box.right <= innerWidth && box.bottom <= innerHeight,
          spill: Array.from(el.querySelectorAll("button")).filter((b) => b.scrollWidth > b.clientWidth).length,
        };
      });
      assert.deepEqual(fit, { overflow: 0, onScreen: true, spill: 0 });
      await shot(page, `admin-${width}`);

      await menu.getByRole("button", { name: /Quotas & Resources/ }).click();
      const dialog = page.getByRole("dialog", { name: /Subscription Quotas/ });
      await dialog.getByText("claude-opus-5-5-{low,medium,high}").waitFor();
      assert.equal(
        await dialog.getByRole("button", { name: "Sign in" }).evaluate((el) => getComputedStyle(el).backgroundColor),
        "rgb(29, 78, 216)"
      );
      if (width === 1131) await shot(page, "quotas");
    });
  });
}

test("Human Trier shows its resolved default model, and the deck links engine and persona", { skip }, async () => {
  const unit = (over: Record<string, unknown>) => ({
    role_id: "human_trier", icon_glyph: "QA", accent_color: "#fb923c", description: "", live_status: "idle",
    prompt_ids: [], capabilities: [], privileges: [], tools: [], attached_tools: [], skills: [], process_contexts: [],
    recent_runs: 0, recent_errors: 0, avg_cache_hit_pct: 0, total_recent_tokens: 0, harness: "harness-core", ...over,
  });
  const profiles = gate();
  const api: ApiHandler = (_m, p) => {
    if (p === "/api/agents/directory")
      return [200, { ok: true, directory: { entities: [
        unit({ entity_id: "human_trier", building_id: "human_trier", category: "control_plane", display_name: "Human Trier QA", effective_model: "gpt-6-luna" }),
        unit({ entity_id: "agent_hall:human-trier", building_id: "agent_hall:human-trier", category: "agent_hall", display_name: "Human Trier", custom_profile_id: "human-trier" }),
      ] } }];
    if (p === "/api/context/system-prompts") return [200, { ok: true, catalog: { entries: [] } }];
    if (p.includes("/agents"))
      return [200, { ok: true, profiles: [{
        id: "human-trier", project_id: "*", origin: "builtin", agent_kind: "human_trier", name: "Human Trier",
        description: "Tries the app", job_instructions: "", access: "read_only", context_policy: "strict", enabled: true,
      }] }];
    return [200, {}];
  };
  await withStudio({ path: "/", api }, async (page) => {
    await page.route(/\/api\/(?!agents\/directory).*agents/, async (route) => {
      await profiles.opened;
      await route.fallback();
    });
    await page.goto(new URL("/?view=automation&tab=agents", page.url()).href);
    await page.getByText("Loading agents…").first().waitFor();
    assert.equal(await page.getByText("No hand-tailored agents yet").count(), 0);
    profiles.open();
    const card = page.locator('.agent-hall-card[data-agent-id="human-trier"]');
    await card.getByText("default: gpt-6-luna", { exact: true }).waitFor();
    await page.getByText("No hand-tailored agents yet").waitFor();

    await page.getByRole("button", { name: "Open in Forge Deck" }).click();
    const title = page.locator(".fd-hero-title");
    await title.getByText("Human Trier", { exact: true }).waitFor();
    await page.getByText("gpt-6-luna (engine default)").waitFor();
    await shot(page, "deck-persona");
    await page.getByRole("button", { name: "Open engine" }).click();
    await title.getByText("Human Trier QA").waitFor();
    await page.getByRole("button", { name: "Open persona" }).click();
    await title.getByText("Human Trier", { exact: true }).waitFor();
  });
});
