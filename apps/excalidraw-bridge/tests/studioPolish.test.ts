import test from "node:test";
import assert from "node:assert/strict";

import {
  formatCompactTokens,
  INBOX_CARDS_PAGE_SIZE,
  isProtectedBuiltinAgent,
  pageForItemIndex,
  paginateItems,
  parseInlineCodeSegments,
  reconcileDeckSelection,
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
