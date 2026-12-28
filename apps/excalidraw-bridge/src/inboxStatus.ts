/** Pure Inbox helpers: failed-task severity and reasons, and what "acknowledge all" covers. */

import type { InboxAttentionLevel, InboxEntryDto } from "./types";

/**
 * A failure is never merely informational: the daemon grades normal-severity failures (such as
 * repeated goal dispatches) as `informational`, which would paint them green.
 */
export function effectiveAttentionLevel(
  entry: Pick<InboxEntryDto, "category" | "operator_brief">
): InboxAttentionLevel | null {
  const level = entry.operator_brief?.attention_level ?? null;
  return entry.category === "failed_task" && level === "informational"
    ? "review_recommended"
    : level;
}

/** Stand-ins the daemon sends when it recorded no reason. */
const NO_REASON = new Set([
  "goal dispatch failed",
  "multiple dispatches failed for this goal",
  "work item failed",
]);

export interface FailureReason {
  text: string;
  count: number;
}

/**
 * Distinct recorded reasons behind a failed-task card, newest first with repeats counted. Bundles
 * keep them per member; their own summary may be a rewritten overview. Empty when none was recorded.
 */
export function failureReasons(
  entry: Pick<InboxEntryDto, "category" | "summary" | "metadata">
): FailureReason[] {
  if (entry.category !== "failed_task") return [];
  const members = entry.metadata?.bundle_members;
  const raw =
    Array.isArray(members) && members.length > 0
      ? members.map((m) => (m as { summary?: unknown } | null)?.summary)
      : [entry.summary];
  const counts = new Map<string, number>();
  for (const value of raw) {
    const text = typeof value === "string" ? value.trim() : "";
    if (!text || NO_REASON.has(text.toLowerCase().replace(/\.$/, ""))) continue;
    counts.set(text, (counts.get(text) ?? 0) + 1);
  }
  return Array.from(counts, ([text, count]) => ({ text, count }));
}

/** True when `text` only repeats (possibly cut short) a reason the card already shows. */
export function repeatsReason(text: string, reasons: readonly FailureReason[]): boolean {
  const norm = (s: string) => s.replace(/\s+/g, " ").trim();
  const short = norm(text).replace(/…$/, "");
  return short.length > 0 && reasons.some((r) => norm(r.text).startsWith(short));
}

/** Names both units when bundles make the number of updates differ from the number of cards. */
export function acknowledgeAllLabel(updates: number, cards: number): string {
  if (updates === cards) return `Acknowledge All (${updates})`;
  return `Acknowledge ${updates} updates in ${cards} ${cards === 1 ? "card" : "cards"}`;
}
