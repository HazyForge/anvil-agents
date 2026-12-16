import test from "node:test";
import assert from "node:assert/strict";

import {
  buildNodeLabelMap,
  collectReviewableTargets,
  computeInboxCategoryCounts,
  parseAutomationSubTabParam,
  resolveNodeDisplay,
  sanitizePromptCachePercentages,
  syncStudioUrlParams,
  unwrapStewardText,
} from "../src/studioFormatters.ts";
import type { InboxEntryDto } from "../src/types.ts";

test("unwrapStewardText defensively unwraps JSON envelopes, fences, nested JSON, and truncated JSON", () => {
  assert.equal(unwrapStewardText("Kept 3 items active."), "Kept 3 items active.");
  assert.equal(unwrapStewardText(null), "");
  assert.equal(unwrapStewardText("   "), "");

  // Standard {"type":"final","content":"..."} envelope
  assert.equal(
    unwrapStewardText('{"type":"final","content":"Bundled 2 completed reviews into one card."}'),
    "Bundled 2 completed reviews into one card."
  );

  // Code-fenced JSON envelope
  assert.equal(
    unwrapStewardText('```json\n{"type":"final","content":"Archived 1 answered question."}\n```'),
    "Archived 1 answered question."
  );

  // Double-encoded nested JSON envelope
  assert.equal(
    unwrapStewardText(
      JSON.stringify({
        type: "final",
        content: JSON.stringify({ summary: "Deduplicated 4 noisy alerts." }),
      })
    ),
    "Deduplicated 4 noisy alerts."
  );

  // Truncated JSON envelope (server cut off closing quote/brace)
  assert.equal(
    unwrapStewardText('{"type":"final","content":"Bundled 3 review items and snoozed 1 stale alert'),
    "Bundled 3 review items and snoozed 1 stale alert"
  );

  // Tool-call-only envelope produces safe human-readable fallback instead of raw JSON
  assert.equal(
    unwrapStewardText('{"type":"tool_calls","tool_calls":[{"name":"curate_inbox"}]}'),
    "Steward curation pass completed."
  );
});

test("collectReviewableTargets reconciles single and Steward-bundled Awaiting Inspection entries", () => {
  const mkEntry = (overrides: Partial<InboxEntryDto>): InboxEntryDto => ({
    id: "e-1",
    category: "completed_awaiting_inspection",
    severity: "normal",
    title: "Completed task",
    summary: "Done",
    detail: null,
    project_id: "anvil-agents",
    work_item_id: "wi-1",
    iso_node_id: null,
    created_at: "2026-12-16T12:00:00Z",
    metadata: {},
    actions: [],
    ...overrides,
  });

  const entries: InboxEntryDto[] = [
    mkEntry({ id: "review_work:anvil-agents:wi-1", work_item_id: "wi-1" }),
    mkEntry({ id: "review_work:anvil-agents:wi-2", work_item_id: "wi-2" }),
    // Steward-bundled review card has work_item_id = null and approve_bundle action payload
    mkEntry({
      id: "bundle:review_batch:world-economy",
      project_id: "world-economy",
      work_item_id: null,
      actions: [
        {
          kind: "approve_bundle",
          label: "Approve All (2)",
          style: "primary",
          payload: {
            group_key: "review_batch:world-economy",
            items: [
              { project_id: "world-economy", work_item_id: "wi-10" },
              { project_id: "world-economy", work_item_id: "wi-11" },
            ],
          },
        },
      ],
    }),
    mkEntry({
      id: "question:q-1",
      category: "question_awaiting_answer",
      severity: "critical",
      work_item_id: null,
    }),
  ];

  const reconciled = collectReviewableTargets(entries);
  assert.equal(reconciled.hasBundledTargets, true);
  assert.equal(reconciled.coveredEntryIds.length, 3);
  assert.deepEqual(
    reconciled.targets.map((t) => `${t.projectId}:${t.workItemId}`),
    ["anvil-agents:wi-1", "anvil-agents:wi-2", "world-economy:wi-10", "world-economy:wi-11"]
  );

  const counts = computeInboxCategoryCounts(entries);
  assert.equal(counts.total, 4);
  assert.equal(counts.critical, 1);
  assert.equal(counts.byCategory.completed_awaiting_inspection, 3);
  assert.equal(counts.byCategory.question_awaiting_answer, 1);
});

test("sanitizePromptCachePercentages clamps nonsensical >100% cache ratios while preserving valid metrics", () => {
  assert.equal(
    sanitizePromptCachePercentages(
      "Observed 12/12 completed real prod spans (100% success, avg 4200ms, 814.6% prompt cache) over last 168h."
    ),
    "Observed 12/12 completed real prod spans (100% success, avg 4200ms, 100.0% prompt cache) over last 168h."
  );

  assert.equal(
    sanitizePromptCachePercentages("prompt-cache hit rate: 245.25%, daily burn 135.0%"),
    "prompt-cache hit rate: 100.00%, daily burn 135.0%"
  );

  // Valid <= 100% prompt-cache ratios remain untouched
  const valid = "Observed 8/8 spans (100% success, avg 1900ms, 91.4% prompt cache) over last 24h.";
  assert.equal(sanitizePromptCachePercentages(valid), valid);
});

test("buildNodeLabelMap and resolveNodeDisplay map 37-char node UUIDs to friendly hostnames with UUID tooltip", () => {
  const wslUuid = "node-11111111-2222-3333-4444-555555555555";
  const archUuid = "node-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
  const unknownUuid = "node-99999999-8888-7777-6666-555555555555";

  const map = buildNodeLabelMap([
    { node_id: wslUuid, label: "ubuntu-wsl" },
    { node_id: archUuid, node_label: "archlinux" },
    // Raw UUID as label must NOT overwrite a friendly hostname
    { node_id: wslUuid, label: wslUuid },
  ]);

  const wsl = resolveNodeDisplay(wslUuid, map);
  assert.equal(wsl.display, "ubuntu-wsl");
  assert.equal(wsl.isResolved, true);
  assert.equal(wsl.title, `ubuntu-wsl (${wslUuid})`);

  const arch = resolveNodeDisplay(archUuid.toUpperCase(), map);
  assert.equal(arch.display, "archlinux");
  assert.ok(arch.title.includes(archUuid.toUpperCase()));

  const unknown = resolveNodeDisplay(unknownUuid, map);
  assert.equal(unknown.isResolved, false);
  assert.equal(unknown.isUuid, true);
  assert.ok(unknown.display.length < 20 && unknown.display.endsWith("…"));
  assert.equal(unknown.title, unknownUuid);

  const plain = resolveNodeDisplay("local", map);
  assert.equal(plain.display, "local");
  assert.equal(plain.title, "local");
});

test("parseAutomationSubTabParam and syncStudioUrlParams keep shareable Automation URLs synchronized", () => {
  assert.equal(parseAutomationSubTabParam("goals"), "goals");
  assert.equal(parseAutomationSubTabParam("schedules"), "schedules");
  assert.equal(parseAutomationSubTabParam("agents"), "agents");
  assert.equal(parseAutomationSubTabParam("agent-hall"), "agents");
  assert.equal(parseAutomationSubTabParam("invalid"), null);

  const url = new URL("http://127.0.0.1:4177/?view=work&project=anvil-agents&work=wi-19");
  assert.equal(
    syncStudioUrlParams(url, { activeView: "automation", automationSubTab: "agents" }),
    true
  );
  assert.equal(url.search, "?view=automation&tab=agents");

  // Re-syncing identical state is a no-op
  assert.equal(
    syncStudioUrlParams(url, { activeView: "automation", automationSubTab: "agents" }),
    false
  );

  // Switching to Schedules updates tab param
  assert.equal(
    syncStudioUrlParams(url, { activeView: "automation", automationSubTab: "schedules" }),
    true
  );
  assert.equal(url.search, "?view=automation&tab=schedules");

  // Leaving Automation clears tab param cleanly
  assert.equal(
    syncStudioUrlParams(url, { activeView: "factory", automationSubTab: "schedules" }),
    true
  );
  assert.equal(url.search, "?view=factory");
});
