/**
 * Pure Studio UI helpers for wi-61:
 * - Billion-scale compact token formatting (`B`, `M`, `k`)
 * - Inline backtick-delimited identifier parsing (`<code>` chips)
 * - Bounded list pagination/windowing for Work Items & Execution Inbox
 * - Built-in protected Agent Hall profile check
 * - Agent Forge Deck filtered roster selection reconciliation
 */

export const WORK_ITEMS_PAGE_SIZE = 50;
export const INBOX_CARDS_PAGE_SIZE = 24;

/**
 * Formats token counts compactly across all Studio surfaces, scaling cleanly into billions (`B`)
 * instead of oversized `12631.64M` / `1153.1M` strings.
 */
export function formatCompactTokens(count: number, millionDecimals: 1 | 2 = 2): string {
  if (!Number.isFinite(count) || count <= 0) return "0";
  if (count < 1_000) return String(Math.round(count));
  if (count < 10_000) {
    return `${(count / 1_000).toFixed(millionDecimals === 1 ? 1 : 2)}k`;
  }
  if (count < 1_000_000) return `${(count / 1_000).toFixed(1)}k`;
  if (count < 1_000_000_000) return `${(count / 1_000_000).toFixed(millionDecimals)}M`;
  return `${(count / 1_000_000_000).toFixed(2)}B`;
}

export interface InlineCodeSegment {
  kind: "text" | "code";
  value: string;
}

/**
 * Splits plain prose into alternating text and inline `` `code` `` segments.
 * Unmatched backticks, empty `` `` `` pairs, and multiline spans remain literal text.
 */
export function parseInlineCodeSegments(text: string): InlineCodeSegment[] {
  if (!text) return [];
  const out: InlineCodeSegment[] = [];
  const pattern = /`([^`\r\n]+)`/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      out.push({ kind: "text", value: text.slice(lastIndex, match.index) });
    }
    const inner = match[1];
    if (inner.trim().length > 0) {
      out.push({ kind: "code", value: inner });
    } else {
      out.push({ kind: "text", value: match[0] });
    }
    lastIndex = pattern.lastIndex;
  }
  if (lastIndex < text.length) {
    out.push({ kind: "text", value: text.slice(lastIndex) });
  }
  return out;
}

export interface PageSliceResult<T> {
  items: T[];
  page: number;
  totalPages: number;
  totalCount: number;
  startIndex: number;
  endIndex: number;
}

/**
 * Slices a list into a strictly bounded 1-indexed page so large lists (e.g. 550+ work items or
 * 100+ inbox cards) only mount one page of DOM nodes at a time.
 */
export function paginateItems<T>(
  allItems: readonly T[],
  requestedPage: number,
  pageSize: number
): PageSliceResult<T> {
  const safePageSize = Math.max(1, Math.floor(pageSize));
  const totalCount = allItems.length;
  const totalPages = Math.max(1, Math.ceil(totalCount / safePageSize));
  const page = Math.max(1, Math.min(totalPages, Math.floor(requestedPage) || 1));
  const startIndex = (page - 1) * safePageSize;
  const endIndex = Math.min(totalCount, startIndex + safePageSize);
  return {
    items: allItems.slice(startIndex, endIndex),
    page,
    totalPages,
    totalCount,
    startIndex,
    endIndex,
  };
}

/** Returns the 1-indexed page containing `itemIndex`, or 1 if not found. */
export function pageForItemIndex(itemIndex: number, pageSize: number): number {
  if (itemIndex < 0) return 1;
  return Math.floor(itemIndex / Math.max(1, Math.floor(pageSize))) + 1;
}

/**
 * Built-in seeded Agent Hall defaults (`origin === "builtin"`) are protected from destructive
 * deletion in the UI (`BUILT-IN · PROTECTED`).
 */
export function isProtectedBuiltinAgent(profile: { origin?: string | null }): boolean {
  return (profile.origin ?? "").trim().toLowerCase() === "builtin";
}

/**
 * Reconciles the inspected unit in Agent Forge Deck when category/search filters change:
 * keeps the current selection if still visible, selects the first visible unit if it moved out
 * of the filtered roster, or returns `null` when no units match.
 */
export function reconcileDeckSelection(
  filteredEntityIds: readonly string[],
  currentSelectedId: string | null
): string | null {
  if (filteredEntityIds.length === 0) return null;
  if (currentSelectedId && filteredEntityIds.includes(currentSelectedId)) {
    return currentSelectedId;
  }
  return filteredEntityIds[0];
}
