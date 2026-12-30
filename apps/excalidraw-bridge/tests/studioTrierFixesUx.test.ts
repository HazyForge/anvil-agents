import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";

import { baseSnapshot, skipBrowser as skip, withStudio, type ApiHandler } from "./support/studioHarness.ts";
import {
  createBuilderProtocolGate,
  describeWorkspaceEvidence,
  emptyBuilderProtocolSnapshot,
  runBuilderProtocolRefresh,
  type BuilderProtocolSnapshot,
  type WorkspaceEvidenceStatus,
} from "../src/builderProtocolState.ts";
import { containChipLeft, deckUnitStats, peerUpdateDetail, quotaPillClass } from "../src/studioPolish.ts";

type Page = import("playwright").Page;
type Route = import("playwright").Route;

const RED_TEXT = "rgb(185, 28, 28)";
const RED_FILL = "rgb(254, 226, 226)";

const shot = async (page: Page, name: string) => {
  const dir = process.env.STUDIO_SHOTS;
  if (dir) await page.screenshot({ path: path.join(dir, `${name}.png`) });
};
const colors = (el: Element) => [getComputedStyle(el).color, getComputedStyle(el).backgroundColor];
const reply = (route: Route, body: unknown, status = 200) =>
  route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });

function gate() {
  let open = () => {};
  const opened = new Promise<void>((resolve) => (open = resolve));
  return { opened, open: () => open() };
}

// ---- Pure helpers

test("quota pills are green only for pools reporting healthy quota", () => {
  assert.equal(quotaPillClass("error", null), "wb-pill-danger");
  assert.equal(quotaPillClass("error", 90), "wb-pill-danger");
  assert.equal(quotaPillClass("unconfigured", null), "wb-pill-muted");
  assert.equal(quotaPillClass("ok", 90), "wb-pill-ok");
  assert.equal(quotaPillClass("ok", 20), "wb-pill-warn");
  assert.equal(quotaPillClass("ok", 5), "wb-pill-danger");
  assert.equal(quotaPillClass("ok", null), "wb-pill-ok");
  assert.equal(quotaPillClass("stale", null), "wb-pill-muted");
});

test("a converged peer hides scheduling acknowledgements even without a build ID", () => {
  const scheduled = "scheduled: download, verify, drain, and atomic swap scheduled";
  const peer = { online: true, up_to_date: true, last_result: scheduled };
  assert.equal(peerUpdateDetail(peer), null);
  assert.equal(peerUpdateDetail({ ...peer, update_status: { detail: scheduled } }), null);
  assert.equal(peerUpdateDetail({ ...peer, up_to_date: false }), scheduled);
  assert.equal(peerUpdateDetail({ ...peer, update_status: { last_error: "failed" } }), "failed");
});

test("an up-to-date peer drops rollout notes about another build", () => {
  const peer = {
    online: true,
    up_to_date: true,
    current_build: { git_sha: "39ebe6cc477e" },
    update_status: { detail: "verified healthy on v0.1.0@ffeb9add880d (b2cf1b93)" },
    last_result: "verified healthy on v0.1.0@ffeb9add880d",
  };
  assert.equal(peerUpdateDetail(peer), null);
  const current = "verified healthy on v0.1.0@39ebe6cc (c89dd228)";
  assert.equal(peerUpdateDetail({ ...peer, update_status: { detail: current } }), current);
  assert.equal(
    peerUpdateDetail({ ...peer, up_to_date: false }),
    "verified healthy on v0.1.0@ffeb9add880d (b2cf1b93)"
  );
  assert.equal(
    peerUpdateDetail({ ...peer, update_status: { detail: "verified", target_git_sha: "ffeb9add" }, last_result: null }),
    null
  );
});

test("canvas status chips stay inside a 459px pane", () => {
  assert.equal(containChipLeft(100, 120, 160, 459), 100);
  assert.equal(containChipLeft(400, 120, 450, 459), 459 - 6 - 120, "moved in from the right edge");
  assert.equal(containChipLeft(-30, 120, 30, 459), 6, "moved in from the left edge");
  assert.equal(containChipLeft(440, 120, 500, 459), null, "no sliver for a building outside the pane");
  assert.equal(containChipLeft(600, 120, 660, 459), 600);
});

test("Forge Deck counters follow the loaded spans", () => {
  const unit = { live_status: "idle", recent_runs: 19, recent_errors: 2, last_active_at: "2026-12-29T10:00:00Z" };
  assert.deepEqual(deckUnitStats(unit, null), {
    runs: 19, errors: 2, status: "idle", lastActiveAt: "2026-12-29T10:00:00Z",
  });
  const spans = [...Array(20).fill({ status: "completed" }), ...Array(5).fill({ status: "failed" })];
  assert.deepEqual(
    deckUnitStats(unit, { recent_spans: spans, active_span: { started_at: "2026-12-29T11:00:00Z" } }),
    { runs: 25, errors: 5, status: "running", lastActiveAt: "2026-12-29T11:00:00Z" }
  );
});

test("workspace evidence messages tell unbound, missing, and still-loading apart", () => {
  const say = (over: Partial<Parameters<typeof describeWorkspaceEvidence>[0]>) =>
    describeWorkspaceEvidence({
      evidence: null, status: { projectId: "a", state: "ready" }, connected: true, bound: true, ...over,
    })?.text ?? null;
  const evidence = {
    workspace_path: "/repo", exists: true, is_git_repo: true, status_short: "", diff_stat: "",
    changed_files: [], recent_commits: [],
  };
  assert.match(say({ bound: false })!, /No repo is bound/);
  assert.match(say({})!, /has a bound repo, but no git evidence/);
  assert.match(say({ status: null })!, /Loading/);
  assert.match(say({ status: { projectId: "a", state: "error", error: "peer timeout" } })!, /peer timeout/);
  assert.match(say({ evidence: { ...evidence, is_git_repo: false } })!, /not a git repository/);
  assert.equal(say({ evidence }), null);
});

test("slow git evidence still lands when newer refreshes keep starting", async () => {
  const requestGate = createBuilderProtocolGate("a");
  let snapshot: BuilderProtocolSnapshot = emptyBuilderProtocolSnapshot("a");
  let status: WorkspaceEvidenceStatus | null = null;
  const answers: Array<(value: { evidence: never }) => void> = [];
  const start = () =>
    runBuilderProtocolRefresh({
      gate: requestGate,
      projectId: "a",
      connected: true,
      fetcher: {
        getProjectHarnessEvents: async () => ({ events: [] }),
        getProjectEvidence: () => new Promise((resolve) => answers.push(resolve)),
        getProjectLease: async () => null,
      },
      setSnapshot: (next) => { snapshot = typeof next === "function" ? next(snapshot) : next; },
      setEvidenceStatus: (update) => { status = update(status); },
    });
  void start();
  void start();
  answers[0]({ evidence: { head_commit: "one" } as never });
  await new Promise((r) => setImmediate(r));
  assert.equal(snapshot.evidence?.head_commit, "one");
  assert.equal((status as WorkspaceEvidenceStatus | null)?.state, "ready");
  void start();
  answers[2]({ evidence: { head_commit: "three" } as never });
  await new Promise((r) => setImmediate(r));
  answers[1]({ evidence: { head_commit: "two" } as never });
  await new Promise((r) => setImmediate(r));
  assert.equal(snapshot.evidence?.head_commit, "three", "an older answer never replaces a newer one");
});

// ---- Work

const workRow = (n: number, status = "completed") => ({
  project_id: "atlas", project_name: "Atlas", work_item_id: `wi-${n}`, permanent_uri: `anvil://atlas/wi-${n}`,
  title: `Task number ${n}`, status, priority: 5, agent_name: "codex", review_status: "none",
  evidence_count: 0, files_modified_count: 0,
  created_at: new Date(Date.UTC(2026, 0, 1, 0, n)).toISOString(),
  updated_at: new Date(Date.UTC(2026, 0, 1, 0, n)).toISOString(),
});
const checkpoint = {
  checkpoint_id: "cp-1", project_id: "atlas", work_item_ids: ["wi-9"], worker_id: "local", harness_kind: "codex",
  model: "m", objective: "Finish", progress_summary: "", completed_actions: [], outstanding_actions: [],
  dirty_files: [], workspace_fingerprint: "", trigger_reason: "manual", status: "captured",
  created_at: "2026-12-22T10:00:00Z",
};
const workDetail = (n: number, status = "completed") => ({
  ...workRow(n, status), prompt: "p", origin: "operator", source_messages: [], dependencies: [],
  assigned_agent: "codex", files_modified: [], steering_history: [], lifecycle_history: [], execution_spans: [],
  verification_evidence: [], checkpoints: [checkpoint], reopen_count: 0,
});
const workItems = Array.from({ length: 160 }, (_, i) => workRow(i + 1, i === 159 ? "failed" : "completed"));
const workApi: ApiHandler = (_m, p) => {
  if (p === "/api/work-items") return [200, { ok: true, items: workItems }];
  if (p === "/api/checkpoints") return [200, { ok: true, checkpoints: [] }];
  const hit = p.match(/^\/api\/work-items\/atlas\/wi-(\d+)$/);
  if (hit) {
    const n = Number(hit[1]);
    if (n > 160) return [404, { ok: false, error: "work item not found" }];
    return [200, { ok: true, detail: workDetail(n, n === 160 ? "failed" : "completed") }];
  }
  return [200, {}];
};

test("Work deep links and searched rows hydrate, with a loading state and no empty flash", { skip }, async () => {
  let ws: import("playwright").WebSocketRoute | null = null;
  await withStudio({ path: "/", api: workApi, onSocket: (s) => (ws = s) }, async (page) => {
    let hold = gate();
    let requests = 0;
    await page.route("**/api/work-items/atlas/*", async (route) => {
      requests += 1;
      await hold.opened;
      await route.fallback();
    });
    // Records every frame that ever shows the empty prompt.
    await page.addInitScript(() => {
      const w = window as unknown as { sawEmpty: boolean };
      w.sawEmpty = false;
      new MutationObserver(() => {
        if (document.querySelector(".wb-detail-pane .wb-empty-hero")) w.sawEmpty = true;
      }).observe(document, { childList: true, subtree: true });
    });
    const sawEmpty = () => page.evaluate(() => (window as unknown as { sawEmpty: boolean }).sawEmpty);

    // wi-9 sorts onto the last page.
    ws = null;
    await page.goto(new URL("/?view=work&project=atlas&work=wi-9", page.url()).href);
    const pending = page.getByTestId("work-detail-loading");
    await pending.getByRole("heading", { name: "Task number 9", exact: true }).waitFor();
    await shot(page, "work-loading");

    // Live events during the slow request neither restart nor discard it. The page only connects
    // once its WASM is ready, which can be after the loading state on a busy machine.
    for (let i = 0; i < 200 && !ws; i += 1) await page.waitForTimeout(50);
    for (let i = 0; i < 6; i += 1) {
      ws!.send(JSON.stringify({
        kind: "event",
        event: { type: "work_queued", project_id: "atlas", work_id: `wi-x${i}`, title: "x", agent_name: "codex", priority: 1 },
        global_context_prompt: "", global_context: { projects: [] },
      }));
      await page.waitForTimeout(40);
    }
    assert.equal(requests, 1);
    hold.open();
    const title = page.locator(".wb-detail-head h3");
    await title.getByText("Task number 9", { exact: true }).waitFor();
    const current = page.locator('.wb-master-row[aria-current="true"]');
    assert.equal(await current.count(), 1);
    assert.match((await current.textContent()) ?? "", /wi-9 /);

    hold = gate();
    await page.getByRole("textbox", { name: "Search work items" }).fill("wi-23");
    await page.locator(".wb-master-row", { hasText: "Task number 23" }).click();
    await pending.getByRole("heading", { name: "Task number 23" }).waitFor();
    hold.open();
    await title.getByText("Task number 23").waitFor();
    assert.equal(await sawEmpty(), false);

    await page.getByRole("textbox", { name: "Model override (optional)" }).waitFor();
    await page.getByRole("textbox", { name: "Extra recovery instructions (optional)" }).waitFor();
  });
});

test("a missing work item explains itself, and failed pills are red", { skip }, async () => {
  await withStudio({ path: "/?view=work&project=atlas&work=wi-999", api: workApi }, async (page) => {
    const error = page.getByTestId("work-detail-error");
    await error.getByText("work item not found").waitFor();
    await error.getByRole("button", { name: "Try again" }).waitFor();
    assert.equal(await page.getByText("Select a work item").count(), 0);

    await page.locator(".wb-master-row", { hasText: "Task number 160" }).click();
    const pill = page.locator(".wb-detail-head .status-failed");
    await pill.waitFor();
    assert.deepEqual(await pill.evaluate(colors), [RED_TEXT, RED_FILL]);
    const rowPill = page.locator(".wb-master-row .status-failed");
    assert.deepEqual(await rowPill.evaluate(colors), [RED_TEXT, RED_FILL]);
    assert.notEqual(
      (await page.locator(".wb-master-row .status-completed").first().evaluate(colors))[1],
      RED_FILL
    );
    await shot(page, "work-failed");
  });
});

// ---- Goals

test("goal dispatches keep line breaks, separate the mode from the title, and flag failures", { skip }, async () => {
  const note = "Dispatch failed:\n- Summary: tests broke\n- Next: retry";
  const dispatch = (id: string, status: string, resolution_note: string | null) => ({
    id, goal_id: "g", goal_title: "G", project_id: "atlas", title: "End-to-end pass", prompt: "", provider: "p",
    required_harness: "agy", rationale: "", status, created_at: "2026-12-22T10:00:00Z", resolution_note,
    dispatch_mode: "qa_pass", target_agent_profile_id: "human-trier",
  });
  const overview = {
    config: {
      enabled: true, veto_window_secs: 60, reserve_floor_percent: 20, max_concurrent_goal_runs: 2,
      evaluation_interval_secs: 900, idle_grace_secs: 300, target_landing_buffer_hours: 3,
    },
    cluster_idle: false, idle_secs: 0, active_builders_count: 0, goals: [], project_allocations: [],
    analytics: { pace_insights: [], model_daily: [] },
    dispatches: [dispatch("gd-1", "failed", note), dispatch("gd-2", "completed", "Done")],
  };
  await withStudio(
    { path: "/?view=automation&tab=goals", api: (_m, p) => (p.startsWith("/api/goals") ? [200, { ok: true, overview }] : [200, {}]) },
    async (page) => {
      await page.getByText("Recent Goal Dispatches (2)").click();
      const row = page.locator(".goal-dispatch-row.status-failed");
      assert.match((await row.textContent()) ?? "", /^\[failed\] QA:human-trier End-to-end pass/);
      const noteEl = row.locator(".goal-resolution-note");
      assert.equal(await noteEl.textContent(), note);
      assert.equal(await noteEl.evaluate((el) => getComputedStyle(el).whiteSpace), "pre-wrap");
      const lines = await noteEl.evaluate((el) => {
        const range = document.createRange();
        range.selectNodeContents(el);
        return new Set(Array.from(range.getClientRects()).map((r) => Math.round(r.top))).size;
      });
      assert.equal(lines, 3);
      assert.deepEqual(await row.locator(".goal-dispatch-status").evaluate(colors), [RED_TEXT, RED_FILL]);
      const done = page.locator(".goal-dispatch-row.status-completed .goal-dispatch-status");
      assert.notEqual((await done.evaluate(colors))[1], RED_FILL);
      await noteEl.scrollIntoViewIfNeeded();
      await shot(page, "goals-dispatches");
    }
  );
});

// ---- Resources

const quota = (provider: string, status: string, remaining?: number) => ({
  provider, display_name: provider, harnesses: [], source_node: "local", status, fetched_at: "",
  error: status === "error" ? "HTTP 401" : null,
  windows: remaining === undefined ? [] : [{ id: "weekly", label: "Weekly", window: "weekly", remaining_percent: remaining, used_percent: 100 - remaining }],
});
const machine = (label: string) => ({
  node_id: label, node_label: label, role: "leader", os: "linux", arch: "x86_64", environment: "wsl2", online: true,
  pressure_level: "elevated", logical_cpus: 16, cpu_usage_percent: 12, mem_total_mib: 32000, mem_used_mib: 9000,
  mem_used_percent: 28, disk_total_gib: 1000, disk_used_gib: 880, disk_available_gib: 120, disk_used_percent: 88,
  disk_available_percent: 12, availability_score: 50, estimated_availability: "available", waiting_agents_count: 0,
  active_agents: [], available_harnesses: ["codex"], capabilities: [], shared_hardware_peers: ["sandbox"],
  provider_quotas: [quota("Codex", "ok", 80), quota("Claude", "error"), quota("Gemini", "unconfigured")],
});

for (const [width, height] of [[1440, 900], [1680, 983]]) {
  test(`Resources loads honestly and machine cards read cleanly at ${width}x${height}`, { skip }, async () => {
    const report = {
      machines: ["ubuntu-wsl", "archlinux", "macbook-pro", "sandbox"].map(machine),
      shared_host_pools: [], provider_quotas: [], recent_placements: [],
    };
    const sample = gate();
    await withStudio({ path: "/", viewport: { width, height } }, async (page) => {
      await page.route("**/api/capacity**", async (route) => {
        await sample.opened;
        await reply(route, { ok: true, report });
      });
      await page.goto(new URL("/?view=resources", page.url()).href);
      await page.getByText("— machines online", { exact: true }).waitFor();
      assert.equal(await page.getByText(/0\/0 machines|Machines \(0\)|No cluster machines/).count(), 0);
      sample.open();
      await page.getByText("4/4 machines online").waitFor();

      const cards = await page.locator(".wb-machine-card").evaluateAll((els) =>
        els.map((card) => {
          const rows = (sel: string) => {
            const range = document.createRange();
            range.selectNodeContents(card.querySelector(sel)!);
            return new Set(Array.from(range.getClientRects()).map((r) => Math.round(r.top))).size;
          };
          const name = card.querySelector<HTMLElement>(".wb-machine-name")!;
          const badge = card.querySelector(".wb-pressure-badge")!.getBoundingClientRect();
          return {
            nameRows: rows(".wb-machine-name"),
            nameCut: name.scrollWidth - name.clientWidth,
            metaRows: rows(".wb-machine-title .wb-meta-xs"),
            badgeInside: badge.right <= card.getBoundingClientRect().right,
          };
        })
      );
      for (const card of cards) {
        assert.equal(card.nameRows, 1);
        assert.ok(card.nameCut <= 0);
        assert.ok(card.metaRows <= 3, `metadata used ${card.metaRows} lines`);
        assert.ok(card.badgeInside);
      }
      const pill = (name: string) =>
        page.locator(".wb-machine-card").first().locator(".wb-chip-wrap span", { hasText: name }).getAttribute("class");
      assert.equal(await pill("Codex: 80% left"), "wb-pill-ok");
      assert.equal(await pill("Claude: error"), "wb-pill-danger");
      assert.equal(await pill("Gemini: unconfigured"), "wb-pill-muted");
      await shot(page, `resources-${width}`);
    });
  });
}

// ---- Execution Dock evidence

const project = (id: string, bound: boolean) => ({
  project: {
    id, name: id, aliases: [], summary: "", default_agent: "codex", created_at: "2026-12-01T00:00:00Z",
    properties: {
      git_repo: bound ? { state: "acquired", value: { worker_id: "local", path: `/repo/${id}` } } : { state: "missing" },
      preferred_harness: "codex", preferred_model: "", builder_paused: false,
    },
  },
  stack: { active: null, active_items: [], queued: [], recent_completed: [] },
  kb_documents: [], stack_revision: 1,
});

test("Workspace Evidence loads for a bound repo, and Refresh fetches it again", { skip }, async () => {
  const projects = [project("atlas", true), project("zephyr", false)];
  const snapshot = baseSnapshot(
    projects.map(({ project: p }) => ({ type: "project_upserted", project_id: p.id, name: p.id, summary: "", default_agent: "codex" })),
    projects
  );
  let fetches = 0;
  let mode: "ok" | "fail" = "ok";
  await withStudio({ path: "/", snapshot }, async (page) => {
    await page.route("**/api/projects/evidence**", async (route) => {
      if (new URL(route.request().url()).searchParams.get("project_id") !== "atlas") {
        return reply(route, { ok: true, evidence: null });
      }
      fetches += 1;
      if (mode === "fail") return reply(route, { ok: false, error: "peer timeout" }, 500);
      return reply(route, { ok: true, evidence: {
        workspace_path: "/repo/atlas", exists: true, is_git_repo: true, branch: "master", head_commit: `head-${fetches}`,
        status_short: "", diff_stat: "", changed_files: [], recent_commits: [],
      } });
    });
    await page.getByRole("button", { name: /^Inspect atlas/ }).first().click();
    const card = page.locator(".card", { hasText: "Workspace Evidence (atlas)" });
    await card.getByText(/head: head-\d/).waitFor();
    assert.equal(await page.getByTestId("workspace-evidence-notice").count(), 0);

    const refresh = card.getByRole("button", { name: "Refresh workspace evidence" });
    const before = fetches;
    await refresh.click();
    await card.getByText(`head: head-${before + 1}`).waitFor();
    await shot(page, "evidence");

    mode = "fail";
    await refresh.click();
    await card.getByText(/Couldn't refresh.*peer timeout/).waitFor();
    assert.equal(await card.getByText(/head: head-/).count(), 1, "the last good evidence stays");

    await page.getByRole("button", { name: /^Inspect zephyr/ }).first().click();
    await page.getByText("No repo is bound to this project yet.").waitFor();
  });
});

// ---- Time Travel

test("Jump to Live follows new events until the operator steps back", { skip }, async () => {
  let ws: import("playwright").WebSocketRoute | null = null;
  const events = [
    { type: "project_upserted", project_id: "atlas", name: "Atlas", summary: "", default_agent: "codex" },
    { type: "work_queued", project_id: "atlas", work_id: "wi-1", title: "One", agent_name: "codex", priority: 1 },
  ];
  await withStudio(
    { path: "/?view=time_travel", snapshot: baseSnapshot(events, []), onSocket: (s) => (ws = s) },
    async (page) => {
      const send = (event: unknown) =>
        ws!.send(JSON.stringify({ kind: "event", event, global_context_prompt: "", global_context: { projects: [] } }));
      const jump = page.getByRole("button", { name: "Jump to Live" });
      const card = page.getByTestId("tt-project-atlas");
      await page.getByText("Event 2 / 2").waitFor();
      await page.getByRole("button", { name: "◀ Prev" }).click();
      await page.getByText("Event 1 / 2").waitFor();
      await page.getByTestId("time-travel-follow").getByText("Paused").waitFor();

      await jump.click();
      await page.getByText("Event 2 / 2").waitFor();
      await card.getByText("1 queued").waitFor();
      assert.equal(await jump.isDisabled(), true);

      send({ type: "work_activated", project_id: "atlas", work_id: "wi-1", title: "One", agent_name: "codex" });
      for (let i = 2; i <= 9; i += 1) {
        send({ type: "work_queued", project_id: "atlas", work_id: `wi-${i}`, title: `T${i}`, agent_name: "codex", priority: 1 });
      }
      await page.getByText("Event 11 / 11").waitFor();
      await card.getByText("1 active").waitFor();
      await card.getByText("8 queued").waitFor();
      assert.equal(await jump.isDisabled(), true);
      await page.getByTestId("time-travel-follow").getByText("Following live").waitFor();
      await shot(page, "time-travel");

      await page.getByRole("button", { name: "◀ Prev" }).click();
      send({ type: "work_queued", project_id: "atlas", work_id: "wi-10", title: "T10", agent_name: "codex", priority: 1 });
      await page.getByText("Event 10 / 12").waitFor();

      // Stepping forward to the end is not following, so the button must still work there.
      await page.getByRole("button", { name: "Next ▶" }).click();
      await page.getByRole("button", { name: "Next ▶" }).click();
      await page.getByText("Event 12 / 12").waitFor();
      assert.equal(await jump.isDisabled(), false);
    }
  );
});

// ---- Agent Hall & Forge Deck

const unit = (over: Record<string, unknown>) => ({
  role_id: "human_trier", icon_glyph: "QA", accent_color: "#fb923c", description: "", live_status: "idle",
  prompt_ids: [], capabilities: [], privileges: [], tools: [], attached_tools: [], skills: [], process_contexts: [],
  recent_runs: 19, recent_errors: 2, avg_cache_hit_pct: 0, total_recent_tokens: 0, harness: "harness-core", ...over,
});
const span = (i: number) => ({
  span_id: `s${i}`, status: i < 5 ? "failed" : "completed", model: "m", duration_ms: 1000, tool_calls: [],
  input_tokens: 1, cached_input_tokens: 0, output_tokens: 1, started_at: "2026-12-29T10:00:00Z", db_changes: [],
});

test("Forge Deck telemetry, status, and errors agree for the Human Trier engine and persona", { skip }, async () => {
  const api: ApiHandler = (_m, p) => {
    if (p === "/api/agents/directory")
      return [200, { ok: true, directory: { entities: [
        unit({ entity_id: "human_trier", building_id: "human_trier", category: "control_plane", display_name: "Human Trier QA", effective_model: "m" }),
        unit({ entity_id: "agent_hall:human-trier", building_id: "agent_hall:human-trier", category: "agent_hall", display_name: "Human Trier", custom_profile_id: "human-trier" }),
      ] } }];
    if (p === "/api/context/system-prompts") return [200, { ok: true, catalog: { entries: [] } }];
    if (/^\/api\/debug\/building\/(human_trier|agent_hall(:|%3A)human-trier)$/.test(p))
      return [200, { ok: true, snapshot: {
        building_id: p, building_label: "", recent_spans: Array.from({ length: 25 }, (_, i) => span(i)),
        active_span: { ...span(99), status: "running", harness: "agy" }, recent_db_changes: [],
        total_input_tokens: 0, total_output_tokens: 0, total_cached_input_tokens: 0, generated_at: "",
      } }];
    return [200, {}];
  };
  await withStudio({ path: "/", api }, async (page) => {
    await page.getByRole("button", { name: /Agent Deck/ }).click();
    for (const name of ["Human Trier QA", "Human Trier"]) {
      const card = page.locator(".fd-unit-card", { has: page.getByText(name, { exact: true }) });
      await card.click();
      await page.getByRole("tab", { name: /^TELEMETRY/ }).click();
      await page.getByRole("tab", { name: "TELEMETRY (25)" }).waitFor();
      await page.getByText("RECENT EXECUTION SPANS (25)").waitFor();
      assert.equal(await page.locator(".fd-span-list > *").count(), 25);
      await page.getByTestId("deck-active-span").getByText("running", { exact: true }).waitFor();
      await card.getByText("5 ERR").waitFor();
      await card.getByRole("img", { name: "Status: running" }).waitFor();
      await shot(page, `deck-${name.replace(/ /g, "-")}`);
    }
  });
});

test("the deck picks up a run that starts while it is open, without losing a draft", { skip }, async () => {
  let live = "idle";
  const api: ApiHandler = (_m, p) =>
    p === "/api/agents/directory"
      ? [200, { ok: true, directory: { entities: [
          unit({ entity_id: "human_trier", building_id: "human_trier", category: "control_plane", display_name: "Human Trier QA", effective_model: "m", model_slot: "human_trier", live_status: live }),
        ] } }]
      : p === "/api/context/system-prompts" ? [200, { ok: true, catalog: { entries: [] } }] : [200, {}];
  await withStudio({ path: "/", api }, async (page) => {
    await page.getByRole("button", { name: /Agent Deck/ }).click();
    const card = page.locator(".fd-unit-card");
    await card.getByRole("img", { name: "Status: idle" }).waitFor();
    const draft = page.locator('input[list="fd-catalog-models"]').first();
    await draft.fill("my-draft-model");
    live = "running";
    await card.getByRole("img", { name: "Status: running" }).waitFor({ timeout: 15_000 });
    assert.equal(await draft.inputValue(), "my-draft-model");
  });
});

test("the Agent Hall model select shows the whole default model name", { skip }, async () => {
  const api: ApiHandler = (_m, p) => {
    if (p === "/api/agents/directory")
      return [200, { ok: true, directory: { entities: [
        unit({ entity_id: "human_trier", building_id: "human_trier", category: "control_plane", display_name: "Human Trier QA", effective_model: "agy/gemini-4-neon-xhigh" }),
      ] } }];
    if (p.includes("/agents"))
      return [200, { ok: true, profiles: [{
        id: "human-trier", project_id: "*", origin: "builtin", agent_kind: "human_trier", name: "Human Trier",
        description: "", job_instructions: "", access: "read_only", context_policy: "strict", enabled: true,
      }] }];
    return [200, {}];
  };
  await withStudio({ path: "/?view=automation&tab=agents", api }, async (page) => {
    const select = page.getByLabel("Run model override");
    await page.locator("option", { hasText: "agy/gemini-4-neon-xhigh" }).waitFor({ state: "attached" });
    const fit = await select.evaluate((el: HTMLSelectElement) => {
      const css = getComputedStyle(el);
      const ctx = document.createElement("canvas").getContext("2d")!;
      ctx.font = `${css.fontWeight} ${css.fontSize} ${css.fontFamily}`;
      const text = el.selectedOptions[0].textContent!;
      const room = el.clientWidth - parseFloat(css.paddingLeft) - parseFloat(css.paddingRight) - 20;
      return { text, spare: room - ctx.measureText(text).width };
    });
    assert.equal(fit.text, "Profile default (agy/gemini-4-neon-xhigh)");
    assert.ok(fit.spare >= 0, `label is ${-fit.spare}px too wide`);
    await shot(page, "agent-hall-select");
  });
});

// ---- Split Factory

test("Split Factory draws its status chips inside the 459px pane", { skip }, async () => {
  const events = ["atlas", "zephyr", "hazy-trade", "wishlist"].flatMap((id) => [
    { type: "project_upserted", project_id: id, name: id, summary: "", default_agent: "codex" },
    { type: "work_queued", project_id: id, work_id: "wi-1", title: "One", agent_name: "codex", priority: 1 },
  ]);
  await withStudio({ path: "/", viewport: { width: 1440, height: 900 }, snapshot: baseSnapshot(events, []) }, async (page) => {
    // Records each status chip label the canvas draws, with its extent in CSS pixels.
    await page.addInitScript(() => {
      const log: Array<{ text: string; left: number; right: number; pane: number }> = [];
      (window as unknown as { chips: typeof log }).chips = log;
      const original = CanvasRenderingContext2D.prototype.fillText;
      CanvasRenderingContext2D.prototype.fillText = function (text: string, x: number, y: number, max?: number) {
        if (/ · /.test(text) && this.textAlign !== "center") {
          const scale = this.getTransform().a || 1;
          const width = this.measureText(text).width;
          log.push({ text, left: x, right: x + width, pane: this.canvas.width / scale });
        }
        return max === undefined ? original.call(this, text, x, y) : original.call(this, text, x, y, max);
      };
    });
    await page.goto(new URL("/?view=resources", page.url()).href);
    await page.locator(".studio-nav-bar").getByRole("button", { name: "Split Factory" }).click();
    await page.locator(".split-factory-pane").waitFor();
    await page.waitForFunction(() => (window as unknown as { chips: unknown[] }).chips.length > 0);
    await page.waitForTimeout(800);
    const cut = await page.evaluate(() =>
      (window as unknown as { chips: Array<{ text: string; left: number; right: number; pane: number }> }).chips.filter(
        (c) => (c.left < c.pane && c.right > c.pane + 0.5) || (c.right > 0 && c.left < -0.5)
      )
    );
    assert.deepEqual(cut, []);
    await shot(page, "split-factory");
  });
});
