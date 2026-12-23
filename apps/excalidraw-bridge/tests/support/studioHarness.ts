/** Serves the built Studio with mocked `/api` and `/ws`, so browser tests never reach a daemon. */
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DIST_DIR = path.resolve(__dirname, "..", "..", "dist");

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

export function baseSnapshot(events: Record<string, unknown>[], projects: unknown[]) {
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

export const skipBrowser =
  !playwright || !CHROMIUM_EXECUTABLE_PATH || !fs.existsSync(DIST_DIR);

export type ApiHandler = (
  method: string,
  pathname: string,
  body: Record<string, unknown>
) => [number, unknown];

export async function withStudio(
  options: {
    path: string;
    viewport?: { width: number; height: number };
    snapshot?: Record<string, unknown>;
    api?: ApiHandler;
    layout?: Record<string, unknown>;
    /** Receives the live socket after the snapshot, to stream further events. */
    onSocket?: (ws: import("playwright").WebSocketRoute) => void;
  },
  run: (page: import("playwright").Page) => Promise<void>
): Promise<void> {
  const { server, baseUrl } = await startStaticDistServer();
  let browser: import("playwright").Browser | null = null;
  try {
    browser = await playwright!.chromium.launch({
      headless: true,
      executablePath: CHROMIUM_EXECUTABLE_PATH,
    });
    const context = await browser.newContext({
      viewport: options.viewport ?? { width: 1440, height: 900 },
    });
    const page = await context.newPage();
    if (options.layout) {
      await page.addInitScript((layout) => {
        const key = "anvil_studio_layout_v2:default";
        if (!window.localStorage.getItem(key)) window.localStorage.setItem(key, layout);
      }, JSON.stringify(options.layout));
    }
    await page.route("**/api/**", async (route) => {
      const req = route.request();
      const [status, body] = options.api?.(
        req.method(),
        new URL(req.url()).pathname,
        (req.postDataJSON() ?? {}) as Record<string, unknown>
      ) ?? [200, {}];
      await route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });
    });
    await page.routeWebSocket("**/ws", (ws) => {
      ws.send(JSON.stringify(options.snapshot ?? baseSnapshot([], [])));
      options.onSocket?.(ws);
    });
    await page.goto(`${baseUrl}${options.path}`, { waitUntil: "domcontentloaded" });
    await page.waitForSelector(".studio-nav-bar");
    await run(page);
  } finally {
    await browser?.close();
    server.close();
  }
}
