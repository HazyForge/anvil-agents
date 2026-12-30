import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";

import { baseSnapshot, skipBrowser as skip, withStudio, type ApiHandler } from "./support/studioHarness.ts";

type Page = import("playwright").Page;

const SHOTS = process.env.STUDIO_SHOTS;
const shot = async (page: Page, name: string) => {
  if (SHOTS) await page.screenshot({ path: path.join(SHOTS, `${name}.png`) });
};

const NAMES = Array.from({ length: 8 }, (_, i) => `Project Number ${i + 1}`);
const PROJECTS = NAMES.map((name, i) => ({
  project: {
    id: `proj-${i + 1}`,
    name,
    summary: `${name} summary`,
    default_agent: "codex",
    stack_revision: 1,
    properties: {},
  },
  stack: {
    active: null,
    queued: Array.from({ length: 3 }, (_, k) => ({
      id: `wi-${k + 1}`,
      title: `Queued ${k + 1}`,
      status: "queued",
      agent_name: "codex",
      prompt: "",
      priority: 1,
      steering_notes: [],
    })),
    recent_terminal: [],
  },
  kb_files: [],
}));
const PROJECT_EVENTS = PROJECTS.map(({ project }) => ({
  type: "project_upserted",
  project_id: project.id,
  name: project.name,
  summary: project.summary,
  default_agent: "codex",
}));

const SPEC_QUESTION =
  "Approve writing this Product Spec update to `docs/PRODUCT_SPEC.md`?\n\nRationale: clearer\n\n" +
  "Proposed spec Markdown:\n```markdown\n## Release rules\n" +
  "- Verify and **publish** single builds.\n".repeat(60).slice(0, 1_200 - "## Release rules\n".length) +
  "\n```";

function questionEntry(id: string, question: string) {
  return {
    id: `question:${id}`,
    category: "question_awaiting_answer",
    severity: "critical",
    title: `Card ${id}`,
    summary: question,
    detail: "1 question(s) awaiting your answer",
    project_id: "proj-1",
    created_at: "2026-12-22T10:00:00Z",
    metadata: { questions: [{ id: "q", header: "Decision", question, options: [] }] },
    operator_brief: {
      headline: `Card ${id}`,
      what_was_done: "Shortened",
      why_it_matters: "",
      results: [],
      risks: [],
      attention_level: "decision_required",
      attention_reason: "",
      technical_details: `1 question(s) awaiting your answer\n\nRaw summary:\n${question}`,
    },
    actions: [
      { kind: "answer_question", label: "Answer", style: "primary", payload: { prompt_id: id } },
      { kind: "dismiss_question", label: "Dismiss", style: "secondary", payload: { prompt_id: id } },
    ],
  };
}

const INBOX = {
  generated_at: "2026-12-22T10:00:00Z",
  total_count: 2,
  critical_count: 2,
  counts_by_category: { question_awaiting_answer: 2 },
  curated_entries: [],
  entries: [questionEntry("spec", SPEC_QUESTION), questionEntry("short", "Which region ships first?")],
};

const NODE = { node_id: "node-a", label: "studio-build-host-01", created_at: "2026-12-01T00:00:00Z" };
const ROLE = { role: "leader", term: 4 };
const api: ApiHandler = (_method, pathname) => {
  if (pathname.startsWith("/api/inbox")) return [200, { ok: true, inbox: INBOX }];
  if (pathname === "/api/work-items") return [200, { ok: true, items: [] }];
  if (pathname === "/api/checkpoints") return [200, { ok: true, checkpoints: [] }];
  if (pathname === "/api/daemon/status") {
    return [200, { attached: true, daemon: { ok: true, node: NODE, role: ROLE, head_cursor: { term: 4, seq: 1 } } }];
  }
  if (pathname === "/api/daemon/cluster") {
    return [
      200,
      {
        attached: true,
        cluster: {
          self_node: NODE,
          role: ROLE,
          term: 4,
          health_state: "healthy",
          writable: true,
          head_cursor: { term: 4, seq: 1 },
          mesh: { provider: "none", online: true },
          peers: [{ node_id: "node-b", label: "peer-b", role: "follower", online: true, advertise_addr: "", last_applied_seq: 1 }],
        },
      },
    ];
  }
  return [200, {}];
};

const search = (page: Page) => new URL(page.url()).search;
const waitSearch = (page: Page, expected: string) =>
  page.waitForFunction((s) => window.location.search === s, expected);
const viewTab = (page: Page, name: string) =>
  page.locator(".studio-view-nav button", { hasText: name });

test("Back and Forward step through views and sub-tabs without leaving Studio", { skip }, async () => {
  await withStudio({ path: "/", api }, async (page) => {
    await waitSearch(page, "?view=factory");
    const start = await page.evaluate(() => window.history.length);

    await viewTab(page, "Inbox").click();
    await waitSearch(page, "?view=inbox");
    await viewTab(page, "Work").click();
    await waitSearch(page, "?view=work");
    await viewTab(page, "Automation").click();
    await waitSearch(page, "?view=automation&tab=goals");
    await page.getByRole("button", { name: "Agent Hall", exact: true }).click();
    await waitSearch(page, "?view=automation&tab=agents");
    // Re-selecting the current view adds nothing.
    await viewTab(page, "Automation").click();
    assert.equal(await page.evaluate(() => window.history.length), start + 4);

    for (const expected of ["?view=automation&tab=goals", "?view=work", "?view=inbox", "?view=factory"]) {
      await page.goBack();
      await waitSearch(page, expected);
    }
    await page.locator('.view-nav-btn[aria-current="page"]', { hasText: "Factory" }).waitFor();
    await page.goForward();
    await waitSearch(page, "?view=inbox");
    await page.getByRole("heading", { name: "Execution Inbox" }).waitFor();
    await page.goForward();
    await page.goForward();
    await page.goForward();
    await waitSearch(page, "?view=automation&tab=agents");
    assert.equal(await page.evaluate(() => window.history.length), start + 4);
  });
});

test("Inbox category and layout survive reload and Back", { skip }, async () => {
  await withStudio({ path: "/?view=inbox", api }, async (page) => {
    await page.getByRole("tab", { name: "All Cards" }).click();
    await page.locator(".wb-filter-pill", { hasText: "Questions" }).click();
    const deep = "?view=inbox&category=question_awaiting_answer&layout=cards";
    await waitSearch(page, deep);
    await page.reload();
    await page.locator(".wb-filter-pill.active", { hasText: "Questions" }).waitFor();
    await page.locator(".wb-inbox-card").first().waitFor();
    assert.equal(await page.getByRole("tab", { name: "All Cards" }).getAttribute("aria-selected"), "true");
    assert.equal(await page.locator(".wb-inbox-card").count(), 2);

    await viewTab(page, "Resources").click();
    await waitSearch(page, "?view=resources");
    await page.goBack();
    await waitSearch(page, deep);
    await page.locator(".wb-filter-pill.active", { hasText: "Questions" }).waitFor();
  });
});

test("Inbox project and search survive reload and Back, and clear from the URL", { skip }, async () => {
  const snapshot = baseSnapshot(PROJECT_EVENTS, PROJECTS);
  await withStudio({ path: "/?view=inbox&layout=cards", api, snapshot }, async (page) => {
    const project = page.getByLabel("Filter inbox by project");
    const query = page.getByLabel("Search inbox");
    await page.locator(".wb-inbox-card").nth(1).waitFor();
    await project.selectOption("proj-1");
    await query.fill("card short");
    const deep = "?view=inbox&layout=cards&project=proj-1&q=card+short";
    await waitSearch(page, deep);

    const assertScoped = async () => {
      await page.waitForFunction(() => document.querySelectorAll(".wb-inbox-card").length === 1);
      assert.equal(await project.inputValue(), "proj-1");
      assert.equal(await query.inputValue(), "card short");
    };
    await page.reload();
    await assertScoped();
    await waitSearch(page, deep);
    await viewTab(page, "Work").click();
    await waitSearch(page, "?view=work");
    await page.goBack();
    await waitSearch(page, deep);
    await assertScoped();

    await page.getByRole("button", { name: "Clear", exact: true }).click();
    await waitSearch(page, "?view=inbox&layout=cards");

    // A known project with no cards stays selected; an unknown one falls back to all projects.
    const origin = new URL(page.url()).origin;
    await page.goto(`${origin}/?view=inbox&layout=cards&project=proj-2`);
    await page.getByRole("heading", { name: "No matching inbox items" }).waitFor();
    await page.waitForFunction(
      () => document.querySelector<HTMLSelectElement>(".wb-inbox-project-select")?.selectedOptions[0]?.text === "Project Number 2"
    );
    await page.goto(`${origin}/?view=inbox&layout=cards&project=ghost`);
    await waitSearch(page, "?view=inbox&layout=cards");
    await page.locator(".wb-inbox-card").nth(1).waitFor();
    assert.equal(await project.inputValue(), "all");
  });
});

for (const width of [1131, 1440, 420]) {
  test(`Inbox search placeholder fits its field at ${width}px`, { skip }, async () => {
    await withStudio({ path: "/?view=inbox", viewport: { width, height: 774 }, api }, async (page) => {
      const input = page.getByLabel("Search inbox");
      await input.waitFor();
      for (const tab of ["Swift Triage", "All Cards"]) {
        await page.getByRole("tab", { name: tab }).click();
        const fit = await input.evaluate((el: HTMLInputElement) => {
          const css = getComputedStyle(el);
          const ctx = document.createElement("canvas").getContext("2d")!;
          ctx.font = css.font;
          return {
            text: ctx.measureText(el.placeholder).width,
            room: el.clientWidth - parseFloat(css.paddingLeft) - parseFloat(css.paddingRight),
          };
        });
        assert.ok(fit.text > 0 && fit.text < fit.room, JSON.stringify(fit));
        const select = (await page.getByLabel("Filter inbox by project").boundingBox())!;
        assert.ok(select.width > 90, `project filter squeezed to ${select.width}px`);
        const field = (await input.boundingBox())!;
        assert.ok(select.x > field.x + field.width, "search and project filter share a row");
      }
      await shot(page, `inbox-search-${width}`);
    });
  });
}

test("Factory mat chips: the name inspects, the eye toggles visibility", { skip }, async () => {
  await withStudio(
    { path: "/", layout: { dockOpen: false }, snapshot: baseSnapshot(PROJECT_EVENTS, PROJECTS) },
    async (page) => {
      const count = page.locator(".project-mats-count");
      await count.getByText("8/8").waitFor();
      const eye = page.getByRole("button", { name: "Show Project Number 2 mat on Factory" });
      assert.equal(await eye.getAttribute("aria-pressed"), "true");
      assert.equal(await eye.getAttribute("title"), "Hide Project Number 2 mat on Factory");
      await eye.click();
      await count.getByText("7/8").waitFor();
      assert.equal(await eye.getAttribute("aria-pressed"), "false");
      assert.equal(await eye.getAttribute("title"), "Show Project Number 2 mat on Factory");
      await shot(page, "mats-hidden");
      await eye.click();
      await count.getByText("8/8").waitFor();

      await page
        .locator(".project-mats-bar")
        .getByRole("button", { name: "Inspect Project Number 2", exact: true })
        .click();
      await page.locator('[data-builder-project="proj-2"]').waitFor();
      assert.equal(await count.textContent(), "8/8");
      await shot(page, "mats-inspect");
    }
  );
});

test("Inbox question cards: readable proposal, honest details toggle, empty-answer guard", { skip }, async () => {
  const sent: Record<string, unknown>[] = [];
  const recording: ApiHandler = (method, pathname, body) => {
    if (pathname.includes("question") && method === "POST") sent.push(body);
    return api(method, pathname, body);
  };
  await withStudio({ path: "/?view=inbox&layout=cards", api: recording }, async (page) => {
    const spec = page.locator(".wb-inbox-card", { hasText: "Card spec" });
    await spec.waitFor();
    const doc = spec.locator(".wb-question-doc");
    assert.equal(await doc.count(), 1, "the proposal appears once");
    assert.ok((await doc.locator("strong").count()) > 5);
    assert.doesNotMatch((await spec.textContent()) ?? "", /```/);
    await spec.getByText("Preview only").waitFor();
    assert.ok(await doc.evaluate((el) => el.scrollHeight > el.clientHeight));

    const body = spec.locator(".wb-tech-disclosure-body");
    assert.equal(await body.count(), 0);
    await spec.getByRole("button", { name: "▸ Technical details" }).click();
    assert.ok(await body.isVisible());
    assert.doesNotMatch((await body.textContent()) ?? "", /Raw summary/);
    await shot(page, "inbox-questions");
    await spec.getByRole("button", { name: "▾ Hide technical details" }).click();
    assert.equal(await body.count(), 0);

    const short = page.locator(".wb-inbox-card", { hasText: "Card short" });
    const answer = short.getByRole("button", { name: "Answer", exact: true });
    const input = short.getByRole("textbox");
    assert.ok(await answer.isDisabled());
    await input.fill("   ");
    assert.ok(await answer.isDisabled());
    await input.press("Enter");
    await short.getByRole("alert").waitFor();
    assert.ok(await input.evaluate((el) => el === document.activeElement));
    assert.equal(sent.length, 0);

    await input.fill("Europe");
    assert.equal(await short.getByRole("alert").count(), 0);
    assert.ok(await answer.isEnabled());
    await input.press("Enter");
    await short.waitFor({ state: "detached" });
    assert.equal(sent.length, 1);
  });
});

for (const size of [
  { width: 1440, height: 900 },
  { width: 1366, height: 620 },
  { width: 420, height: 800 },
]) {
  test(`Factory reply popover stays on screen and clear of Mats (${size.width}x${size.height})`, { skip }, async () => {
    let socket: import("playwright").WebSocketRoute | null = null;
    await withStudio(
      {
        path: "/",
        viewport: size,
        layout: { dockOpen: false },
        snapshot: baseSnapshot(PROJECT_EVENTS, PROJECTS),
        onSocket: (ws) => (socket = ws),
      },
      async (page) => {
        await page.locator(".project-mats-bar").waitFor();
        socket!.send(
          JSON.stringify({
            kind: "event",
            event: {
              type: "message_stored",
              seq: 1,
              id: "long",
              sender: "assistant",
              destination: "local_chat",
              content: "A long paragraph about the build.\n\n".repeat(120),
            },
          })
        );
        const popover = page.locator(".system-reply-toast");
        await popover.waitFor();
        await shot(page, `popover-${size.width}`);
        const box = async (sel: string) => (await page.locator(sel).boundingBox())!;
        const pop = await box(".system-reply-toast");
        const header = await box(".studio-nav-bar");
        const mats = await box(".project-mats-bar");
        assert.ok(pop.y >= header.y + header.height, "below the header");
        assert.ok(pop.y + pop.height <= mats.y, "above the Mats controls");
        assert.ok(
          await page.locator(".system-reply-text").evaluate((el) => el.scrollHeight > el.clientHeight)
        );
        await popover.getByPlaceholder("Reply right here").click();
        await popover.getByRole("button", { name: "Open Chat" }).click({ trial: true });
        await popover.getByRole("button", { name: "Dismiss reply" }).click();
        await popover.waitFor({ state: "detached" });
      }
    );
  });
}

for (const width of [1366, 1440]) {
  test(`all seven workspace tabs fit at ${width}px`, { skip }, async () => {
    await withStudio(
      { path: "/?view=inbox", viewport: { width, height: 800 }, api, snapshot: baseSnapshot(PROJECT_EVENTS, PROJECTS) },
      async (page) => {
        await page.getByText("studio-build-host-01").first().waitFor();
        await page.locator(".studio-view-nav .nav-badge").nth(1).waitFor();
        await shot(page, `header-${width}`);
        const nav = await page.locator(".studio-view-nav").evaluate((el) => ({
          overflow: el.scrollWidth - el.clientWidth,
          tabs: el.querySelectorAll("button").length,
        }));
        assert.equal(nav.tabs, 7);
        assert.ok(nav.overflow <= 0, `tabs overflow by ${nav.overflow}px`);
        const bar = await page.locator(".studio-nav-bar").evaluate((el) => el.scrollWidth - el.clientWidth);
        assert.ok(bar <= 0, `header overflows by ${bar}px`);
      }
    );
  });
}

test("a deep-linked tab scrolls into view when the tab bar overflows", { skip }, async () => {
  await withStudio(
    { path: "/?view=automation&tab=goals", viewport: { width: 860, height: 700 }, api },
    async (page) => {
      const visible = () =>
        page.locator(".studio-view-nav").evaluate((nav) => {
          const n = nav.getBoundingClientRect();
          const b = nav.querySelector(".active")!.getBoundingClientRect();
          return { inside: b.left >= n.left - 1 && b.right <= n.right + 1, overflow: nav.scrollWidth > nav.clientWidth };
        });
      await shot(page, "header-860");
      assert.deepEqual(await visible(), { inside: true, overflow: false }, "the tabs fit on their own row");
      // Tabs can still outgrow the bar (long badges, zoomed text), so force that here.
      await page.addStyleTag({ content: ".studio-nav-bar > .studio-view-nav { flex: 0 0 300px !important; }" });
      await page.waitForFunction(() => {
        const nav = document.querySelector(".studio-view-nav")!;
        return nav.clientWidth <= 300 && nav.scrollLeft > 0;
      });
      assert.deepEqual(await visible(), { inside: true, overflow: true });
      await viewTab(page, "Factory").click();
      await waitSearch(page, "?view=factory");
      assert.equal((await visible()).inside, true);
    }
  );
});

test("full-page views have no floating pills over their content", { skip }, async () => {
  await withStudio({ path: "/?view=inbox", api }, async (page) => {
    for (const name of ["Inbox", "Work", "Resources", "Context", "Automation"]) {
      await viewTab(page, name).click();
      await page.locator('.view-nav-btn[aria-current="page"]', { hasText: name }).waitFor();
      assert.equal(await page.getByText("Return to Factory").count(), 0);
    }
    await page.locator(".studio-nav-bar").getByRole("button", { name: "Split Factory" }).click();
    await page.locator(".split-factory-pane").waitFor();
  });
});

test("Inspect <Project> reveals its Builders card, and dock tabs never clip", { skip }, async () => {
  await withStudio(
    {
      path: "/",
      viewport: { width: 1366, height: 768 },
      layout: { dockOpen: true, dockWidth: 320, dockTab: "chat" },
      snapshot: baseSnapshot(PROJECT_EVENTS, PROJECTS),
    },
    async (page) => {
      await page.locator(".studio-tabs").waitFor();
      for (const target of ["Project Number 8", "Project Number 1"]) {
        await page.locator(".cmd-topbar-btn").click();
        await page.locator(".cmd-palette-input").fill(`Inspect ${target}`);
        await page.locator(".cmd-palette-list button").first().getByText(`Inspect ${target}`).waitFor();
        await page.locator(".cmd-palette-input").press("Enter");
        const card = page.locator(`[data-builder-project="proj-${target.at(-1)}"]`);
        await card.waitFor();
        await page.waitForFunction((id) => {
          const r = document.querySelector(`[data-builder-project="${id}"]`)!.getBoundingClientRect();
          const b = document.querySelector(".studio-drawer .studio-body")!.getBoundingClientRect();
          return r.top >= b.top - 1 && r.top < b.bottom - 40;
        }, `proj-${target.at(-1)}`);
      }
      await shot(page, "dock-320");
      const clipped = await page.locator(".studio-tabs").evaluate((bar) => {
        const box = bar.getBoundingClientRect();
        return Array.from(bar.querySelectorAll("button"))
          .filter((b) => {
            const r = b.getBoundingClientRect();
            return r.left < box.left - 1 || r.right > box.right + 1 || r.bottom > box.bottom + 1 || b.scrollWidth > b.clientWidth;
          })
          .map((b) => b.textContent);
      });
      assert.deepEqual(clipped, []);
    }
  );
});
