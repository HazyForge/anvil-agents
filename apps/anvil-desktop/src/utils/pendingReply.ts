import type {
  BrowserHandoffSessionDto,
  DesktopChatMessage,
  PendingReplyItem,
  ReplyContextDto,
} from "../types";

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

/**
 * Build canonical reply provenance metadata from a PendingReplyItem so replies sent from
 * the pending strip or Inbox drawer always route deterministically and display clear labels in chat.
 */
export function buildReplyContextFromPending(item: PendingReplyItem): ReplyContextDto {
  const projectId = item.project_id ?? item.question_prompt?.project_id ?? null;
  const title =
    item.title?.trim() ||
    item.question_prompt?.title?.trim() ||
    (projectId ? `Project Floor (${projectId})` : item.kind === "blocker" ? "Blocker" : "Question");
  return {
    reply_to_message_id: item.message_id,
    prompt_id: item.question_prompt?.prompt_id ?? null,
    project_id: projectId,
    question_title: title,
    question_preview: formatPendingReplySummary(item, 180),
  };
}

/**
 * Build canonical reply provenance metadata when explicitly replying to an assistant message in chat.
 */
export function buildReplyContextFromMessage(msg: DesktopChatMessage): ReplyContextDto {
  const qp = (msg.widgets ?? []).find((w) => w.widget === "question_prompt");
  const projectId = msg.project_id ?? (qp && qp.widget === "question_prompt" ? qp.project_id : null) ?? null;
  const title =
    (qp && qp.widget === "question_prompt" ? qp.title : null) ||
    (projectId ? `Project Floor (${projectId})` : msg.lane ? `Anvil (${msg.lane})` : "Anvil Question");
  const rawPreview =
    (qp && qp.widget === "question_prompt" && qp.questions?.[0]?.question) ||
    msg.content ||
    "";
  const cleaned = rawPreview
    .replace(/[`*#]+/g, "")
    .replace(/\s+/g, " ")
    .trim();
  const preview = cleaned.length > 180 ? `${cleaned.slice(0, 179).trimEnd()}…` : cleaned;
  return {
    reply_to_message_id: msg.id,
    prompt_id: qp && qp.widget === "question_prompt" ? qp.prompt_id : null,
    project_id: projectId,
    question_title: title,
    question_preview: preview || null,
  };
}
