import test from "node:test";
import assert from "node:assert/strict";

import {
  getNextTrappedFocusTarget,
  resolveFocusRestoreTarget,
} from "../src/studioA11y.ts";

function fakeEl(id: string, connected = true): HTMLElement {
  return {
    id,
    isConnected: connected,
    tabIndex: 0,
    disabled: false,
    getAttribute: () => null,
    getClientRects: () => [{ width: 100, height: 24 }],
  } as unknown as HTMLElement;
}

test("getNextTrappedFocusTarget wraps forward and backward across multiple focusables", () => {
  const input = fakeEl("search-input");
  const item1 = fakeEl("item-1");
  const item2 = fakeEl("item-2");
  const focusables = [input, item1, item2];

  assert.equal(getNextTrappedFocusTarget(focusables, input, false), item1);
  assert.equal(getNextTrappedFocusTarget(focusables, item1, false), item2);
  assert.equal(getNextTrappedFocusTarget(focusables, item2, false), input);

  assert.equal(getNextTrappedFocusTarget(focusables, input, true), item2);
  assert.equal(getNextTrappedFocusTarget(focusables, item2, true), item1);
  assert.equal(getNextTrappedFocusTarget(focusables, item1, true), input);
});

test("getNextTrappedFocusTarget keeps Tab and Shift+Tab trapped on single search input (empty/filtered results)", () => {
  const input = fakeEl("search-input");
  const focusables = [input];

  assert.equal(getNextTrappedFocusTarget(focusables, input, false), input);
  assert.equal(getNextTrappedFocusTarget(focusables, input, true), input);
  assert.equal(getNextTrappedFocusTarget(focusables, null, false), input);
  assert.equal(getNextTrappedFocusTarget(focusables, null, true), input);
});

test("getNextTrappedFocusTarget snaps external activeElement into first/last focusable", () => {
  const input = fakeEl("search-input");
  const item1 = fakeEl("item-1");
  const outside = fakeEl("outside-btn");

  assert.equal(getNextTrappedFocusTarget([input, item1], outside, false), input);
  assert.equal(getNextTrappedFocusTarget([input, item1], outside, true), item1);
  assert.equal(getNextTrappedFocusTarget([], outside, false), null);
});

test("resolveFocusRestoreTarget returns previous opener when eligible and falls back cleanly for Ctrl+K", () => {
  const opener = fakeEl("opener-btn", true);
  const disconnected = fakeEl("stale-btn", false);
  const fallback = fakeEl("cmd-topbar-btn", true);

  assert.equal(resolveFocusRestoreTarget(opener, fallback), opener);
  assert.equal(resolveFocusRestoreTarget(null, fallback), fallback);
  assert.equal(resolveFocusRestoreTarget(disconnected, fallback), fallback);
  assert.equal(resolveFocusRestoreTarget(disconnected, null), null);
});
