/** Narrow layouts: canvas status chips in a 459px Split Factory pane, and the 1024px top bar. */
import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";

import { baseSnapshot, skipBrowser as skip, withStudio, type ApiHandler } from "./support/studioHarness.ts";
import { placeCanvasBadge } from "../src/studioPolish.ts";

type Page = import("playwright").Page;

const shot = async (page: Page, name: string) => {
  const dir = process.env.STUDIO_SHOTS;
  if (dir) await page.screenshot({ path: path.join(dir, `${name}.png`) });
};

const NODE = { node_id: "node-a", label: "ubuntu-wsl", created_at: "2026-12-01T00:00:00Z" };
const ROLE = { role: "leader", term: 4 };
const peer = (id: string) => ({
  node_id: id,
  label: id,
  role: "follower",
  online: true,
  advertise_addr: "",
  last_applied_seq: 1,
});
const MACHINE = {
  node_id: NODE.node_id,
  node_label: NODE.label,
  role: "leader",
  os: "linux",
  arch: "x86_64",
  environment: "wsl",
  online: true,
  capabilities: [],
  available_harnesses: ["codex"],
  logical_cpus: 24,
  cpu_usage_percent: 82,
  mem_total_mib: 16384,
  mem_used_mib: 12000,
  mem_used_percent: 73,
  disk_total_gib: 500,
  disk_used_gib: 380,
  disk_available_gib: 120,
  disk_used_percent: 76,
  active_builders: 2,
  active_agents: [],
  waiting_agents_count: 6,
  pressure_level: "high",
  provider_quotas: [],
  estimated_availability: "Busy",
  availability_score: 5,
};
const api: ApiHandler = (_method, pathname) => {
  if (pathname.startsWith("/api/inbox")) {
    return [
      200,
      {
        ok: true,
        inbox: {
          generated_at: "2026-12-22T10:00:00Z",
          total_count: 188,
          critical_count: 3,
          counts_by_category: {},
          curated_entries: [],
          entries: [],
        },
      },
    ];
  }
  if (pathname === "/api/capacity") {
    const report = { sampled_at: "2026-12-22T10:00:00Z", machines: [MACHINE], provider_quotas: [], recent_placements: [] };
    return [200, { ok: true, report }];
  }
  if (pathname === "/api/daemon/status") {
    return [200, { attached: true, daemon: { ok: true, node: NODE, role: ROLE, head_cursor: { term: 4, seq: 1 } } }];
  }
  if (pathname === "/api/daemon/cluster") {
    const cluster = {
      self_node: NODE,
      role: ROLE,
      term: 4,
      health_state: "healthy",
      writable: true,
      head_cursor: { term: 4, seq: 1 },
      mesh: { provider: "none", online: true },
      peers: [peer("node-b"), peer("node-c")],
    };
    return [200, { attached: true, cluster }];
  }
  return [200, {}];
};

const PROJECTS = [
  {
    project: { id: "atlas", name: "Atlas", summary: "", default_agent: "codex", stack_revision: 1, properties: {} },
    stack: {
      active: null,
      queued: Array.from({ length: 8 }, (_, i) => ({
        id: `wi-${i}`,
        title: `Queued ${i}`,
        status: "queued",
        agent_name: "codex",
        prompt: "",
        priority: 1,
        steering_notes: [],
      })),
      recent_terminal: [],
    },
    kb_files: [],
  },
];
const snapshot = baseSnapshot(
  [{ type: "project_upserted", project_id: "atlas", name: "Atlas", summary: "", default_agent: "codex" }],
  PROJECTS
);

// ---- Canvas status chips

test("status badges are placed inside a 459px pane and clear of each other", () => {
  const size = { width: 102, height: 12 };
  // The reported case: centre at 417, so the right border fell at 468 in a 459px pane.
  const edge = placeCanvasBadge({ x: 417, y: 84 }, size, [], 459)!;
  assert.deepEqual([edge.left, edge.right], [351, 453]);
  assert.equal(placeCanvasBadge({ x: 417, y: 84 }, size, [], 459, "down", 10)!.right, 449);
  assert.equal(placeCanvasBadge({ x: 20, y: 84 }, size, [], 459)!.left, 6);
  assert.equal(placeCanvasBadge({ x: 480, y: 84 }, size, [], 459), null, "no sliver");
  assert.equal(placeCanvasBadge({ x: 200, y: 84 }, size, [], 459)!.left, 149, "untouched with room");

  // A neighbour at the edge: sideways only where there is room, otherwise below.
  const right = placeCanvasBadge({ x: 417, y: 84 }, size, [edge], 459, "right")!;
  assert.deepEqual([right.left, right.top], [351, edge.bottom + 3]);
  const left = placeCanvasBadge({ x: 417, y: 84 }, size, [edge], 459, "left")!;
  assert.deepEqual([left.right, left.top], [edge.left - 5, edge.top]);
});

test("the machine status chip keeps its right border as it crosses the 459px pane edge", { skip }, async () => {
  type Chip = { left: number; right: number; pane: number };
  // Split comes from the saved layout: a click before that layout loads would be overwritten.
  const layout = { factorySplitMode: true, splitFactoryWidth: 460 };
  await withStudio({ path: "/?view=resources", viewport: { width: 1440, height: 900 }, layout, snapshot, api }, async (page) => {
    await page.addInitScript(() => {
      const log: Chip[] = [];
      (window as unknown as { chips: Chip[] }).chips = log;
      const original = CanvasRenderingContext2D.prototype.fillText;
      CanvasRenderingContext2D.prototype.fillText = function (text: string, x: number, y: number, max?: number) {
        if (/\d act · \d wait/.test(text)) {
          const pane = document.querySelector(".split-factory-pane .iso-canvas")?.clientWidth ?? 0;
          // The pill's border is at least 4.5px outside its text.
          log.push({ left: x - 4.5, right: x + this.measureText(text).width + 4.5, pane });
        }
        return max === undefined ? original.call(this, text, x, y) : original.call(this, text, x, y, max);
      };
    });
    await page.reload();
    const pane = page.locator(".split-factory-pane .iso-viewport");
    await pane.waitFor();
    const box = (await pane.boundingBox())!;
    assert.ok(Math.abs(box.width - 459) <= 1, `pane is ${box.width}px wide`);

    const latest = async () => {
      await page.evaluate(() => void ((window as unknown as { chips: Chip[] }).chips.length = 0));
      await page.mouse.wheel(1, 0); // forces a redraw
      await page.waitForTimeout(120);
      return page.evaluate(() => (window as unknown as { chips: Chip[] }).chips.at(-1) ?? null);
    };
    await page.mouse.move(box.x + 200, box.y + 200);
    await page.keyboard.down("Shift");
    await page.waitForFunction(() => (window as unknown as { chips: Chip[] }).chips.length > 0);

    // Bring the chip to the middle, then walk it out over the right edge.
    let chip = (await latest())!;
    await page.mouse.wheel((chip.left + chip.right) / 2 - 330, 0);
    let held = 0;
    let gone = false;
    for (let step = 0; step < 16; step++) {
      const next = await latest();
      if (!next) {
        gone = true;
        break;
      }
      chip = next;
      assert.ok(chip.left >= 5 && chip.right <= chip.pane - 5, `step ${step}: ${JSON.stringify(chip)}`);
      if (chip.right > chip.pane - 13) {
        if (held++ === 1) await shot(page, "split-chip-459");
      }
      await page.mouse.wheel(-12, 0);
    }
    assert.ok(held >= 3, `the chip was held at the edge for ${held} steps`);
    assert.ok(gone, "the chip leaves with its machine");
  });
});

// ---- Top bar

for (const [width, height, rows] of [
  [721, 768, 2],
  [1024, 768, 2],
  [1240, 800, 2],
  [1241, 800, 1],
  [1280, 800, 1],
  [1440, 900, 1],
  [1680, 983, 1],
  [390, 844, 0],
] as const) {
  test(`top bar shows the node, profile, and every tab whole at ${width}x${height}`, { skip }, async () => {
    await withStudio({ path: "/?view=inbox", viewport: { width, height }, snapshot, api }, async (page) => {
      await page.locator(".node-pill").waitFor();
      await page.locator(".studio-view-nav .nav-badge").nth(1).waitFor();
      for (const split of [false, true]) {
        if (split) await page.locator(".studio-nav-bar").getByRole("button", { name: "Split Factory" }).click();
        await shot(page, `top-bar-${width}${split ? "-split" : ""}`);
        const bar = await page.locator(".studio-nav-bar").evaluate((header) => {
          const cut: string[] = [];
          const items = header.querySelectorAll<HTMLElement>(
            ".brand-title, .node-pill, .profile-switcher-pill, .studio-view-nav button, .top-bar-group:last-child button"
          );
          for (const el of items) {
            const r = el.getBoundingClientRect();
            const name = el.textContent!.trim();
            if (el.scrollWidth > el.clientWidth + 1) cut.push(`${name}: text`);
            for (let p = el.parentElement; p; p = p === header ? null : p.parentElement) {
              if (getComputedStyle(p).display === "contents") continue; // draws no box of its own
              const b = p.getBoundingClientRect();
              if (r.left < b.left - 0.5 || r.right > b.right + 0.5 || r.top < b.top - 0.5 || r.bottom > b.bottom + 0.5) {
                cut.push(`${name}: outside ${p.className}`);
              }
            }
          }
          const nav = header.querySelector(".studio-view-nav")!.getBoundingClientRect();
          const status = header.querySelector(".top-bar-group")!.getBoundingClientRect();
          return {
            cut,
            tabs: [...header.querySelectorAll(".studio-view-nav button")].map((b) => (b as HTMLElement).innerText.split("\n")[0]),
            node: (header.querySelector(".node-pill") as HTMLElement).innerText,
            profile: (header.querySelector(".profile-switcher-pill") as HTMLElement).innerText,
            navBelow: nav.top >= status.bottom - 1,
            overflow: header.scrollWidth - header.clientWidth,
          };
        });
        assert.deepEqual(bar.cut, []);
        assert.equal(bar.tabs.at(-1), "Time Travel");
        assert.equal(bar.tabs.length, 7);
        assert.equal(bar.profile.trim(), "Main");
        if (rows === 2 && width >= 1024) assert.match(bar.node, /ubuntu-wsl/);
        if (rows) assert.equal(bar.navBelow, rows === 2);
        assert.ok(bar.overflow <= 0, `header overflows by ${bar.overflow}px`);
      }
    });
  });
}
