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
      if (!filePath.startsWith(DIST_DIR) || !fs.existsSync(filePath) || fs.statSync(filePath).isDirectory()) {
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

function buildMockSnapshot(eventCount: number) {
  const events = Array.from({ length: eventCount }, (_, idx) => ({
    type: "message_stored",
    seq: idx + 1,
    id: `ev-${idx + 1}`,
    sender: idx % 2 === 0 ? "user" : "assistant",
    content: `Mock timeline event #${idx + 1}`,
  }));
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
    global_context: { projects: [] },
    llm_status: { configured: false, provider: "offline", model: "mock" },
    runtime_mode: { kind: "live" },
    workspace_sync_conflicts: [],
    chat_processing_failures: [],
    baseline_event_count: 0,
    archive_state: null,
    ops_runs: [],
    browser_handoffs: [],
  };
}

function rectsOverlap(
  a: { left: number; top: number; right: number; bottom: number },
  b: { left: number; top: number; right: number; bottom: number }
): boolean {
  return a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
}

async function setupIsolatedPage(
  browser: import("playwright").Browser,
  baseUrl: string,
  viewport: { width: number; height: number },
  eventCount = 160
) {
  const context = await browser.newContext({ viewport });
  const page = await context.newPage();

  // Keep layout deterministic with dock initially closed on fresh storage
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

  // Intercept any API calls cleanly so we never touch local prod
  await page.route("**/api/**", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({}),
    });
  });

  // Mock WebSocket snapshot with 160 timeline events so 140 sampled ticks render
  await page.routeWebSocket("**/ws", (ws) => {
    ws.send(JSON.stringify(buildMockSnapshot(eventCount)));
  });

  await page.goto(baseUrl, { waitUntil: "domcontentloaded" });
  await page.waitForSelector(".studio-nav-bar");
  await page.waitForSelector(".iso-canvas");
  await page.waitForSelector(".timeline-slider");
  return { context, page };
}

test(
  "Studio desktop (1280x800): palette focus trap, Admin disclosure, 1 timeline tab stop, named canvas focus",
  { skip: !playwright || !CHROMIUM_EXECUTABLE_PATH || !fs.existsSync(DIST_DIR) },
  async () => {
    const { server, baseUrl } = await startStaticDistServer();
    let browser: import("playwright").Browser | null = null;
    try {
      browser = await playwright!.chromium.launch({
        headless: true,
        executablePath: CHROMIUM_EXECUTABLE_PATH,
      });
      const { context, page } = await setupIsolatedPage(browser, baseUrl, {
        width: 1280,
        height: 800,
      });

      // 1. Desktop header stays single-row and zoom/timeline do not overlap
      const desktopGeometry = await page.evaluate(() => {
        const navBar = document.querySelector(".studio-nav-bar")!.getBoundingClientRect();
        const zoomPill = document.querySelector(".zoom-pill")!.getBoundingClientRect();
        const timelineDock = document.querySelector(".timeline-dock")!.getBoundingClientRect();
        return {
          navHeight: navBar.height,
          zoom: {
            left: zoomPill.left,
            top: zoomPill.top,
            right: zoomPill.right,
            bottom: zoomPill.bottom,
          },
          timeline: {
            left: timelineDock.left,
            top: timelineDock.top,
            right: timelineDock.right,
            bottom: timelineDock.bottom,
          },
        };
      });
      assert.ok(desktopGeometry.navHeight <= 56, `expected single-row desktop header, got ${desktopGeometry.navHeight}px`);
      assert.equal(
        rectsOverlap(desktopGeometry.zoom, desktopGeometry.timeline),
        false,
        "zoom-pill and timeline-dock must not overlap at 1280x800"
      );

      // 2. Command Palette: initial search focus, arrows, typing isolation, Tab/Shift+Tab trap (populated + empty), Escape restore
      const cmdBtn = page.locator(".studio-nav-bar .cmd-topbar-btn");
      await cmdBtn.click();
      await page.waitForSelector(".cmd-palette-card");

      const initialFocusedClass = await page.evaluate(
        () => (document.activeElement as HTMLElement | null)?.className ?? ""
      );
      assert.ok(initialFocusedClass.includes("cmd-palette-input"), "search input must receive initial focus");

      // ArrowDown advances active option while keeping search input focused
      await page.keyboard.press("ArrowDown");
      const afterArrowClass = await page.evaluate(
        () => (document.activeElement as HTMLElement | null)?.className ?? ""
      );
      assert.ok(afterArrowClass.includes("cmd-palette-input"), "ArrowDown must preserve search focus");

      // Typing 'p' goes into input and does not leak to timeline shortcuts
      await page.keyboard.type("p");
      assert.equal(await page.locator(".cmd-palette-input").inputValue(), "p");

      // Empty/filtered results: Tab and Shift+Tab remain strictly trapped inside cmd-palette-card
      await page.locator(".cmd-palette-input").fill("zzzzzz-no-match");
      await page.waitForSelector(".cmd-palette-empty");
      for (const key of ["Tab", "Tab", "Shift+Tab", "Shift+Tab"]) {
        await page.keyboard.press(key);
        const trapped = await page.evaluate(() => {
          const card = document.querySelector(".cmd-palette-card");
          return Boolean(card && card.contains(document.activeElement));
        });
        assert.equal(trapped, true, `${key} escaped cmd-palette-card on empty results`);
      }

      // Populated results: Shift+Tab wraps from search input to last item, Tab wraps back to search input
      await page.locator(".cmd-palette-input").fill("");
      await page.keyboard.press("Shift+Tab");
      const wrappedToLast = await page.evaluate(() => {
        const card = document.querySelector(".cmd-palette-card")!;
        const items = Array.from(card.querySelectorAll<HTMLButtonElement>(".cmd-palette-item:not(:disabled)"));
        return items.length > 0 && document.activeElement === items[items.length - 1];
      });
      assert.equal(wrappedToLast, true, "Shift+Tab from input must wrap to last enabled palette item");

      await page.keyboard.press("Tab");
      const wrappedToInput = await page.evaluate(() =>
        Boolean((document.activeElement as HTMLElement | null)?.classList.contains("cmd-palette-input"))
      );
      assert.equal(wrappedToInput, true, "Tab from last item must wrap back to search input");

      // Escape closes palette and returns focus to opener button
      await page.keyboard.press("Escape");
      assert.equal(await page.locator(".cmd-palette-card").count(), 0);
      const restoredToOpener = await page.evaluate(() =>
        Boolean((document.activeElement as HTMLElement | null)?.classList.contains("cmd-topbar-btn"))
      );
      assert.equal(restoredToOpener, true, "Escape must restore focus to palette opener");

      // Ctrl+K from unfocused body falls back sensibly to cmd-topbar-btn on Escape
      await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
      await page.keyboard.press("Control+k");
      await page.waitForSelector(".cmd-palette-card");
      await page.keyboard.press("Escape");
      assert.equal(await page.locator(".cmd-palette-card").count(), 0);
      const fallbackToCmdBtn = await page.evaluate(() =>
        Boolean((document.activeElement as HTMLElement | null)?.classList.contains("cmd-topbar-btn"))
      );
      assert.equal(fallbackToCmdBtn, true, "Ctrl+K from body must fall back to cmd-topbar-btn on Escape");

      // Ctrl+K from a specific focused button returns to that button on Escape
      const workBtn = page.locator('.studio-view-nav button:has-text("Work")');
      await workBtn.focus();
      await page.keyboard.press("Control+k");
      await page.waitForSelector(".cmd-palette-card");
      await page.keyboard.press("Escape");
      const restoredToWork = await page.evaluate(() =>
        (document.activeElement as HTMLElement | null)?.textContent?.trim().startsWith("Work") ?? false
      );
      assert.equal(restoredToWork, true, "Ctrl+K from Work button must restore focus to Work on Escape");

      // 3. Admin accessible disclosure (not a second modal)
      const adminBtn = page.locator('.studio-nav-bar button[aria-controls="studio-admin-panel"]');
      assert.equal(await adminBtn.getAttribute("aria-expanded"), "false");
      await adminBtn.click();
      assert.equal(await adminBtn.getAttribute("aria-expanded"), "true");
      const adminPanel = page.locator("#studio-admin-panel");
      await adminPanel.waitFor({ state: "visible" });
      assert.notEqual(await adminPanel.getAttribute("role"), "dialog");
      assert.equal(await adminPanel.getAttribute("aria-modal"), null);

      // Focus an item inside Admin panel and press Escape -> restores focus to Admin button
      await adminPanel.locator("button:not(:disabled)").first().focus();
      await page.keyboard.press("Escape");
      assert.equal(await adminPanel.count(), 0);
      assert.equal(await adminBtn.getAttribute("aria-expanded"), "false");
      const restoredToAdmin = await page.evaluate(
        () => document.activeElement?.getAttribute("aria-controls") === "studio-admin-panel"
      );
      assert.equal(restoredToAdmin, true, "Escape from Admin disclosure must restore focus to Admin button");

      // 4. Timeline: 140 ticks replaced by 1 keyboard-operable slider retaining pointer clicks
      const timelineInfo = await page.evaluate(() => {
        const ticks = Array.from(document.querySelectorAll<HTMLButtonElement>(".timeline-tick"));
        const tabbableTicks = ticks.filter((t) => t.tabIndex >= 0);
        const slider = document.querySelector<HTMLInputElement>(".timeline-slider");
        return {
          tickCount: ticks.length,
          tabbableTickCount: tabbableTicks.length,
          sliderTabIndex: slider?.tabIndex ?? -1,
          sliderLabel: slider?.getAttribute("aria-label") ?? "",
          sliderValueText: slider?.getAttribute("aria-valuetext") ?? "",
          sliderValue: Number(slider?.value ?? -1),
        };
      });
      assert.equal(timelineInfo.tickCount, 140, "expected 140 sampled visual ticks");
      assert.equal(timelineInfo.tabbableTickCount, 0, "timeline ticks must not add 140 Tab stops");
      assert.ok(timelineInfo.sliderTabIndex >= 0, "timeline slider must be keyboard focusable");
      assert.equal(timelineInfo.sliderLabel, "Scrub event timeline");
      assert.ok(timelineInfo.sliderValueText.length > 0);

      // Keyboard scrub on slider works
      await page.locator(".timeline-slider").focus();
      await page.keyboard.press("ArrowLeft");
      const afterArrowVal = await page.evaluate(() =>
        Number(document.querySelector<HTMLInputElement>(".timeline-slider")?.value ?? -1)
      );
      assert.equal(afterArrowVal, timelineInfo.sliderValue - 1, "slider ArrowLeft must step cursor back");

      // Pointer click on a tick still scrubs the timeline
      await page.locator(".timeline-tick").nth(5).click();
      const afterTickClickVal = await page.evaluate(() =>
        Number(document.querySelector<HTMLInputElement>(".timeline-slider")?.value ?? -1)
      );
      assert.ok(
        afterTickClickVal > 0 && afterTickClickVal < timelineInfo.sliderValue - 10,
        `pointer click on tick must scrub timeline, got ${afterTickClickVal}`
      );

      // 5. Canvas predictable named focus with visible focus indicator
      const canvas = page.locator(".iso-canvas");
      assert.equal(await canvas.getAttribute("tabindex"), "0");
      assert.equal(await canvas.getAttribute("aria-label"), "Anvil 3D Factory Canvas");
      // Focus via Tab from last header button (Dock) so :focus-visible triggers reliably
      await page.locator('.studio-nav-bar button:has-text("Dock")').focus();
      await page.keyboard.press("Tab");
      const canvasFocus = await page.evaluate(() => {
        const el = document.activeElement as HTMLElement | null;
        if (!el) return null;
        const style = window.getComputedStyle(el);
        return {
          isCanvas: el.classList.contains("iso-canvas"),
          outlineStyle: style.outlineStyle,
          outlineWidth: style.outlineWidth,
        };
      });
      assert.equal(canvasFocus?.isCanvas, true, "Tab from end of header must land predictably on canvas");
      assert.notEqual(canvasFocus?.outlineStyle, "none", "canvas must show visible focus outline");
      assert.notEqual(canvasFocus?.outlineWidth, "0px", "canvas focus outline must have non-zero width");

      await context.close();
    } finally {
      await browser?.close();
      server.close();
    }
  }
);

test(
  "Studio narrow (390x844): wrapped header with zero offscreen tab stops, overlays clear of zoom/Fit",
  { skip: !playwright || !CHROMIUM_EXECUTABLE_PATH || !fs.existsSync(DIST_DIR) },
  async () => {
    const { server, baseUrl } = await startStaticDistServer();
    let browser: import("playwright").Browser | null = null;
    try {
      browser = await playwright!.chromium.launch({
        headless: true,
        executablePath: CHROMIUM_EXECUTABLE_PATH,
      });
      const { context, page } = await setupIsolatedPage(browser, baseUrl, {
        width: 390,
        height: 844,
      });

      // 1. All header tabbable controls (Workspace views, Ctrl+K, Admin, Dock) are within [0, 390]
      const headerAudit = await page.evaluate(() => {
        const vw = window.innerWidth;
        const header = document.querySelector(".studio-nav-bar")!;
        const controls = Array.from(
          header.querySelectorAll<HTMLElement>("button:not(:disabled), a[href], [tabindex]:not([tabindex='-1'])")
        );
        const offscreen = controls
          .map((el) => {
            const r = el.getBoundingClientRect();
            return {
              text: el.textContent?.trim() || el.getAttribute("aria-label") || el.className,
              left: r.left,
              right: r.right,
              width: r.width,
              height: r.height,
            };
          })
          .filter((r) => r.width > 0 && (r.left < -1 || r.right > vw + 1));

        const navLabels = Array.from(header.querySelectorAll(".studio-view-nav button")).map((b) =>
          b.textContent?.trim()
        );
        return {
          vw,
          controlCount: controls.length,
          offscreen,
          navLabels,
          hasCmdK: Boolean(header.querySelector(".cmd-topbar-btn")),
          hasAdmin: Boolean(header.querySelector('button[aria-controls="studio-admin-panel"]')),
          hasDock: Array.from(header.querySelectorAll("button")).some((b) =>
            /Dock/i.test(b.textContent ?? "")
          ),
        };
      });

      assert.equal(headerAudit.vw, 390);
      assert.deepEqual(headerAudit.offscreen, [], `offscreen header tab stops at 390px: ${JSON.stringify(headerAudit.offscreen)}`);
      assert.equal(headerAudit.navLabels.length, 7, "all 7 Workspace views must be present");
      assert.equal(headerAudit.hasCmdK, true);
      assert.equal(headerAudit.hasAdmin, true);
      assert.equal(headerAudit.hasDock, true);

      // 2. Zoom/Fit controls are inside viewport and completely clear of timeline-dock
      const narrowGeometry = await page.evaluate(() => {
        const vw = window.innerWidth;
        const vh = window.innerHeight;
        const zoom = document.querySelector(".zoom-pill")!.getBoundingClientRect();
        const timeline = document.querySelector(".timeline-dock")!.getBoundingClientRect();
        return {
          vw,
          vh,
          zoom: { left: zoom.left, top: zoom.top, right: zoom.right, bottom: zoom.bottom },
          timeline: { left: timeline.left, top: timeline.top, right: timeline.right, bottom: timeline.bottom },
        };
      });
      assert.ok(narrowGeometry.zoom.left >= 0 && narrowGeometry.zoom.right <= 390);
      assert.ok(narrowGeometry.zoom.top >= 0 && narrowGeometry.zoom.bottom <= 844);
      assert.ok(narrowGeometry.timeline.right <= 391, `timeline-dock overflows 390px: ${narrowGeometry.timeline.right}`);
      assert.equal(
        rectsOverlap(narrowGeometry.zoom, narrowGeometry.timeline),
        false,
        `timeline-dock overlaps zoom-pill at 390x844: zoom=${JSON.stringify(narrowGeometry.zoom)} timeline=${JSON.stringify(narrowGeometry.timeline)}`
      );

      // Fit button is actually clickable without obstruction
      await page.locator('.zoom-pill button[aria-label="Fit scene"]').click();

      // 3. Admin disclosure fits cleanly inside 390px and Escape restores focus
      const adminBtn = page.locator('button[aria-controls="studio-admin-panel"]');
      await adminBtn.click();
      const adminBox = await page.locator("#studio-admin-panel").boundingBox();
      assert.ok(adminBox && adminBox.x >= 0 && adminBox.x + adminBox.width <= 391, `Admin panel overflows 390px: ${JSON.stringify(adminBox)}`);
      await page.keyboard.press("Escape");
      assert.equal(await page.locator("#studio-admin-panel").count(), 0);
      const restoredToAdmin = await page.evaluate(
        () => document.activeElement?.getAttribute("aria-controls") === "studio-admin-panel"
      );
      assert.equal(restoredToAdmin, true);

      // 4. Command Palette works & traps focus at 390x844
      await page.locator(".studio-nav-bar .cmd-topbar-btn").click();
      await page.waitForSelector(".cmd-palette-card");
      await page.locator(".cmd-palette-input").fill("no-match-narrow");
      await page.keyboard.press("Tab");
      const trappedNarrow = await page.evaluate(() =>
        Boolean(document.querySelector(".cmd-palette-card")?.contains(document.activeElement))
      );
      assert.equal(trappedNarrow, true);
      await page.keyboard.press("Escape");
      assert.equal(await page.locator(".cmd-palette-card").count(), 0);

      // 5. Dock opens cleanly within 390px and Hide Dock stays reachable
      const dockBtn = page.locator('.studio-nav-bar button:has-text("Dock")');
      await dockBtn.click();
      const drawerBox = await page.locator(".studio-drawer").boundingBox();
      assert.ok(drawerBox && drawerBox.x >= 0 && drawerBox.x + drawerBox.width <= 391, `Dock overflows 390px: ${JSON.stringify(drawerBox)}`);
      await page.locator('.studio-nav-bar button:has-text("Hide Dock")').click();
      assert.equal(await page.locator(".studio-drawer").count(), 0);

      await context.close();
    } finally {
      await browser?.close();
      server.close();
    }
  }
);
