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

const SHOTS = process.env.GLOBAL_PAUSE_SHOTS;
const RUNNING = { global_paused: false };
const PAUSED = {
  global_paused: true,
  paused_at: new Date().toISOString(),
  paused_by: "local",
  prior_project_paused: { atlas: false, borealis: true },
};

const actionResult = (state: unknown, patch: Record<string, unknown> = {}) => ({
  state,
  changed: true,
  projects_affected: 1,
  active_builders_aborted: 0,
  agent_hall_tasks_aborted: 0,
  leases_released: 0,
  work_items_requeued: 0,
  projects_resumed: 0,
  projects_kept_paused: 0,
  projects_woken: 0,
  ...patch,
});

for (const viewport of [
  { width: 1440, height: 900 },
  { width: 390, height: 844 },
]) {
  test(
    `Pause All: one click, live sync, reason, errors, and Resume All (${viewport.width}px)`,
    { skip: !playwright || !CHROMIUM_EXECUTABLE_PATH || !fs.existsSync(DIST_DIR) },
    async () => {
      const { server, baseUrl } = await startStaticDistServer();
      let browser: import("playwright").Browser | null = null;
      try {
        browser = await playwright!.chromium.launch({
          headless: true,
          executablePath: CHROMIUM_EXECUTABLE_PATH,
        });
        const page = await (await browser.newContext({ viewport })).newPage();
        let state: Record<string, unknown> = RUNNING;
        let failNext: string | null = null;
        let releasePause = () => {};
        const posts: { path: string; body: unknown }[] = [];
        let push: (msg: unknown) => void = () => {};
        const setState = (next: Record<string, unknown>) => {
          state = next;
          push({ kind: "global_pause_updated", state });
        };

        await page.route("**/api/**", async (route) => {
          const req = route.request();
          const { pathname } = new URL(req.url());
          const json = (status: number, body: unknown) =>
            route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });
          if (!pathname.startsWith("/api/runtime/")) return json(200, {});
          if (req.method() === "GET") return json(200, state);
          const body = req.postDataJSON();
          posts.push({ path: pathname, body });
          if (failNext) {
            const error = failNext;
            failNext = null;
            return json(409, { ok: false, error });
          }
          if (pathname.endsWith("/resume")) {
            setState(RUNNING);
            return json(200, actionResult(state, { projects_resumed: 1, projects_kept_paused: 1 }));
          }
          if (body.abort_active === false) {
            setState({ ...state, reason: body.reason });
            return json(200, actionResult(state, { changed: false }));
          }
          // The daemon announces the pause first, then finishes stopping builders.
          setState(PAUSED);
          await new Promise<void>((resolve) => {
            releasePause = resolve;
          });
          return json(200, actionResult(state, { active_builders_aborted: 2, work_items_requeued: 2 }));
        });
        await page.routeWebSocket("**/ws", (ws) => {
          push = (msg) => ws.send(JSON.stringify(msg));
          push({ ...baseSnapshot([], []), global_pause: state });
        });

        await page.goto(`${baseUrl}/?view=inbox`, { waitUntil: "domcontentloaded" });
        const button = page.locator(".global-pause-btn");
        const banner = page.locator(".global-pause-banner");
        await page.getByRole("button", { name: "Pause All" }).waitFor();
        assert.equal(await banner.count(), 0);
        if (SHOTS) await page.screenshot({ path: path.join(SHOTS, `running-${viewport.width}.png`) });

        // Double-click sends one request, and the control stays locked until builders stop.
        await button.dblclick();
        await banner.getByText("Stopping active builders…").waitFor();
        assert.equal(await button.textContent(), "Pausing…");
        assert.ok(await button.isDisabled());
        releasePause();
        await page.getByText("All work paused: stopped 2 builders").waitFor();
        await page.getByRole("button", { name: "Resume All" }).waitFor();
        assert.equal(posts.length, 1);
        await banner.getByText("Resume All leaves 1 project paused, as before.").waitFor();

        await banner.getByRole("button", { name: "Add reason" }).click();
        await banner.getByLabel("Reason for pausing").fill("Recording a demo");
        await banner.getByRole("button", { name: "Save" }).click();
        await banner.getByText(": Recording a demo").waitFor();
        assert.deepEqual(posts[1].body, { reason: "Recording a demo", abort_active: false });
        if (SHOTS) await page.screenshot({ path: path.join(SHOTS, `paused-${viewport.width}.png`) });
        const overflow = await page.evaluate(
          () => document.documentElement.scrollWidth - document.documentElement.clientWidth
        );
        assert.ok(overflow <= 0, `page overflows by ${overflow}px`);

        failNext = "only the writable cluster leader may lift Global Pause All";
        await button.click();
        await banner.getByText("Could not resume: only the writable cluster leader").waitFor();
        assert.equal((await button.textContent())?.trim(), "Resume All");

        await button.click();
        await banner.waitFor({ state: "detached" });
        await page.getByText("1 project stayed paused, as before.").waitFor();

        // Another client pausing and resuming shows up here without any local action.
        const sent = posts.length;
        setState({ ...PAUSED, reason: "From the CLI" });
        await banner.getByText(": From the CLI").waitFor();
        setState(RUNNING);
        await banner.waitFor({ state: "detached" });
        assert.equal(posts.length, sent);
      } finally {
        await browser?.close();
        server.close();
      }
    }
  );
}
