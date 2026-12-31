/** Narrow-screen Execution Dock sheet, project inspection, and the empty-floor mat filter. */
import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";

import { baseSnapshot, skipBrowser as skip, withStudio } from "./support/studioHarness.ts";
import { inspectedFirst, restoredMatFilterVerdict } from "../src/layoutPrefs.ts";

type Page = import("playwright").Page;

const shot = async (page: Page, name: string) => {
  const dir = process.env.STUDIO_SHOTS;
  if (dir) await page.screenshot({ path: path.join(dir, `${name}.png`) });
};

const IDS = ["atlas", "borealis", "cygnus", "draco", "eridanus", "fornax", "gemini"];
const PROJECTS = IDS.map((id) => ({
  project: { id, name: `Project ${id}`, summary: `About ${id}`, default_agent: "codex", stack_revision: 1, properties: {} },
  stack: {
    active: id === "gemini" ? { id: "wi-9", title: "Chart the sky", status: "active", agent_name: "codex", priority: 1, steering_notes: [] } : null,
    queued: [],
    recent_terminal: [],
  },
  kb_files: [],
}));
const snapshot = baseSnapshot(
  IDS.map((id) => ({ type: "project_upserted", project_id: id, name: `Project ${id}`, summary: "", default_agent: "codex" })),
  PROJECTS
);
const PHONE = { width: 390, height: 844 };
const DESKTOP = { width: 1440, height: 900 };

const drawer = (page: Page) => page.locator(".studio-drawer");
const count = (page: Page, text: string) => page.locator(".project-mats-count").getByText(text, { exact: true }).waitFor();
const inspect = (page: Page, id: string) =>
  page.locator(".project-mats-bar").getByRole("button", { name: `Inspect Project ${id}`, exact: true });
/** Phones start with the Mats list folded. */
const unfoldMats = (page: Page) => page.locator(".project-mats-toggle[aria-expanded='false']").click();
const savedLayout = (page: Page) =>
  page.evaluate(() => JSON.parse(localStorage.getItem("anvil_studio_layout_v2:default")!));
/** Whether the element is the one a tap at its centre would reach. */
const reachable = (page: Page, selector: string) =>
  page.locator(selector).first().evaluate((el) => {
    const r = el.getBoundingClientRect();
    return el.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2));
  });

// ---- Pure helpers

test("a restored mat filter is dropped only when it hides every known project", () => {
  const mats = (...hidden: boolean[]) => hidden.map((h, i) => ({ id: `p${i}`, hidden: h }));
  assert.equal(restoredMatFilterVerdict([], []), "wait");
  assert.equal(restoredMatFilterVerdict(mats(true), ["p0", "p1"]), "wait", "p1 has not reached the scene");
  assert.equal(restoredMatFilterVerdict(mats(true, true), ["p0", "p1"]), "reset");
  assert.equal(restoredMatFilterVerdict(mats(true, false), ["p0", "p1"]), "keep");
  const full = mats(...Array(8).fill(true));
  assert.equal(restoredMatFilterVerdict(full, [...full.map((m) => m.id), "p8"]), "reset", "only 8 mats fit");
});

test("the inspected project moves to the front and the rest keep their order", () => {
  const order = (id: string | null) => inspectedFirst(PROJECTS.slice(0, 3), id).map((p) => p.project.id);
  assert.deepEqual(order("cygnus"), ["cygnus", "atlas", "borealis"]);
  assert.deepEqual(order(null), ["atlas", "borealis", "cygnus"]);
  assert.deepEqual(order("gone"), ["atlas", "borealis", "cygnus"]);
});

// ---- Narrow Execution Dock

test("on a phone the dock starts closed and opens as a dismissible sheet", { skip }, async () => {
  await withStudio({ path: "/?view=factory", viewport: PHONE, layout: { dockOpen: true, dockTab: "builder" }, snapshot }, async (page) => {
    await count(page, "7/7");
    assert.equal(await drawer(page).count(), 0);
    for (const sel of [".iso-canvas", ".project-mats-toggle", ".timeline-dock input[type=range]"]) {
      assert.ok(await reachable(page, sel), `${sel} is covered`);
    }
    await shot(page, "phone-closed");

    const toggle = page.locator(".studio-nav-bar").getByRole("button", { name: "Dock" });
    const open = async () => {
      await toggle.click();
      await drawer(page).waitFor();
      assert.equal(await toggle.getAttribute("aria-expanded"), "true");
      assert.ok(await drawer(page).evaluate((el) => el.contains(document.activeElement)));
    };
    const closed = async () => {
      await drawer(page).waitFor({ state: "detached" });
      assert.ok(await toggle.evaluate((el) => el === document.activeElement), "focus returns to the toggle");
    };
    await open();
    await shot(page, "phone-open");
    const box = (await drawer(page).boundingBox())!;
    assert.deepEqual([box.x, box.width, Math.round(box.y + box.height)], [0, 390, 844]);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0);
    await page.keyboard.press("Escape");
    await closed();
    await open();
    await page.getByRole("button", { name: "Collapse execution dock" }).click();
    await closed();
    await open();
    await page.locator(".studio-drawer-scrim").click({ position: { x: 195, y: 15 } });
    await closed();

    // Escape belongs to whatever is on top of the sheet.
    await open();
    await page.locator(".cmd-topbar-btn").click();
    await page.locator(".cmd-palette-card").waitFor();
    await page.keyboard.press("Escape");
    await page.locator(".cmd-palette-card").waitFor({ state: "detached" });
    assert.equal(await drawer(page).count(), 1);

    assert.equal((await savedLayout(page)).dockOpen, true, "the desktop choice is left alone");
  });
});

test("shrinking to a phone closes the dock, and widening restores it", { skip }, async () => {
  await withStudio({ path: "/?view=factory", viewport: DESKTOP, layout: { dockOpen: true }, snapshot }, async (page) => {
    await count(page, "7/7");
    await drawer(page).waitFor();
    assert.equal(await page.locator(".studio-drawer-scrim").count(), 0);
    await page.keyboard.press("Escape");
    assert.equal(await drawer(page).count(), 1, "Escape does not close the desktop column");
    await page.setViewportSize(PHONE);
    await drawer(page).waitFor({ state: "detached" });
    await page.setViewportSize({ width: 1024, height: 768 });
    await drawer(page).waitFor();
    const canvas = (await page.locator(".canvas-pane").boundingBox())!;
    assert.ok(canvas.x + canvas.width <= (await drawer(page).boundingBox())!.x + 1, "side by side");
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0);
  });
});

// ---- Inspect

for (const viewport of [DESKTOP, PHONE]) {
  test(`Inspect <project> puts that project first in the dock (${viewport.width}px)`, { skip }, async () => {
    await withStudio({ path: "/?view=factory", viewport, layout: { dockOpen: false, dockTab: "chat" }, snapshot }, async (page) => {
      await count(page, "7/7");
      if (viewport === PHONE) await unfoldMats(page);
      const first = () => page.locator("[data-builder-project]").first().getAttribute("data-builder-project");
      const inspected = async (id: string) => {
        await inspect(page, id).click();
        const panel = page.getByRole("region", { name: `Inspecting Project ${id}` });
        await panel.waitFor();
        await page.waitForFunction(() => document.activeElement?.matches(".project-inspector"));
        assert.equal(await first(), id);
        assert.ok(await reachable(page, ".project-inspector"));
        assert.equal(await inspect(page, id).getAttribute("aria-pressed"), "true");
        return panel;
      };
      const panel = await inspected("gemini");
      await panel.getByText("Chart the sky").waitFor();
      await shot(page, `inspect-${viewport.width}`);
      if (viewport === PHONE) {
        await page.keyboard.press("Escape");
        await drawer(page).waitFor({ state: "detached" });
        assert.equal(await inspect(page, "gemini").getAttribute("aria-pressed"), "false");
      } else {
        await page.locator(".studio-drawer .studio-body").evaluate((el) => el.scrollTo(0, 500));
      }
      await inspected("cygnus");
      await page.getByRole("button", { name: "Stop inspecting Project cygnus" }).click();
      assert.equal(await page.locator(".project-inspector").count(), 0);
      assert.equal(await first(), "atlas");
    });
  });
}

test("clicking a building on the Factory opens its details", { skip }, async () => {
  await withStudio({ path: "/?view=factory", viewport: DESKTOP, layout: { dockOpen: false }, snapshot }, async (page) => {
    await count(page, "7/7");
    await page.getByRole("button", { name: "Fit scene" }).click();
    const box = (await page.locator(".iso-canvas").boundingBox())!;
    // Hovering an inspectable building shows its tooltip, so sweep until one answers.
    let hit = false;
    for (let y = 100; y < box.height - 250 && !hit; y += 30) {
      for (let x = 60; x < box.width - 60 && !hit; x += 40) {
        await page.mouse.move(box.x + x, box.y + y);
        hit = (await page.locator(".iso-tooltip:not(.interactive)").count()) > 0;
        if (hit) await page.mouse.click(box.x + x, box.y + y);
      }
    }
    assert.ok(hit, "found a building");
    await page.locator(".pinned-inspector").waitFor();
    await page.locator(".studio-tabs .active", { hasText: "Debug" }).waitFor();
    await shot(page, "canvas-inspect");
  });
});

// ---- Mat filter

test("hiding every mat offers a way back, and a reload shows them all again", { skip }, async () => {
  await withStudio({ path: "/?view=factory", viewport: PHONE, snapshot }, async (page) => {
    await count(page, "7/7");
    const hide = async (ids: string[]) => {
      await unfoldMats(page);
      for (const id of ids) await page.getByRole("button", { name: `Show Project ${id} mat on Factory` }).click();
    };
    const callout = page.locator(".empty-floor-callout");
    await hide(IDS.slice(0, 4));
    await count(page, "3/7");
    assert.equal(await callout.count(), 0);
    await page.reload();
    await count(page, "3/7");
    await page.locator(".project-mats-bar.filtered").waitFor();

    await hide(IDS.slice(4));
    await count(page, "0/7");
    await callout.waitFor();
    await shot(page, "mats-empty-phone");
    assert.ok(await reachable(page, ".empty-floor-callout button"));
    await page.reload();
    await count(page, "7/7");
    assert.equal(await callout.count(), 0);
    await page.waitForFunction(
      () => JSON.parse(localStorage.getItem("anvil_studio_layout_v2:default")!).hiddenProjects.length === 0
    );

    await hide(IDS);
    await count(page, "0/7");
    await callout.getByRole("button", { name: "Show all mats" }).click();
    await count(page, "7/7");
    assert.equal(await callout.count(), 0);
  });
});
