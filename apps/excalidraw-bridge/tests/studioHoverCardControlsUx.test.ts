/** Building hover cards stay off the zoom and Mats controls laid over the canvas. */
import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";

import { baseSnapshot, skipBrowser as skip, withStudio } from "./support/studioHarness.ts";

type Page = import("playwright").Page;
type Point = { x: number; y: number };

const IDS = ["atlas", "borealis", "cygnus", "draco", "eridanus", "fornax", "gemini"];
const snapshot = baseSnapshot(
  IDS.map((id) => ({ type: "project_upserted", project_id: id, name: `Project ${id}`, summary: "", default_agent: "codex" })),
  IDS.map((id) => ({
    project: { id, name: `Project ${id}`, summary: "", default_agent: "codex", stack_revision: 1, properties: {} },
    stack: { active: null, queued: [], recent_terminal: [] },
    kb_files: [],
  }))
);

const card = (page: Page) => page.locator(".iso-tooltip");
const box = async (page: Page, sel: string) => (await page.locator(sel).first().boundingBox())!;
const frame = (page: Page) => page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r()))));
const shot = async (page: Page, name: string) => {
  const dir = process.env.STUDIO_SHOTS;
  if (dir) await page.screenshot({ path: path.join(dir, `${name}.png`) });
};

/** Canvas points, not under any control, where a building shows its (non-interactive) card. */
async function buildings(page: Page): Promise<Point[]> {
  const c = await box(page, ".iso-canvas");
  const found: Point[] = [];
  const step = c.width > 900 ? 2 : 1; // a wide canvas has plenty to find
  for (let y = c.y + 15; y < c.y + c.height - 4; y += 24 * step) {
    for (let x = c.x + 15; x < c.x + c.width - 10; x += 32 * step) {
      const open = await page.evaluate(([px, py]) => document.elementFromPoint(px, py)?.className === "iso-canvas", [x, y]);
      if (!open) continue;
      await page.mouse.move(x, y);
      if (await page.locator(".iso-tooltip:not(.interactive)").count()) found.push({ x, y });
    }
  }
  return found;
}

/** Moves the canvas under a still pointer; the pointer must be over the canvas. Shift+wheel pans. */
async function panBy(page: Page, dx: number, dy: number) {
  await page.keyboard.down("Shift");
  await page.mouse.wheel(-dx, -dy);
  await page.keyboard.up("Shift");
  await frame(page);
}

for (const [name, viewport, view] of [
  ["desktop Factory", { width: 1440, height: 900 }, "factory"],
  ["desktop Split", { width: 1440, height: 900 }, "work"],
  ["tablet Split", { width: 768, height: 1024 }, "work"],
  ["phone Split", { width: 390, height: 844 }, "work"],
] as const) {
  test(`hover cards stay clear of the canvas controls (${name})`, { skip }, async () => {
    const layout = { factorySplitMode: true, dockOpen: false };
    await withStudio({ path: `/?view=${view}`, viewport, layout, snapshot }, async (page) => {
      await page.locator(".project-mats-count").getByText("7/7", { exact: true }).waitFor();
      const found = await buildings(page);
      assert.ok(found.length > 0, "buildings away from the controls show a card");
      const controls = async () => {
        const list = [".zoom-pill button:last-child", ".zoom-pill span", ".project-mats-toggle"];
        if (await page.locator(".project-mat-chip-main").count()) list.push(".project-mat-chip-main", ".project-mat-eye-btn");
        return list;
      };

      const checkControls = async (state: string) => {
        for (const sel of await controls()) {
          // Put a building right under the control, so only the control can be stopping the card.
          const b = found[0];
          const r = await box(page, sel);
          const at = { x: r.x + r.width / 2, y: r.y + r.height / 2 };
          await page.mouse.move(b.x, b.y);
          await card(page).waitFor();
          await panBy(page, at.x - b.x, at.y - b.y);
          await page.mouse.move(at.x, at.y);
          await page.mouse.move(at.x + 1, at.y);
          await frame(page);
          if (sel.includes("last-child")) await shot(page, `hover-${name}-${state}`);
          assert.equal(await card(page).count(), 0, `${sel} (${state})`);
          // The building really is there: with the controls out of the way the same spot shows its card.
          const footer = page.locator(".viewport-footer-controls");
          await footer.evaluate((el) => (el.style.display = "none"));
          await page.mouse.move(at.x, at.y);
          await card(page).waitFor();
          await footer.evaluate((el) => (el.style.display = ""));
          await page.mouse.move(at.x + 1, at.y);
          await card(page).waitFor({ state: "detached" });
          await page.mouse.move(b.x, b.y);
          await panBy(page, b.x - at.x, b.y - at.y);
        }
      };
      const floating = (await page.locator(".project-mats-chips").count()) === 0;
      await checkControls(floating ? "folded" : "open");
      if (floating) {
        await page.locator(".project-mats-toggle").click();
        await checkControls("open");
        await page.locator(".project-mats-toggle").click();
      }

      // Cards for buildings beside the controls do not reach over them either.
      for (const b of await buildings(page)) {
        await page.mouse.move(b.x, b.y);
        await card(page).waitFor();
        const hit = await page.evaluate(() => {
          const c = document.querySelector(".iso-tooltip")!.getBoundingClientRect();
          const over = [...document.querySelectorAll(".zoom-pill, .project-mats-bar")].filter((el) => {
            const r = el.getBoundingClientRect();
            return r.left < c.right && r.right > c.left && r.top < c.bottom && r.bottom > c.top;
          });
          const pane = document.querySelector(".iso-viewport")!.getBoundingClientRect();
          return { over: over.map((el) => el.className), top: c.top - pane.top, height: c.height, room: over.length ? Math.min(...over.map((e) => e.getBoundingClientRect().top)) - pane.top : 0 };
        });
        // Only a card too tall for the space above the controls may touch them, and then it goes underneath.
        assert.ok(hit.over.length === 0 || hit.height + 20 > hit.room, JSON.stringify({ b, hit }));
      }
      const layers = await page.evaluate(() => {
        const z = (sel: string) => Number(getComputedStyle(document.querySelector(sel)!).zIndex);
        return { card: z(".iso-tooltip"), controls: z(".viewport-footer-controls") };
      });
      assert.ok(layers.card < layers.controls, JSON.stringify(layers));
      await shot(page, `hover-${name}-beside`);
    });
  });
}
