/** Phone Split Factory: a canvas you can see past its controls, and Work details that wrap long links. */
import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";

import { baseSnapshot, skipBrowser as skip, withStudio, type ApiHandler } from "./support/studioHarness.ts";

type Page = import("playwright").Page;

const shot = async (page: Page, name: string) => {
  const dir = process.env.STUDIO_SHOTS;
  if (dir) await page.screenshot({ path: path.join(dir, `${name}.png`) });
};

const PHONE = { width: 390, height: 844 };
const TABLET = { width: 768, height: 1024 };
const DESKTOP = { width: 1440, height: 900 };

const IDS = ["atlas", "borealis", "cygnus", "draco", "eridanus", "fornax", "gemini"];
const snapshot = baseSnapshot(
  IDS.map((id) => ({ type: "project_upserted", project_id: id, name: `Project ${id}`, summary: "", default_agent: "codex" })),
  IDS.map((id) => ({
    project: { id, name: `Project ${id}`, summary: "", default_agent: "codex", stack_revision: 1, properties: {} },
    stack: { active: null, queued: [], recent_terminal: [] },
    kb_files: [],
  }))
);

const URL_LONG = `https://www.sciencebase.gov/catalog/item/${"5f8a7c9e82ce1b0b".repeat(8)}?format=json&fields=${"title,files,webLinks,".repeat(6)}`;
const PATH_LONG = `src/${"deeply_nested_module_name/".repeat(8)}index.generated.ts`;
const TOKEN = "a1b2c3d4".repeat(16);
const DETAIL = {
  project_id: "atlas", project_name: "Project atlas", work_item_id: "wi-0",
  permanent_uri: `anvil://atlas/work/wi-0-${TOKEN}`, title: `Import ${URL_LONG}`,
  status: "completed", review_status: "pending_review", priority: 5, origin: "operator", assigned_agent: "codex",
  assigned_machine: "build-host", assigned_thread_id: `thread-${TOKEN}`,
  required_harness: "codex", required_model: `openai-codex/${TOKEN}`,
  original_request: [
    `Fetch ${URL_LONG} and [the same file](${URL_LONG}).`,
    `- Bullet ${URL_LONG}`,
    `- [ ] Task ${URL_LONG}`,
    `> Quote ${URL_LONG}`,
    `Inline \`${TOKEN}\` code.`,
    `\`\`\`\ncurl ${URL_LONG}\n\`\`\``,
    `| Name | Link |\n| --- | --- |\n| Survey | ${URL_LONG} |`,
  ].join("\n\n"),
  prompt: `Run ${URL_LONG}`, creation_reason: `See ${URL_LONG}`, progress_note: `At ${URL_LONG}`,
  completion_summary: `Saved ${URL_LONG}`, last_reopen_reason: `Broken ${URL_LONG}`, reopen_count: 1,
  source_messages: [{ message_id: "m1", history_seq: 1 }],
  dependencies: [{ work_item_id: "wi-1", title: `Needs ${URL_LONG}`, status: "completed", satisfied: true }],
  files_modified: [PATH_LONG],
  verification_evidence: [{
    id: "ev", title: `Checked ${URL_LONG}`, kind: "command", status: "passed", summary: URL_LONG,
    running_version: TOKEN, observed_behavior: URL_LONG, command: `curl ${URL_LONG}`, exit_code: 0,
  }],
  execution_spans: [{
    span_id: "s1", building_label: TOKEN, kind: "builder", model: TOKEN, status: "completed", duration_ms: 10,
    tool_calls: [], input_tokens: 1, output_tokens: 2, reasoning_summary: URL_LONG, failure_detail: URL_LONG,
    output_text: URL_LONG,
  }],
  steering_history: [{ id: "st", directive: `Use ${URL_LONG}`, created_at: "2026-12-22T10:00:00Z" }],
  lifecycle_history: [{
    seq: 1, kind: "completed", summary: `Done ${URL_LONG}`, actor: TOKEN, timestamp: "2026-12-22T10:00:00Z", detail: URL_LONG,
  }],
  checkpoints: [{
    checkpoint_id: `cp-${TOKEN}`, project_id: "atlas", work_item_id: "wi-0", harness_kind: "codex", model: TOKEN,
    worker_id: "build-host", trigger_reason: "manual", status: "captured", created_at: "2026-12-22T10:00:00Z",
    dirty_files: [PATH_LONG], objective: URL_LONG, completed_actions: [URL_LONG], outstanding_actions: [URL_LONG],
  }],
};
const WORK = [0, 1].map((i) => ({
  project_id: "atlas", project_name: "Project atlas", work_item_id: `wi-${i}`, title: `Work item number ${i}`,
  permanent_uri: `anvil://atlas/work/wi-${i}`, status: "completed", agent_name: "codex", review_status: "pending_review",
  evidence_count: 1, files_modified_count: 1,
}));
const NODE = { node_id: "node-a", label: "studio-build-host-01", created_at: "2026-12-01T00:00:00Z" };
const api: ApiHandler = (_method, pathname) => {
  if (pathname === "/api/work-items") return [200, { ok: true, items: WORK }];
  if (/^\/api\/work-items\/./.test(pathname)) return [200, { ok: true, detail: DETAIL }];
  if (pathname === "/api/checkpoints") return [200, { ok: true, checkpoints: [] }];
  if (pathname === "/api/daemon/status") {
    const role = { role: "leader", term: 4 };
    return [200, { attached: true, daemon: { ok: true, node: NODE, role, head_cursor: { term: 4, seq: 1 } } }];
  }
  return [200, {}];
};

const open = (viewport: typeof PHONE, view: string, run: (page: Page) => Promise<void>, layout = {}) =>
  withStudio(
    { path: `/?view=${view}`, viewport, layout: { factorySplitMode: true, dockOpen: false, ...layout }, snapshot, api },
    async (page) => {
      await page.locator(".project-mats-count").getByText("7/7", { exact: true }).waitFor();
      await run(page);
    }
  );
const box = async (page: Page, sel: string) => (await page.locator(sel).first().boundingBox())!;
const chips = (page: Page) => page.locator(".project-mats-chips");
const docOverflow = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth - innerWidth);

// ---- Canvas room

test("phone Split leaves the canvas tall and its middle clear", { skip }, async () => {
  await open(PHONE, "work", async (page) => {
    await page.getByText("studio-build-host-01").first().waitFor();
    await shot(page, "phone-split");
    const canvas = await box(page, ".iso-viewport");
    const work = await box(page, ".wb-view-container");
    assert.ok(canvas.height >= 220, `canvas is ${canvas.height}px tall`);
    assert.ok(work.height >= 340, `Work is ${work.height}px tall`);
    assert.equal(await docOverflow(page), 0);
    // The controls keep to one line in the bottom corners.
    const [zoom, mats] = [await box(page, ".zoom-pill"), await box(page, ".project-mats-bar")];
    const top = Math.min(zoom.y, mats.y);
    assert.ok(canvas.y + canvas.height - top <= 44, "controls stay at the bottom edge");
    assert.ok(zoom.x - canvas.x <= 10 && canvas.x + canvas.width - (mats.x + mats.width) <= 10);
    assert.ok(mats.x - (zoom.x + zoom.width) >= 60, "with the canvas visible between them");
    // Every header control is on screen, and playback is still there.
    const cut = await page.locator(".studio-nav-bar").evaluate((el) =>
      [...el.querySelectorAll("button")].filter((b) => {
        const r = b.getBoundingClientRect();
        return r.left < 0 || r.right > innerWidth || !b.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2));
      }).map((b) => b.textContent)
    );
    assert.deepEqual(cut, []);
    assert.ok((await box(page, ".timeline-dock")).height <= 60);
    await page.getByRole("button", { name: "Step back 1 event" }).click();
    await page.getByRole("button", { name: /^Live \(\+/ }).click();
    const archive = page.locator(".timeline-archive-btn");
    await archive.scrollIntoViewIfNeeded();
    const r = (await archive.boundingBox())!;
    assert.ok(r.x >= 0 && r.x + r.width <= PHONE.width, "the last playback control can be swiped to");
  });
});

test("Tracks stay inside the phone Split playback bar", { skip }, async () => {
  await open(PHONE, "work", async (page) => {
    assert.ok((await box(page, ".iso-viewport")).height >= 170);
    assert.equal(await docOverflow(page), 0);
  }, { showParallelTracks: true });
});

for (const [name, viewport, view] of [
  ["phone Split", PHONE, "work"],
  ["phone Factory", PHONE, "factory"],
  ["tablet Split", TABLET, "work"],
] as const) {
  test(`the Mats list starts folded and opens on tap (${name})`, { skip }, async () => {
    await open(viewport, view, async (page) => {
      const toggle = page.locator(".project-mats-toggle");
      assert.equal(await chips(page).count(), 0);
      assert.equal(await toggle.getAttribute("aria-expanded"), "false");
      const before = await box(page, ".project-mats-toggle");
      assert.ok(before.height >= 28, "big enough to tap");
      await toggle.click();
      assert.equal(await toggle.getAttribute("aria-expanded"), "true");
      await shot(page, `mats-open-${viewport.width}-${view}`);
      const canvas = await box(page, ".iso-viewport");
      const list = await box(page, ".project-mats-chips");
      const zoom = await box(page, ".zoom-pill");
      assert.ok(list.width >= Math.min(300, canvas.width - 40), `list is ${list.width}px wide`);
      assert.ok(list.x >= canvas.x && list.x + list.width <= canvas.x + canvas.width && list.y >= canvas.y);
      assert.ok(list.y + list.height <= zoom.y, "above the zoom controls, not over them");
      if (view === "work") assert.ok(list.height <= 44, "one swipeable row");
      assert.deepEqual(await box(page, ".project-mats-toggle"), before, "the toggle does not move");
      const last = chips(page).getByRole("button", { name: /gemini mat on Factory/ });
      await last.click();
      await page.locator(".project-mats-count").getByText("6/7", { exact: true }).waitFor();
      assert.equal(await docOverflow(page), 0);
      await toggle.click();
      assert.equal(await chips(page).count(), 0);
    });
  });
}

test("Desktop keeps the Mats list open, and phone taps do not change that", { skip }, async () => {
  await open(DESKTOP, "work", async (page) => {
    assert.equal(await chips(page).count(), 1);
    await page.setViewportSize(PHONE);
    await chips(page).waitFor({ state: "detached" });
    await page.locator(".project-mats-toggle").click();
    await page.locator(".project-mats-toggle").click();
    await page.setViewportSize(DESKTOP);
    await chips(page).waitFor();
    await shot(page, "desktop-split");
  });
});

// ---- Work details

for (const [viewport, split] of [[DESKTOP, true], [DESKTOP, false], [TABLET, true], [PHONE, true], [PHONE, false]] as const) {
  test(`long links wrap inside Work details (${viewport.width}px, split ${split ? "on" : "off"})`, { skip }, async () => {
    const layout = { factorySplitMode: split, dockOpen: false };
    await withStudio({ path: "/?view=work", viewport, layout, snapshot, api }, async (page) => {
      await page.getByTestId("work-original-request").waitFor();
      const audit = await page.locator(".wb-detail-pane").evaluate((pane) => {
        pane.querySelectorAll("details").forEach((d) => (d.open = true));
        const edge = pane.getBoundingClientRect().right;
        const range = document.createRange();
        const texts: string[] = [];
        const walker = document.createTreeWalker(pane, NodeFilter.SHOW_TEXT);
        while (walker.nextNode()) {
          const el = walker.currentNode.parentElement!;
          if (el.closest("option, select")) continue;
          range.selectNodeContents(walker.currentNode);
          const right = Math.max(...[...range.getClientRects()].map((r) => r.right), 0);
          if (right > edge) texts.push(`${el.className || el.tagName}: ${el.textContent!.slice(0, 30)}`);
        }
        return {
          pane: pane.scrollWidth - pane.clientWidth,
          inner: [...pane.querySelectorAll("*")]
            .filter((el) => !/^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName) && el.clientWidth > 0 && el.scrollWidth > el.clientWidth + 1)
            .map((el) => `${el.tagName}.${el.className}: ${el.scrollWidth} > ${el.clientWidth}`),
          texts,
          // Status words are not broken mid-word to make room for a long neighbour.
          brokenPills: [...pane.querySelectorAll(".wb-iv-head > [class*='wb-pill']")]
            .filter((el) => el.getBoundingClientRect().height > 40)
            .map((el) => el.textContent),
        };
      });
      await page.getByTestId("work-original-request").scrollIntoViewIfNeeded();
      await shot(page, `detail-${viewport.width}-${split ? "split" : "full"}`);
      if (process.env.STUDIO_SHOTS) {
        await page.locator(".wb-detail-scroll > :last-child").scrollIntoViewIfNeeded();
        await shot(page, `detail-end-${viewport.width}-${split ? "split" : "full"}`);
      }
      assert.deepEqual(audit, { pane: 0, inner: [], texts: [], brokenPills: [] });
      assert.equal(await docOverflow(page), 0);
    });
  });
}
