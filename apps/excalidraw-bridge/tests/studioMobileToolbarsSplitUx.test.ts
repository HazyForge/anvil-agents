/** Phone toolbars (split off and on), the remembered desktop dock, and picking mats in Split Factory. */
import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";

import { baseSnapshot, skipBrowser as skip, withStudio, type ApiHandler } from "./support/studioHarness.ts";
import { clampDockWidth, clampSplitFactoryWidth, loadStudioLayoutPrefs } from "../src/layoutPrefs.ts";

type Page = import("playwright").Page;

const shot = async (page: Page, name: string) => {
  const dir = process.env.STUDIO_SHOTS;
  if (dir) await page.screenshot({ path: path.join(dir, `${name}.png`) });
};

const PHONE = { width: 390, height: 844 };
const DESKTOP = { width: 1440, height: 900 };
const KEY = "anvil_studio_layout_v2:";

const IDS = ["atlas", "borealis", "cygnus"];
const snapshot = baseSnapshot(
  IDS.map((id) => ({ type: "project_upserted", project_id: id, name: `Project ${id}`, summary: "", default_agent: "codex" })),
  IDS.map((id) => ({
    project: { id, name: `Project ${id}`, summary: "", default_agent: "codex", stack_revision: 1, properties: {} },
    stack: { active: null, queued: [], recent_terminal: [] },
    kb_files: [],
  }))
);

const WORK = Array.from({ length: 60 }, (_, i) => ({
  project_id: "atlas", project_name: "Project atlas", work_item_id: `wi-${i}`, title: `Work item number ${i}`,
  status: "queued", agent_name: "codex", review_status: "not_ready", evidence_count: 0, files_modified_count: 0,
}));
const INBOX = Array.from({ length: 12 }, (_, i) => ({
  id: `done-${i}`, category: "completed_awaiting_inspection", severity: "normal", title: `Finished ${i}`,
  summary: "Ready to review", project_id: "atlas", project_name: "Project atlas", work_item_id: `wi-${i}`,
  created_at: "2026-12-22T10:00:00Z", details: [],
  actions: [{ kind: "approve_work", label: "Acknowledge", style: "primary", project_id: "atlas", work_item_id: `wi-${i}` }],
}));
const api: ApiHandler = (_method, pathname) => {
  if (pathname === "/api/work-items") return [200, { ok: true, items: WORK }];
  if (pathname === "/api/checkpoints") return [200, { ok: true, checkpoints: [] }];
  if (pathname.startsWith("/api/inbox")) {
    return [200, {
      ok: true,
      inbox: {
        generated_at: "2026-12-22T10:00:00Z", total_count: 12, critical_count: 2, curated_entries: [], entries: INBOX,
        counts_by_category: { completed_awaiting_inspection: 12 },
      },
    }];
  }
  if (pathname === "/api/capacity") {
    return [200, { ok: true, report: { sampled_at: "2026-12-22T10:00:00Z", machines: [], provider_quotas: [], recent_placements: [] } }];
  }
  return [200, {}];
};

const dock = (page: Page) => page.locator("[role='complementary'][aria-label='Execution Dock']");
const saved = (page: Page, scope = "default") =>
  page.evaluate((key) => JSON.parse(localStorage.getItem(key)!), KEY + scope);

// ---- Saved widths

test("loading on a phone keeps the saved desktop pane widths", () => {
  const stored = JSON.stringify({ dockOpen: true, dockWidth: 700, splitFactoryWidth: 800 });
  const g = globalThis as { window?: unknown };
  g.window = { innerWidth: 390, innerHeight: 844, localStorage: { getItem: () => stored } };
  try {
    const prefs = loadStudioLayoutPrefs();
    assert.deepEqual([prefs.dockOpen, prefs.dockWidth, prefs.splitFactoryWidth], [true, 700, 800]);
  } finally {
    delete g.window;
  }
  assert.deepEqual([700, 9999, 10].map((px) => clampDockWidth(px, 1440)), [700, 748, 320]);
  assert.equal(clampDockWidth(700, 1024), 532, "drawn no wider than the window allows");
  assert.deepEqual([460, 9999, 10].map((px) => clampSplitFactoryWidth(px, 1440)), [460, 892, 300]);
});

// ---- Phone toolbars

const TOOLBARS: Record<string, (string | RegExp)[]> = {
  work: ["↻ Refresh", "← Prev", "Next →"],
  inbox: ["Swift Triage", "All Cards", /^✓ Acknowledge/, "🎙 Talk Through Inbox", "✦ Curate Now", "↻ Refresh"],
  resources: ["Focus Mesh in Factory", "↻ Live Sample"],
};

for (const split of [false, true]) {
  for (const [view, names] of Object.entries(TOOLBARS)) {
    test(`${view} toolbar buttons are whole and tappable at 390px (split ${split ? "on" : "off"})`, { skip }, async () => {
      const layout = { factorySplitMode: split };
      await withStudio({ path: `/?view=${view}`, viewport: PHONE, layout, snapshot, api }, async (page) => {
        const main = page.locator(".wb-view-container");
        for (const name of names) {
          const button = main.getByRole(view === "inbox" && /Triage|Cards$/.test(String(name)) ? "tab" : "button", {
            name, exact: typeof name === "string",
          }).first();
          await button.waitFor();
          await button.scrollIntoViewIfNeeded();
          const hit = await button.evaluate((el) => {
            const r = el.getBoundingClientRect();
            const reach = [r.left + 3, r.right - 3].every((x) =>
              el.contains(document.elementFromPoint(x, r.top + r.height / 2))
            );
            return { left: r.left, right: r.right, reach, cut: el.scrollWidth > el.clientWidth + 1 };
          });
          assert.ok(hit.left >= 0 && hit.right <= PHONE.width, `${name}: ${JSON.stringify(hit)}`);
          assert.ok(hit.reach && !hit.cut, `${name}: ${JSON.stringify(hit)}`);
        }
        const clipped = await main.evaluate((el) =>
          [...el.querySelectorAll("button, input, select")]
            .filter((c) => c.getBoundingClientRect().right > innerWidth + 0.5)
            .map((c) => c.textContent)
        );
        assert.deepEqual(clipped, []);
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), PHONE.width);
        if (split) {
          const pane = (await page.locator(".split-factory-pane").boundingBox())!;
          const body = (await main.boundingBox())!;
          assert.deepEqual([pane.width, body.width], [390, 390], "stacked at full width");
          assert.ok(pane.y + pane.height <= body.y + 1 && pane.height >= 180 && body.height >= 300);
        }
        await shot(page, `toolbar-${view}${split ? "-split" : ""}`);
      });
    });
  }
}

test("Work keeps its side-by-side list and split on desktop", { skip }, async () => {
  await withStudio({ path: "/?view=work", viewport: DESKTOP, layout: { factorySplitMode: true }, snapshot, api }, async (page) => {
    await page.getByRole("button", { name: "Next →" }).waitFor();
    const box = async (sel: string) => (await page.locator(sel).boundingBox())!;
    const [pane, list, detail] = [await box(".split-factory-pane"), await box(".wb-master-pane"), await box(".wb-detail-pane")];
    assert.equal(Math.round(pane.width), 460);
    assert.equal(Math.round(list.width), 340);
    assert.ok(pane.x + pane.width <= list.x + 1 && list.x + list.width <= detail.x + 1);
  });
});

// ---- Dock preference

test("a phone visit leaves the desktop dock open, and an explicit collapse stays collapsed", { skip }, async () => {
  const layout = { dockOpen: true, dockWidth: 700 };
  await withStudio({ path: "/?view=factory", viewport: DESKTOP, layout, snapshot, api }, async (page) => {
    const visit = (view: string) => page.goto(new URL(`/?view=${view}`, page.url()).href);
    const phoneTour = async () => {
      await page.setViewportSize(PHONE);
      for (const view of ["work", "inbox", "resources", "factory"]) {
        await visit(view);
        await page.locator(".studio-nav-bar").waitFor();
        assert.equal(await dock(page).count(), 0);
      }
      // Using the phone sheet is not a desktop choice either.
      const toggle = page.locator(".studio-nav-bar").getByRole("button", { name: "Dock" });
      await toggle.click();
      await page.getByRole("dialog", { name: "Execution Dock" }).waitFor();
      await page.getByRole("button", { name: "Collapse execution dock" }).click();
      await page.setViewportSize(DESKTOP);
    };
    await dock(page).waitFor();
    await phoneTour();
    await dock(page).waitFor();
    await visit("factory");
    await dock(page).waitFor();
    assert.equal(Math.round((await dock(page).boundingBox())!.width), 700);

    await page.getByRole("button", { name: "Collapse execution dock" }).click();
    await dock(page).waitFor({ state: "detached" });
    await phoneTour();
    await visit("factory");
    const toggle = page.locator(".studio-nav-bar").getByRole("button", { name: "Dock", exact: true });
    await toggle.waitFor();
    assert.equal(await dock(page).count(), 0);
    assert.equal((await saved(page)).dockOpen, false);
    await toggle.click();
    await dock(page).waitFor();
  });
});

test("an older layout from before the node was known does not hide the dock", { skip }, async () => {
  await withStudio({ path: "/?view=factory", viewport: DESKTOP, layout: { dockOpen: true }, snapshot, api }, async (page) => {
    await page.evaluate((key) => localStorage.setItem(key, JSON.stringify({ dockOpen: false })), `${KEY}local`);
    await page.reload();
    await page.locator(".project-mats-bar").waitFor();
    assert.equal(await dock(page).count(), 1);
    assert.equal((await saved(page)).dockOpen, true);
  });
});

test("leaving Live Iso brings back the remembered dock choice", { skip }, async () => {
  for (const dockOpen of [true, false]) {
    await withStudio({ path: "/?view=factory", viewport: DESKTOP, layout: { dockOpen }, snapshot, api }, async (page) => {
      await page.locator(".project-mats-bar").waitFor();
      await page.getByRole("button", { name: /^Admin/ }).click();
      await page.getByRole("button", { name: "● Full-Screen Live Iso" }).click();
      await page.getByRole("button", { name: "Studio", exact: true }).waitFor();
      assert.equal(await dock(page).count(), 0);
      await page.getByRole("button", { name: "Studio", exact: true }).click();
      await page.locator(".studio-nav-bar").getByRole("button", { name: dockOpen ? "Hide Dock" : "Dock", exact: true }).waitFor();
      assert.equal(await dock(page).count(), dockOpen ? 1 : 0);
      assert.equal((await saved(page)).dockOpen, dockOpen);
    });
  }
});

// ---- Split Factory mats

for (const viewport of [DESKTOP, PHONE]) {
  test(`picking a Factory mat in Split keeps the Work view (${viewport.width}px)`, { skip }, async () => {
    const layout = { factorySplitMode: true, hiddenProjects: ["cygnus"] };
    await withStudio({ path: "/?view=work", viewport, layout, snapshot, api }, async (page) => {
      const mats = page.getByRole("region", { name: "Factory pane" }).getByRole("group", { name: "Factory mats" });
      await mats.getByText("Factory mats", { exact: true }).waitFor();
      await mats.getByText("2/3", { exact: true }).waitFor();
      if (viewport === PHONE) await mats.locator(".project-mats-toggle").click(); // starts folded
      const filter = page.getByLabel("Filter work items by project");
      await page.getByRole("button", { name: "Next →" }).waitFor();
      const url = page.url();
      const steps = await page.evaluate(() => history.length);
      const canvas = () => page.locator(".split-factory-pane .iso-canvas").evaluate((el) => (el as HTMLCanvasElement).toDataURL());

      for (const id of ["atlas", "cygnus"]) {
        const before = await canvas();
        const chip = mats.getByRole("button", { name: `Focus Project ${id} in Factory`, exact: true });
        await chip.click();
        assert.equal(await chip.getAttribute("aria-pressed"), "true");
        await page.waitForTimeout(150);
        assert.notEqual(await canvas(), before, "the canvas moved to the project");
        assert.equal(page.url(), url);
        assert.equal(await page.evaluate(() => history.length), steps);
        assert.equal(await filter.inputValue(), "all", "the Work filter is separate");
        assert.equal(await page.locator(".view-nav-btn.active").innerText().then((t) => t.split("\n")[0]), "Work");
      }
      await mats.getByText("3/3", { exact: true }).waitFor(); // a hidden mat is shown when picked
      await shot(page, `split-mats-${viewport.width}`);
    });
  });
}
