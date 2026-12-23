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

const PROJECT = {
  project: {
    id: "atlas",
    name: "Atlas",
    summary: "Spec demo",
    default_agent: "codex",
    stack_revision: 1,
    properties: {},
  },
  stack: { active: null, queued: [], recent_terminal: [] },
  kb_files: [],
};

const SPEC =
  "# Product Spec — Atlas\n\n## 1. Vision\nOne place to plan a trip.\n\n## 2. Sign-in\n- Sign-out clears the local session only.\n- Sessions last 30 days.\n\n## 3. Non-goals\n- No hosted accounts.\n";

/** Small stateful stand-in for the wi-54 bridge endpoints. */
class FakeBridge {
  content = SPEC;
  exists = true;
  pending: Record<string, unknown>[] = [];
  resolutions: { promptId: string; body: Record<string, unknown> }[] = [];
  saves: string[] = [];
  staged: Record<string, unknown>[] = [];
  resolveError: string | null = null;

  addCard(promptId: string, patch: Record<string, unknown>) {
    this.pending.push({
      prompt_id: promptId,
      project_id: "atlas",
      change_kind: "amendment",
      mode: "replace_section",
      title: "Change",
      proposed_markdown: "x",
      rationale: "",
      topic_key: promptId,
      target_path: "docs/PRODUCT_SPEC.md",
      created_at: "2026-12-22T10:00:00Z",
      ...patch,
    });
  }

  sections() {
    const lines = this.content.trimEnd().split("\n");
    const heads = lines
      .map((l, i) => ({ l, i, level: /^#+/.exec(l)?.[0].length ?? 0 }))
      .filter((h) => h.level > 0);
    return heads.map((h, pos) => {
      const end = heads.slice(pos + 1).find((n) => n.level <= h.level)?.i ?? lines.length;
      return {
        heading: h.l,
        title: h.l.replace(/^#+ /, ""),
        level: h.level,
        body: lines.slice(h.i + 1, end).join("\n").trim(),
        start_line: h.i + 1,
        end_line: end,
      };
    });
  }

  specResponse() {
    return {
      ok: true,
      canonical_rel_path: "docs/PRODUCT_SPEC.md",
      spec: {
        project_id: "atlas",
        exists: this.exists,
        source_kind: this.exists ? "repo_file" : "missing",
        relative_path: this.exists ? "docs/PRODUCT_SPEC.md" : null,
        content: this.exists ? this.content : "",
        total_chars: this.exists ? this.content.length : 0,
        truncated_for_prompt: false,
      },
      sections: this.exists ? this.sections() : [],
      pending_changes: this.pending,
      starter_template: "# Product Spec — Atlas\n\n## 1. Vision\n- Who it is for.\n",
    };
  }

  prompt(card: Record<string, unknown>, status = "pending") {
    return {
      prompt_id: card.prompt_id,
      source: "anvil_agent",
      title: `Product Spec Proposal (Atlas): ${card.title}`,
      project_id: "atlas",
      destination: "local_chat",
      questions: [
        { id: "spec", question: "GENERIC QUESTION TEXT", options: [{ label: "Approve & write" }] },
      ],
      status,
      answers: [],
      created_at: card.created_at,
      product_spec_change: card,
    };
  }

  inbox() {
    return {
      generated_at: "2026-12-22T10:00:00Z",
      total_count: this.pending.length,
      critical_count: this.pending.length,
      counts_by_category: { question_awaiting_answer: this.pending.length },
      curated_entries: [],
      entries: this.pending.map((card) => ({
        id: `question:${card.prompt_id}`,
        category: "question_awaiting_answer",
        severity: "critical",
        title: `Product Spec Proposal (Atlas): ${card.title}`,
        summary: "GENERIC QUESTION TEXT",
        detail: "1 question(s) awaiting your answer",
        project_id: "atlas",
        created_at: card.created_at,
        metadata: this.prompt(card),
        actions: [
          { kind: "answer_question", label: "Answer", style: "primary", payload: { prompt_id: card.prompt_id } },
          { kind: "dismiss_question", label: "Dismiss", style: "secondary", payload: { prompt_id: card.prompt_id } },
        ],
      })),
    };
  }

  handle(method: string, pathname: string, body: Record<string, unknown>): [number, unknown] {
    const base = "/api/projects/atlas/product-spec";
    if (pathname.startsWith("/api/inbox")) return [200, { ok: true, inbox: this.inbox() }];
    if (pathname === base && method === "GET") return [200, this.specResponse()];
    if (pathname === base) {
      this.content = String(body.content);
      this.exists = true;
      this.saves.push(this.content);
      const { starter_template: _omit, ...rest } = this.specResponse();
      return [200, rest];
    }
    if (pathname === `${base}/changes`) {
      const change = (body.changes as Record<string, unknown>[])[0];
      this.staged.push(change);
      this.addCard(`qp-staged-${this.staged.length}`, change);
      return [200, { ok: true, project_id: "atlas", staged_count: 1, cards: [this.pending.at(-1)], pending_changes: this.pending }];
    }
    const resolve = /changes\/([^/]+)\/resolve$/.exec(pathname);
    if (resolve) {
      if (this.resolveError) return [403, { ok: false, error: this.resolveError }];
      const card = this.pending.find((c) => c.prompt_id === resolve[1])!;
      this.pending = this.pending.filter((c) => c !== card);
      this.resolutions.push({ promptId: resolve[1], body });
      const { starter_template: _omit, ...rest } = this.specResponse();
      return [200, { ...rest, action: body.action, applied: body.action !== "reject", prompt: this.prompt(card, "answered") }];
    }
    return [200, {}];
  }
}

const SHOTS = process.env.PRODUCT_SPEC_SHOTS;

async function withStudio(
  bridge: FakeBridge,
  view: string,
  run: (page: import("playwright").Page) => Promise<void>,
  viewport = { width: 1440, height: 900 }
) {
  const { server, baseUrl } = await startStaticDistServer();
  let browser: import("playwright").Browser | null = null;
  try {
    browser = await playwright!.chromium.launch({
      headless: true,
      executablePath: CHROMIUM_EXECUTABLE_PATH,
    });
    const page = await (await browser.newContext({ viewport })).newPage();
    await page.route("**/api/**", async (route) => {
      const req = route.request();
      const [status, body] = bridge.handle(
        req.method(),
        new URL(req.url()).pathname,
        (req.postDataJSON() ?? {}) as Record<string, unknown>
      );
      await route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });
    });
    await page.routeWebSocket("**/ws", (ws) => {
      ws.send(JSON.stringify(baseSnapshot([], [PROJECT])));
    });
    await page.goto(`${baseUrl}/?view=${view}`, { waitUntil: "domcontentloaded" });
    await run(page);
  } finally {
    await browser?.close();
    server.close();
  }
}

const shot = async (page: import("playwright").Page, name: string) => {
  if (SHOTS) await page.screenshot({ path: path.join(SHOTS, `${name}.png`) });
};

const skip = !playwright || !CHROMIUM_EXECUTABLE_PATH || !fs.existsSync(DIST_DIR);

function seedCards(bridge: FakeBridge) {
  bridge.addCard("qp-conflict", {
    change_kind: "conflict",
    title: "Sign-out scope",
    section_heading: "## 2. Sign-in",
    baseline_excerpt:
      "## 2. Sign-in\n- Sign-out clears the local session only.\n- Sessions last 30 days.",
    conflicting_instruction: "Signing out should sign me out everywhere.",
    proposed_markdown: "- Sign-out revokes every session.\n- Sessions last 30 days.",
    rationale: "Your message on Tuesday contradicts the current sign-out rule.",
  });
  bridge.addCard("qp-amend", {
    title: "Offline trips",
    mode: "append_section",
    section_heading: "## 1. Vision",
    baseline_excerpt: "## 1. Vision\nOne place to plan a trip.",
    proposed_markdown: "- Saved trips open without a connection.",
    rationale: "Settles how the itinerary view behaves on a plane.",
  });
}

test("Inbox: spec cards resolve one at a time and keep sibling drafts", { skip }, async () => {
  const bridge = new FakeBridge();
  seedCards(bridge);
  await withStudio(bridge, "inbox", async (page) => {
    await page.locator('button[role="tab"]:has-text("All Cards")').click();
    const cards = page.locator(".wb-inbox-card");
    const conflict = cards.filter({ hasText: "Sign-out scope" });
    const amend = cards.filter({ hasText: "Offline trips" });
    await conflict.waitFor();
    assert.match(
      (await conflict.locator(".ps-conflict").textContent()) ?? "",
      /sign me out everywhere/
    );
    assert.equal(await page.getByText("GENERIC QUESTION TEXT").count(), 0);
    assert.equal(await conflict.locator(".ps-diff-line.is-add").count(), 1);
    await shot(page, "inbox-cards");

    await amend.getByRole("button", { name: "Edit & apply…" }).click();
    const draft = amend.locator("textarea");
    assert.equal(await draft.inputValue(), "- Saved trips open without a connection.");
    await draft.fill("- Saved trips open offline.");

    // A refused decision keeps the card and says how to fix it.
    bridge.resolveError = "insufficient permissions: operation requires 'admin' scope";
    await conflict.getByRole("button", { name: "Approve" }).click();
    await conflict.getByText("Devices & Sessions").waitFor();
    bridge.resolveError = null;

    await conflict.getByRole("button", { name: "Keep baseline…" }).click();
    await conflict.locator("textarea").fill("Local only is deliberate.");
    await conflict.getByRole("button", { name: "Keep baseline" }).click();
    await conflict.waitFor({ state: "detached" });
    assert.deepEqual(bridge.resolutions[0], {
      promptId: "qp-conflict",
      body: { action: "reject", note: "Local only is deliberate." },
    });

    assert.equal(await draft.inputValue(), "- Saved trips open offline.");
    await amend.getByRole("button", { name: "Apply edited text" }).click();
    await page.getByText("Inbox zero").waitFor();
    assert.deepEqual(bridge.resolutions[1], {
      promptId: "qp-amend",
      body: { action: "edit_and_approve", edited_markdown: "- Saved trips open offline." },
    });
  });
});

test("Workspace: read, amend a section, stage a card, and catch drift", { skip }, async () => {
  const bridge = new FakeBridge();
  seedCards(bridge);
  await withStudio(bridge, "context", async (page) => {
    await page.getByRole("button", { name: /^Product Spec \(2 to review\)$/ }).click();
    const ws = page.locator(".ps-workspace");
    await ws.getByText("Waiting for your review").waitFor();
    await shot(page, "workspace-pending");
    await ws.locator(".ps-change").first().getByRole("button", { name: "Approve" }).click();
    await ws.getByText("Applied “Sign-out scope”.").waitFor();
    assert.equal(await ws.locator(".ps-change").count(), 1);

    await ws.getByRole("button", { name: "2. Sign-in", exact: true }).click();
    await ws.getByRole("button", { name: "Edit section" }).click();
    const editor = ws.getByLabel("Markdown", { exact: true });
    await editor.fill("- Sign-out clears every session.");
    await shot(page, "workspace-edit");

    // Leaving and returning keeps the draft.
    await page.getByRole("button", { name: "Building Context Inspector" }).click();
    await page.getByRole("button", { name: /^Product Spec/ }).click();
    assert.equal(await editor.inputValue(), "- Sign-out clears every session.");

    // The same section changed on disk: nothing is written until the operator decides.
    bridge.content = bridge.content.replace("30 days", "7 days");
    await ws.getByRole("button", { name: "Save to spec" }).click();
    await ws.getByText("“2. Sign-in” changed since you opened it.").waitFor();
    assert.equal(bridge.saves.length, 0);
    await shot(page, "workspace-drift");
    await ws.getByRole("button", { name: "Overwrite with my version" }).click();
    await ws.getByText("Saved to docs/PRODUCT_SPEC.md.").waitFor();
    assert.equal(
      bridge.saves[0],
      SPEC.replace(
        "- Sign-out clears the local session only.\n- Sessions last 30 days.",
        "- Sign-out clears every session."
      )
    );

    await ws.getByRole("button", { name: "Add section" }).click();
    await ws.getByLabel("Section title").fill("Vision");
    await editor.fill("- Trips sync.");
    assert.ok(await ws.getByRole("button", { name: "Send for review" }).isDisabled());
    await ws.getByLabel("Section title").fill("Sync");
    await ws.getByRole("button", { name: "Send for review" }).click();
    await ws.getByText("Sent to the Inbox.").waitFor();
    assert.equal(bridge.staged[0].section_heading, "## Sync");
    assert.equal(bridge.staged[0].mode, "append_section");
    assert.match(String(bridge.staged[0].topic_key), /^operator-add-sync-/);
    assert.equal(await ws.locator(".ps-change").count(), 2);
  });
});

test("Workspace: creates the first spec from the starter template", { skip }, async () => {
  const bridge = new FakeBridge();
  bridge.exists = false;
  await withStudio(
    bridge,
    "context",
    async (page) => {
      await page.getByRole("button", { name: "Product Spec", exact: true }).click();
      const ws = page.locator(".ps-workspace");
      await ws.getByText("This project has no Product Spec").waitFor();
      await shot(page, "workspace-empty");
      await ws.getByRole("button", { name: "Start from template" }).click();
      const editor = ws.getByLabel("Markdown", { exact: true });
      assert.match(await editor.inputValue(), /Who it is for/);
      await editor.fill("# Product Spec — Atlas\n\n## 1. Vision\n- Travellers.\n");
      await ws.getByRole("button", { name: "Create spec" }).click();
      await ws.getByRole("button", { name: "1. Vision" }).click();
      await shot(page, "workspace-narrow");
      assert.equal(bridge.saves.length, 1);
      const overflow = await page.evaluate(
        () => document.querySelector(".ps-workspace")!.scrollWidth -
          document.querySelector(".ps-workspace")!.clientWidth
      );
      assert.ok(overflow <= 1, `workspace overflows by ${overflow}px`);
    },
    { width: 420, height: 860 }
  );
});
