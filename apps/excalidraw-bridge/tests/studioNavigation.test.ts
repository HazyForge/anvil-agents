import test from "node:test";
import assert from "node:assert/strict";

import {
  parseStudioUrl,
  planHistoryWrite,
  type StudioNavState,
} from "../src/studioNavigation.ts";
import {
  DAEMON_PREVIEW_CHARS,
  hasQuestionAnswer,
  hiddenTechnicalDetails,
  splitQuestionBody,
} from "../src/inboxQuestions.ts";
import { computeReplyPopoverBounds } from "../src/replyPopoverLayout.ts";

const nav = (patch: Partial<StudioNavState> = {}): StudioNavState => ({
  activeView: "factory",
  automationSubTab: "goals",
  contextMode: "transparency",
  workSelection: null,
  inboxFilter: "all",
  inboxLayout: "triage",
  inboxProject: "all",
  inboxQuery: "",
  ...patch,
});
const plan = (search: string, state: StudioNavState) => {
  const write = planHistoryWrite(`http://studio.test/${search}`, state);
  return write && { kind: write.kind, search: new URL(write.url).search };
};

test("views and sub-tabs push; a URL that already matches writes nothing", () => {
  assert.deepEqual(plan("?view=factory", nav({ activeView: "inbox" })), {
    kind: "push",
    search: "?view=inbox",
  });
  assert.deepEqual(
    plan("?view=automation&tab=goals", nav({ activeView: "automation", automationSubTab: "agents" })),
    { kind: "push", search: "?view=automation&tab=agents" }
  );
  assert.deepEqual(plan("?view=context", nav({ activeView: "context", contextMode: "product_spec" })), {
    kind: "push",
    search: "?view=context&tab=product_spec",
  });
  assert.equal(plan("?view=inbox", nav({ activeView: "inbox" })), null);
});

test("filling in or refining the current view replaces instead of pushing", () => {
  assert.deepEqual(plan("", nav()), { kind: "replace", search: "?view=factory" });
  assert.deepEqual(plan("?view=automation", nav({ activeView: "automation" })), {
    kind: "replace",
    search: "?view=automation&tab=goals",
  });
  assert.deepEqual(
    plan("?view=inbox", nav({ activeView: "inbox", inboxFilter: "failed_task", inboxLayout: "grid" })),
    { kind: "replace", search: "?view=inbox&category=failed_task&layout=cards" }
  );
  assert.deepEqual(
    plan(
      "?view=work",
      nav({ activeView: "work", workSelection: { projectId: "atlas", workItemId: "wi-1" } })
    ),
    { kind: "replace", search: "?view=work&project=atlas&work=wi-1" }
  );
});

test("leaving a view drops its parameters and keeps unrelated ones", () => {
  assert.deepEqual(plan("?view=inbox&category=failed_task&layout=cards&recording=r1", nav()), {
    kind: "push",
    search: "?view=factory&recording=r1",
  });
});

test("Inbox project and search round-trip through the URL without leaking into other views", () => {
  const scoped = nav({ activeView: "inbox", inboxProject: "atlas", inboxQuery: " disk & ram " });
  const write = plan("?view=inbox", scoped);
  assert.deepEqual(write, { kind: "replace", search: "?view=inbox&project=atlas&q=disk+%26+ram" });
  const parsed = parseStudioUrl(write!.search);
  assert.deepEqual([parsed.inboxProject, parsed.inboxQuery], ["atlas", "disk & ram"]);
  assert.equal(plan(write!.search, scoped), null);

  assert.deepEqual(plan(write!.search, nav({ activeView: "inbox" })), {
    kind: "replace",
    search: "?view=inbox",
  });
  assert.deepEqual(plan(write!.search, { ...scoped, activeView: "work" }), {
    kind: "push",
    search: "?view=work",
  });
  const work = parseStudioUrl("?view=work&project=atlas&work=wi-1&q=x");
  assert.deepEqual([work.inboxProject, work.inboxQuery], ["all", ""]);
});

test("parseStudioUrl restores Inbox state and ignores unknown values", () => {
  const inbox = parseStudioUrl("?view=inbox&category=blocked_agent&layout=cards");
  assert.equal(inbox.inboxFilter, "blocked_agent");
  assert.equal(inbox.inboxLayout, "grid");
  const bad = parseStudioUrl("?view=nope&category=nope&layout=nope&tab=nope");
  assert.deepEqual(
    [bad.view, bad.inboxFilter, bad.inboxLayout, bad.automationSubTab],
    [null, "all", "triage", null]
  );
  assert.equal(parseStudioUrl("?tab=agents").view, "automation");
  assert.equal(parseStudioUrl("?view=time-travel").view, "time_travel");
});

test("reply popover stays between the header and the Mats controls", () => {
  const fits = computeReplyPopoverBounds({
    paneTop: 46,
    paneBottom: 900,
    overlayTopBottom: null,
    controlsTop: 760,
  });
  assert.deepEqual(fits, { bottom: 150, maxHeight: 694 });

  // A HUD over the canvas counts as the header.
  const live = computeReplyPopoverBounds({
    paneTop: 0,
    paneBottom: 900,
    overlayTopBottom: 60,
    controlsTop: 850,
  });
  assert.equal(900 - live.bottom - live.maxHeight, 70);

  // Too short for both: stay inside the pane so the close button is reachable.
  const short = computeReplyPopoverBounds({
    paneTop: 46,
    paneBottom: 240,
    overlayTopBottom: null,
    controlsTop: 120,
  });
  assert.equal(short.maxHeight, 150);
  assert.ok(240 - short.bottom - short.maxHeight >= 46);
});

test("splitQuestionBody lifts proposals out of their fences, nested code included", () => {
  const blocks = splitQuestionBody(
    "Approve this update?\n\nCurrent baseline:\n```markdown\n## API\nOld.\n```\n\nRationale: clearer\n\n" +
      "Proposed spec Markdown:\n```markdown\n## API\n```\nGET /v1\n```\n- **Stable**\n```"
  );
  assert.deepEqual(
    blocks.map((b) => [b.kind, b.markdown, b.truncated]),
    [
      ["text", "Approve this update?\n\nCurrent baseline:", false],
      ["doc", "## API\nOld.", false],
      ["text", "Rationale: clearer\n\nProposed spec Markdown:", false],
      ["doc", "## API\n```\nGET /v1\n```\n- **Stable**", false],
    ]
  );
});

test("splitQuestionBody tidies a preview the daemon cut mid-word", () => {
  const cut = "- Verify and publish single builds. ".repeat(40).slice(0, DAEMON_PREVIEW_CHARS - 4) + " sin";
  assert.equal(cut.length, DAEMON_PREVIEW_CHARS);
  const [, doc] = splitQuestionBody(`Proposed spec Markdown:\n\`\`\`markdown\n${cut}\n\`\`\``);
  assert.equal(doc.truncated, true);
  assert.match(doc.markdown, / …$/);
  assert.doesNotMatch(doc.markdown, /sin …|```/);

  const glued = splitQuestionBody("```markdown\n- Build and publish sin ```\nThen this.");
  assert.deepEqual(glued, [
    { kind: "doc", markdown: "- Build and publish …", truncated: true },
    { kind: "text", markdown: "Then this.", truncated: false },
  ]);

  const openCode = splitQuestionBody("```markdown\nText\n```js\nconst a = lon");
  assert.equal(openCode[0].markdown, "Text\n```js\nconst a = …\n```");
});

test("a general question's document ends at its first closing fence", () => {
  const blocks = splitQuestionBody("```md\n# A\n```\nRun this:\n```sh\nls\n```");
  assert.deepEqual(blocks.map((b) => b.markdown), ["# A", "Run this:\n```sh\nls\n```"]);
});

test("hasQuestionAnswer needs a pick or non-blank text", () => {
  assert.equal(hasQuestionAnswer(["q1"], {}), false);
  assert.equal(hasQuestionAnswer(["q1"], { q1: { selected: [], other_text: "  \n" } }), false);
  assert.equal(hasQuestionAnswer(["q1"], { q1: { selected: [], other_text: " ok " } }), true);
  assert.equal(hasQuestionAnswer(["q1"], { q1: { selected: ["Yes"], other_text: "" } }), true);
});

test("hiddenTechnicalDetails leaves out text the card already shows", () => {
  assert.equal(hiddenTechnicalDetails("1 question\n\nRaw summary:\nFull $& body", ["Full $& body"]), "1 question");
  assert.equal(hiddenTechnicalDetails("Same", ["Same"]), null);
  assert.equal(hiddenTechnicalDetails("Exit code 1", ["Build failed"]), "Exit code 1");
});
