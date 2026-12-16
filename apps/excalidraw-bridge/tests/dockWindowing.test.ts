import test from "node:test";
import assert from "node:assert/strict";

import {
  BUILDER_MILESTONE_PAGE_STEP,
  CHAT_MESSAGE_PAGE_STEP,
  DEFAULT_BUILDER_MILESTONE_WINDOW,
  DEFAULT_CHAT_MESSAGE_WINDOW,
  computeLimitToIncludeId,
  sliceLatestAscending,
  sliceLatestDescending,
  truncatePreview,
} from "../src/dockWindowing.ts";

test("sliceLatestDescending returns bounded newest-first window and scales cleanly to 50k items", () => {
  const total = 50_000;
  const items = Array.from({ length: total }, (_, idx) => ({ seq: idx + 1 }));

  const t0 = performance.now();
  const win = sliceLatestDescending(
    items,
    DEFAULT_BUILDER_MILESTONE_WINDOW,
    BUILDER_MILESTONE_PAGE_STEP
  );
  const elapsedMs = performance.now() - t0;

  assert.equal(win.totalCount, total);
  assert.equal(win.visible.length, DEFAULT_BUILDER_MILESTONE_WINDOW);
  assert.equal(win.hiddenOlderCount, total - DEFAULT_BUILDER_MILESTONE_WINDOW);
  assert.equal(win.nextPageIncrement, BUILDER_MILESTONE_PAGE_STEP);
  assert.equal(win.visible[0]?.seq, total);
  assert.equal(win.visible[win.visible.length - 1]?.seq, total - DEFAULT_BUILDER_MILESTONE_WINDOW + 1);
  assert.ok(elapsedMs < 25, `expected O(limit) slice in <25ms, got ${elapsedMs.toFixed(2)}ms`);

  // Progressive page expansion loads one bounded page at a time
  const expanded = sliceLatestDescending(
    items,
    DEFAULT_BUILDER_MILESTONE_WINDOW + BUILDER_MILESTONE_PAGE_STEP,
    BUILDER_MILESTONE_PAGE_STEP
  );
  assert.equal(expanded.visible.length, DEFAULT_BUILDER_MILESTONE_WINDOW + BUILDER_MILESTONE_PAGE_STEP);
  assert.equal(expanded.hiddenOlderCount, total - expanded.visible.length);
  assert.equal(expanded.visible[0]?.seq, total);
  assert.equal(expanded.visible[expanded.visible.length - 1]?.seq, total - expanded.visible.length + 1);
});

test("sliceLatestAscending returns bounded chronological tail for Chat and clamps near start", () => {
  const items = Array.from({ length: 200 }, (_, idx) => ({ id: `m-${idx + 1}`, seq: idx + 1 }));

  const initial = sliceLatestAscending(items, DEFAULT_CHAT_MESSAGE_WINDOW, CHAT_MESSAGE_PAGE_STEP);
  assert.equal(initial.totalCount, 200);
  assert.equal(initial.visible.length, DEFAULT_CHAT_MESSAGE_WINDOW);
  assert.equal(initial.hiddenOlderCount, 200 - DEFAULT_CHAT_MESSAGE_WINDOW);
  assert.equal(initial.nextPageIncrement, CHAT_MESSAGE_PAGE_STEP);
  assert.equal(initial.visible[0]?.seq, 200 - DEFAULT_CHAT_MESSAGE_WINDOW + 1);
  assert.equal(initial.visible[initial.visible.length - 1]?.seq, 200);

  // Near the beginning, nextPageIncrement clamps to remaining hidden items
  const nearTop = sliceLatestAscending(items, 185, CHAT_MESSAGE_PAGE_STEP);
  assert.equal(nearTop.visible.length, 185);
  assert.equal(nearTop.hiddenOlderCount, 15);
  assert.equal(nearTop.nextPageIncrement, 15);
  assert.equal(nearTop.visible[0]?.seq, 16);

  // At/past total length, hiddenOlderCount is 0
  const all = sliceLatestAscending(items, 500, CHAT_MESSAGE_PAGE_STEP);
  assert.equal(all.visible.length, 200);
  assert.equal(all.hiddenOlderCount, 0);
  assert.equal(all.nextPageIncrement, 0);
});

test("computeLimitToIncludeId expands window only when reply target is older than current window", () => {
  const items = Array.from({ length: 150 }, (_, idx) => ({ id: `msg-${idx + 1}` }));

  // Already in latest 60 window -> unchanged
  assert.equal(computeLimitToIncludeId(items, "msg-140", 60), 60);
  // Missing ID -> unchanged
  assert.equal(computeLimitToIncludeId(items, "msg-nonexistent", 60), 60);
  // Older message at index 9 (141 messages from tail) -> expands to 141
  assert.equal(computeLimitToIncludeId(items, "msg-10", 60), 141);
});

test("truncatePreview avoids mid-word chops and ends truncated INTERNAL SIGNALS previews with ellipsis", () => {
  // Short text passes through unchanged without adding ellipsis
  assert.equal(truncatePreview("All checks passed cleanly", 110), "All checks passed cleanly");

  // Long INTERNAL SIGNALS preview ends cleanly with ellipsis and does not cut mid-word
  const longSignal =
    "Completed autonomous browser audit across Factory timeline overlay controls and identified severe contrast failures on Agent Hall cards";
  const preview = truncatePreview(longSignal, 110);
  assert.ok(preview.endsWith("…"), `expected trailing ellipsis, got: ${JSON.stringify(preview)}`);
  assert.ok(preview.length <= 110, `expected <= 110 chars, got ${preview.length}`);
  // Must not end with a broken word fragment like "identifie…" or "Agent Hal…"
  const withoutEllipsis = preview.slice(0, -1);
  assert.ok(
    longSignal.startsWith(withoutEllipsis) &&
      (longSignal.length === withoutEllipsis.length || /[\s,;:\-–—]/.test(longSignal[withoutEllipsis.length])),
    `expected clean word boundary cut, got: ${JSON.stringify(preview)}`
  );

  // Strips trailing punctuation before ellipsis
  const punctuated = "Status report ready, pending verification, awaiting signoff — detailed breakdown follows in artifact";
  const punctuatedPreview = truncatePreview(punctuated, 62);
  assert.ok(punctuatedPreview.endsWith("…"));
  assert.ok(!/[\s,;:\-–—]…$/.test(punctuatedPreview), `unexpected dangling separator before ellipsis: ${punctuatedPreview}`);

  // Single unbroken token still truncates cleanly with ellipsis within budget
  const token = "x".repeat(140);
  const tokenPreview = truncatePreview(token, 110);
  assert.equal(tokenPreview.length, 110);
  assert.ok(tokenPreview.endsWith("…"));
});
