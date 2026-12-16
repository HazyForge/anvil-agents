/**
 * Bounded rendering window helpers and preview truncation for Studio Execution Dock
 * tabs (`Builders`, `Chat`, and `INTERNAL SIGNALS (SIG)`).
 */

export const DEFAULT_BUILDER_MILESTONE_WINDOW = 100;
export const BUILDER_MILESTONE_PAGE_STEP = 100;

export const DEFAULT_BUILDER_VERBATIM_WINDOW = 80;
export const BUILDER_VERBATIM_PAGE_STEP = 80;

export const DEFAULT_EVIDENCE_FILES_WINDOW = 40;

export const DEFAULT_CHAT_MESSAGE_WINDOW = 60;
export const CHAT_MESSAGE_PAGE_STEP = 60;

export interface WindowSliceResult<T> {
  visible: T[];
  totalCount: number;
  hiddenOlderCount: number;
  nextPageIncrement: number;
}

/**
 * Returns the latest `visibleLimit` items from a chronological array in
 * newest-first (descending) order in O(visibleLimit) time without cloning or
 * reversing the full history array.
 */
export function sliceLatestDescending<T>(
  chronological: readonly T[],
  visibleLimit: number,
  pageStep: number,
): WindowSliceResult<T> {
  const totalCount = chronological.length;
  const clampedLimit = Math.max(0, Math.min(totalCount, Math.floor(visibleLimit)));
  const visible: T[] = new Array(clampedLimit);
  for (let i = 0; i < clampedLimit; i++) {
    visible[i] = chronological[totalCount - 1 - i];
  }
  const hiddenOlderCount = totalCount - clampedLimit;
  const safeStep = Math.max(1, Math.floor(pageStep));
  const nextPageIncrement = Math.min(safeStep, hiddenOlderCount);
  return {
    visible,
    totalCount,
    hiddenOlderCount,
    nextPageIncrement,
  };
}

/**
 * Returns the latest `visibleLimit` items from a chronological array in
 * oldest-to-newest (ascending) order (e.g. live-tail Chat view).
 */
export function sliceLatestAscending<T>(
  chronological: readonly T[],
  visibleLimit: number,
  pageStep: number,
): WindowSliceResult<T> {
  const totalCount = chronological.length;
  const clampedLimit = Math.max(0, Math.min(totalCount, Math.floor(visibleLimit)));
  const start = totalCount - clampedLimit;
  const visible = start === 0 ? chronological.slice() : chronological.slice(start);
  const hiddenOlderCount = start;
  const safeStep = Math.max(1, Math.floor(pageStep));
  const nextPageIncrement = Math.min(safeStep, hiddenOlderCount);
  return {
    visible,
    totalCount,
    hiddenOlderCount,
    nextPageIncrement,
  };
}

/**
 * Computes the minimum ascending tail window size needed to include the item
 * with `targetId`, preserving `currentLimit` if the item is already included or
 * not present.
 */
export function computeLimitToIncludeId<T extends { id: string }>(
  chronological: readonly T[],
  targetId: string,
  currentLimit: number,
): number {
  const idx = chronological.findIndex((item) => item.id === targetId);
  if (idx < 0) return currentLimit;
  const needed = chronological.length - idx;
  return needed > currentLimit ? needed : currentLimit;
}

/**
 * Truncates preview text to at most `maxChars` characters, preferring a clean
 * word boundary before appending a single horizontal ellipsis (`…`) so previews
 * never cut off mid-word without indication.
 */
export function truncatePreview(text: string, maxChars: number): string {
  const normalized = text.trim().replace(/\s+/g, " ");
  if (maxChars <= 0) return "";
  if (normalized.length <= maxChars) return normalized;
  if (maxChars === 1) return "…";

  const budget = maxChars - 1;
  let cut = normalized.slice(0, budget);
  const nextChar = normalized[budget];

  // If the cut lands inside a word (next character is not whitespace), back up to
  // the last whitespace boundary when one exists within a reasonable portion of
  // the preview budget so we avoid mid-word chops.
  if (nextChar && !/\s/.test(nextChar)) {
    const lastSpace = cut.lastIndexOf(" ");
    if (lastSpace >= Math.floor(budget * 0.5)) {
      cut = cut.slice(0, lastSpace);
    }
  }

  cut = cut.replace(/[\s,;:\-–—(]+$/u, "");
  if (!cut) {
    cut = normalized.slice(0, budget).trimEnd();
  }
  return `${cut}…`;
}
