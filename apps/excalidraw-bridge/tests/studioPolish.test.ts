import test from "node:test";
import assert from "node:assert/strict";

import {
  deckEntityOriginBadge,
  deckSearchAliases,
  describeMachinePressure,
  formatCompactTokens,
  formatTokenLaneLabel,
  formatWorktreeCount,
  INBOX_CARDS_PAGE_SIZE,
  inboxActionDisplayLabel,
  isProtectedBuiltinAgent,
  matchesDeckRosterFilter,
  pageForItemIndex,
  paginateItems,
  parseInlineCodeSegments,
  reconcileDeckSelection,
  resolveInboxProject,
  sortWorkItemsDefault,
  WORK_ITEMS_PAGE_SIZE,
} from "../src/studioPolish.ts";

test("formatCompactTokens scales billion-scale counts to B suffix cleanly", () => {
  assert.equal(formatCompactTokens(0), "0");
  assert.equal(formatCompactTokens(-5), "0");
  assert.equal(formatCompactTokens(Number.NaN), "0");
  assert.equal(formatCompactTokens(842), "842");
  assert.equal(formatCompactTokens(4_250), "4.25k");
  assert.equal(formatCompactTokens(4_250, 1), "4.3k");
  assert.equal(formatCompactTokens(45_600), "45.6k");
  assert.equal(formatCompactTokens(25_400_000), "25.40M");
  assert.equal(formatCompactTokens(25_400_000, 1), "25.4M");
  assert.equal(formatCompactTokens(1_000_000_000), "1.00B");
  assert.equal(formatCompactTokens(1_153_100_000, 1), "1.15B");
  assert.equal(formatCompactTokens(12_631_640_000), "12.63B");
});

test("parseInlineCodeSegments renders backtick identifiers as code chips and preserves edge cases", () => {
  assert.deepEqual(
    parseInlineCodeSegments("Use `anvil-agents` and `docs/PRODUCT_SPEC.md` when auditing."),
    [
      { kind: "text", value: "Use " },
      { kind: "code", value: "anvil-agents" },
      { kind: "text", value: " and " },
      { kind: "code", value: "docs/PRODUCT_SPEC.md" },
      { kind: "text", value: " when auditing." },
    ]
  );

  // Unmatched backtick and empty pairs stay plain text.
  assert.deepEqual(parseInlineCodeSegments("Keep `unclosed and `` empty intact"), [
    { kind: "text", value: "Keep " },
    { kind: "code", value: "unclosed and " },
    { kind: "text", value: "` empty intact" },
  ]);
  assert.deepEqual(parseInlineCodeSegments("Single stray ` backtick"), [
    { kind: "text", value: "Single stray ` backtick" },
  ]);
  assert.deepEqual(parseInlineCodeSegments("Line 1 `no\nwrap` line 2"), [
    { kind: "text", value: "Line 1 `no\nwrap` line 2" },
  ]);
  assert.deepEqual(parseInlineCodeSegments(""), []);
});

test("isProtectedBuiltinAgent hides destructive delete only for builtin profiles", () => {
  assert.equal(isProtectedBuiltinAgent({ origin: "builtin" }), true);
  assert.equal(isProtectedBuiltinAgent({ origin: "BUILTIN" }), true);
  assert.equal(isProtectedBuiltinAgent({ origin: "operator" }), false);
  assert.equal(isProtectedBuiltinAgent({ origin: "pm" }), false);
  assert.equal(isProtectedBuiltinAgent({ origin: null }), false);
  assert.equal(isProtectedBuiltinAgent({}), false);
});

test("paginateItems and pageForItemIndex bound large Work Items and Inbox lists", () => {
  const workItems = Array.from({ length: 552 }, (_, i) => `wi-${i + 1}`);
  const first = paginateItems(workItems, 1, WORK_ITEMS_PAGE_SIZE);
  assert.equal(first.items.length, WORK_ITEMS_PAGE_SIZE);
  assert.equal(first.totalPages, 12);
  assert.equal(first.startIndex, 0);
  assert.equal(first.endIndex, 50);

  const last = paginateItems(workItems, 99, WORK_ITEMS_PAGE_SIZE);
  assert.equal(last.page, 12);
  assert.equal(last.items.length, 2);
  assert.deepEqual(last.items, ["wi-551", "wi-552"]);

  assert.equal(pageForItemIndex(0, WORK_ITEMS_PAGE_SIZE), 1);
  assert.equal(pageForItemIndex(49, WORK_ITEMS_PAGE_SIZE), 1);
  assert.equal(pageForItemIndex(50, WORK_ITEMS_PAGE_SIZE), 2);
  assert.equal(pageForItemIndex(-1, WORK_ITEMS_PAGE_SIZE), 1);

  const inbox = Array.from({ length: 75 }, (_, i) => `card-${i + 1}`);
  const inboxPage2 = paginateItems(inbox, 2, INBOX_CARDS_PAGE_SIZE);
  assert.equal(inboxPage2.items.length, 24);
  assert.equal(inboxPage2.totalPages, 4);
  assert.equal(inboxPage2.startIndex, 24);
  assert.equal(inboxPage2.endIndex, 48);

  const empty = paginateItems([], 3, INBOX_CARDS_PAGE_SIZE);
  assert.equal(empty.items.length, 0);
  assert.equal(empty.page, 1);
  assert.equal(empty.totalPages, 1);
});

test("reconcileDeckSelection keeps visible unit, falls back to first match, or clears when empty", () => {
  assert.equal(reconcileDeckSelection(["ctrl-1", "hall-1"], "hall-1"), "hall-1");
  assert.equal(reconcileDeckSelection(["hall-1", "hall-2"], "ctrl-1"), "hall-1");
  assert.equal(reconcileDeckSelection(["hall-1"], null), "hall-1");
  assert.equal(reconcileDeckSelection([], "ctrl-1"), null);
});

test("formatTokenLaneLabel formats known lanes and unknown snake_case lanes into Title Case", () => {
  assert.equal(formatTokenLaneLabel("agent_hall"), "Agent Hall");
  assert.equal(formatTokenLaneLabel("human_trier"), "Human Trier");
  assert.equal(formatTokenLaneLabel("artifact_producer"), "Artifact Producer");
  assert.equal(formatTokenLaneLabel("quota_strategist"), "Quota Strategist");
  assert.equal(formatTokenLaneLabel("goal_director"), "Goal Director");
  assert.equal(formatTokenLaneLabel("scheduler"), "Scheduler");
  assert.equal(formatTokenLaneLabel("efficiency_architect"), "Efficiency Architect");
  assert.equal(formatTokenLaneLabel("inbox_steward"), "Inbox Steward");
  assert.equal(formatTokenLaneLabel("system_ops"), "System Ops");
  assert.equal(formatTokenLaneLabel("specialist"), "Specialists");
  assert.equal(formatTokenLaneLabel("builder:agy"), "Builder · AGY");
  assert.equal(formatTokenLaneLabel("agent_hall:videographer"), "Agent Hall · Videographer");
  assert.equal(formatTokenLaneLabel("custom_qa_auditor"), "Custom QA Auditor");
});

test("sortWorkItemsDefault surfaces active and recent items across projects ahead of old completed work", () => {
  const ordered = sortWorkItemsDefault([
    { id: "old-done", status: "completed", updated_at: "2026-12-20T01:00:00Z", priority: 10 },
    { id: "queued-new", status: "queued", updated_at: "2026-12-22T05:00:00Z", priority: 1 },
    { id: "active-old", status: "active", updated_at: "2026-12-21T01:00:00Z", priority: 2 },
    { id: "active-new", status: "active", updated_at: "2026-12-22T10:00:00Z", priority: 1 },
    { id: "failed-1", status: "failed", updated_at: "2026-12-22T09:00:00Z", priority: 5 },
  ]);
  assert.deepEqual(
    ordered.map((i) => i.id),
    ["active-new", "active-old", "queued-new", "failed-1", "old-done"]
  );
});

test("matchesDeckRosterFilter includes all Agent Hall profiles under HALL and clarifies origin badges", () => {
  const ctrlTrier = { category: "control_plane", entity_id: "human_trier", custom_profile_id: null };
  const builtinHall = { category: "agent_hall", entity_id: "agent_hall:human_trier", custom_profile_id: "human_trier" };
  const customHall = { category: "custom", entity_id: "agent_hall:videographer", custom_profile_id: "videographer" };

  assert.equal(matchesDeckRosterFilter(ctrlTrier, "agent_hall"), false);
  assert.equal(matchesDeckRosterFilter(builtinHall, "agent_hall"), true);
  assert.equal(matchesDeckRosterFilter(customHall, "agent_hall"), true);
  assert.equal(matchesDeckRosterFilter(builtinHall, "custom"), false);
  assert.equal(matchesDeckRosterFilter(customHall, "custom"), true);

  assert.equal(deckEntityOriginBadge(ctrlTrier), "CTRL ENGINE");
  assert.equal(deckEntityOriginBadge(builtinHall), "HALL · BUILT-IN");
  assert.equal(deckEntityOriginBadge(customHall), "HALL · CUSTOM");
});

test("formatWorktreeCount and inboxActionDisplayLabel polish singular/plural and duplicate labels", () => {
  assert.equal(formatWorktreeCount(0), "0 worktrees");
  assert.equal(formatWorktreeCount(1), "1 worktree");
  assert.equal(formatWorktreeCount(3), "3 worktrees");
  assert.equal(
    inboxActionDisplayLabel({ kind: "inspect_work", label: "Technical Details" }),
    "Open work item"
  );
  assert.equal(
    inboxActionDisplayLabel({ kind: "approve_work", label: "Acknowledge" }),
    "Acknowledge"
  );
});

test("describeMachinePressure names the metric behind the level", () => {
  const machine = {
    online: true,
    pressure_level: "high",
    cpu_usage_percent: 5,
    mem_total_mib: 16384,
    mem_used_percent: 40,
    disk_total_gib: 500,
    disk_available_percent: 15.5,
    waiting_agents_count: 3,
    availability_score: 5,
  };
  const high = describeMachinePressure(machine);
  assert.equal(high.label, "High pressure · Disk 15.5% free");
  assert.match(high.title, /CPU 5% · RAM 40% · Disk 15\.5% free/);
  assert.match(high.title, /Availability score 5\/100.*3 waiting/);
  assert.equal(
    describeMachinePressure({ ...machine, cpu_usage_percent: 95, pressure_level: "critical" }).label,
    "Critical pressure · CPU 95%"
  );
  // Missing telemetry is left out rather than reported as 0%.
  const bare = { ...machine, cpu_usage_percent: null, mem_total_mib: 0, disk_total_gib: 0 };
  assert.equal(describeMachinePressure({ ...bare, pressure_level: "healthy" }).label, "Healthy");
  assert.equal(describeMachinePressure({ ...machine, online: false }).label, "Offline");
});

test("resolveInboxProject trusts the URL until the inbox loads, then drops unknown ids", () => {
  assert.equal(resolveInboxProject("ghost", [], false), "ghost");
  assert.equal(resolveInboxProject("ghost", ["atlas"], true), "all");
  assert.equal(resolveInboxProject("atlas", ["atlas"], true), "atlas");
});

test("deckSearchAliases makes only Agent Hall personas findable by hall name", () => {
  assert.equal(deckSearchAliases({ category: "custom", entity_id: "x" }), "agent hall");
  assert.equal(deckSearchAliases({ category: "builder", entity_id: "builder:x" }), "");
});
