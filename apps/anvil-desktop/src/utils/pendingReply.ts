import type { BrowserHandoffSessionDto, PendingReplyItem } from "../types";

const GENERIC_BLOCKER_PROMPTS = new Set([
  "how would you like to proceed",
  "what would you like to do",
  "how should we proceed",
  "how should i proceed",
  "please confirm how to proceed",
]);

export function isGenericBlockerQuestion(text?: string | null): boolean {
  if (!text) return false;
  const normalized = text
    .trim()
    .replace(/[?.!]+$/, "")
    .toLowerCase();
  return GENERIC_BLOCKER_PROMPTS.has(normalized);
}

/**
 * Produce a readable, compact summary for a PendingReply banner or Inbox card.
 * Never lets a generic placeholder like `"How would you like to proceed?"` hide
 * the real blocker context stored in `item.content`.
 */
export function formatPendingReplySummary(item: PendingReplyItem, maxChars = 220): string {
  const q = item.question?.trim();
  if (q && !(item.kind === "blocker" && isGenericBlockerQuestion(q))) {
    return q;
  }
  const raw = (item.content || q || "").trim();
  if (!raw) return "Awaiting your reply.";

  let cleaned = raw
    .replace(/^\*\*[^*]+\*\*\s*(?:\([^)]+\))?\s*:\s*/i, "")
    .replace(/^blocked\s*:\s*/i, "")
    .replace(/\[([^\]]+)\]\((?:https?:\/\/[^\s)]+|[^)]+)\)/g, "$1")
    .replace(/\[([^\]]+)\]\(https?:\/\/\S*/g, "$1")
    .replace(/[`*]+/g, "")
    .replace(/\s+/g, " ")
    .trim();

  if (!cleaned) cleaned = raw;
  if (cleaned.length <= maxChars) return cleaned;
  const slice = cleaned.slice(0, maxChars);
  const lastSpace = slice.lastIndexOf(" ");
  const cut = lastSpace > maxChars * 0.6 ? slice.slice(0, lastSpace) : slice;
  return `${cut.replace(/[,;:\s]+$/, "")}…`;
}

/**
 * Returns true if an unstructured blocker pending reply is already covered by an active
 * `waiting_for_user` Live Browser Handoff banner (matching session ID or project ID),
 * avoiding duplicate top + bottom amber banners for the same incident.
 */
export function isPendingReplyCoveredByHandoff(
  item: PendingReplyItem,
  waitingHandoffs: BrowserHandoffSessionDto[]
): boolean {
  if (
    item.kind !== "blocker" ||
    item.question_prompt != null ||
    (item.choices ?? []).length > 0 ||
    waitingHandoffs.length === 0
  ) {
    return false;
  }
  const body = item.content || "";
  const itemPid = item.project_id?.trim().toLowerCase() || "";
  return waitingHandoffs.some((h) => {
    if (h.status !== "waiting_for_user") return false;
    if (h.session_id && body.includes(h.session_id)) return true;
    const hPid = h.project_id?.trim().toLowerCase() || "";
    return Boolean(hPid && itemPid && hPid === itemPid);
  });
}

export function isUnknownHandoffError(err: unknown): boolean {
  const msg = err instanceof Error ? err.message : String(err ?? "");
  return msg.toLowerCase().includes("unknown browser handoff session");
}
