import React from "react";
import type {
  ChatWidget,
  ProjectQueueReceiptWidget,
  QueueReceiptItem,
  QueueReceiptStatus,
} from "./types";

const ALLOWED_STATUSES: ReadonlySet<QueueReceiptStatus> = new Set([
  "queued",
  "in_progress",
  "updated",
  "waiting_to_start",
]);

function isNonEmptyString(v: unknown): v is string {
  return typeof v === "string" && v.trim().length > 0;
}

/**
 * Strict runtime validator for outbound `ChatWidget` payloads arriving over `/ws` or recordings.
 * Unknown widget kinds, unsupported schema versions, or malformed entries are dropped fail-closed
 * so the surrounding plain-text `<ChatMarkdown />` fallback always renders safely.
 */
export function parseChatWidgets(raw: unknown): ChatWidget[] {
  if (!Array.isArray(raw)) return [];
  const valid: ChatWidget[] = [];
  for (const entry of raw) {
    if (!entry || typeof entry !== "object") continue;
    const obj = entry as Record<string, unknown>;
    if (obj.kind !== "project_queue_receipt") continue;
    if (obj.version !== 1) continue;
    const status = obj.status as QueueReceiptStatus;
    if (!ALLOWED_STATUSES.has(status)) continue;
    if (
      !isNonEmptyString(obj.receipt_key) ||
      !isNonEmptyString(obj.project_id) ||
      !isNonEmptyString(obj.project_name) ||
      !isNonEmptyString(obj.goal) ||
      !isNonEmptyString(obj.understood) ||
      !isNonEmptyString(obj.next_step)
    ) {
      continue;
    }
    const stack_revision =
      typeof obj.stack_revision === "number" && Number.isFinite(obj.stack_revision)
        ? obj.stack_revision
        : 0;
    const supersedes_key = isNonEmptyString(obj.supersedes_key) ? obj.supersedes_key : undefined;

    const parsedItems: QueueReceiptItem[] = [];
    if (Array.isArray(obj.items)) {
      for (const rawItem of obj.items) {
        if (!rawItem || typeof rawItem !== "object") continue;
        const itemObj = rawItem as Record<string, unknown>;
        const itemStatus = itemObj.status as QueueReceiptStatus;
        if (!isNonEmptyString(itemObj.title) || !ALLOWED_STATUSES.has(itemStatus)) continue;
        parsedItems.push({
          title: itemObj.title.trim(),
          status: itemStatus,
        });
      }
    }

    valid.push({
      kind: "project_queue_receipt",
      version: 1,
      receipt_key: obj.receipt_key.trim(),
      supersedes_key,
      project_id: obj.project_id.trim(),
      project_name: obj.project_name.trim(),
      status,
      goal: obj.goal.trim(),
      understood: obj.understood.trim(),
      next_step: obj.next_step.trim(),
      stack_revision,
      items: parsedItems.length > 0 ? parsedItems : undefined,
    });
  }
  return valid;
}

function statusLabel(status: QueueReceiptStatus): string {
  switch (status) {
    case "queued":
      return "Queued";
    case "in_progress":
      return "In progress";
    case "updated":
      return "Updated";
    case "waiting_to_start":
      return "Queued · waiting";
  }
}

function itemStatusLabel(status: QueueReceiptStatus): string {
  switch (status) {
    case "queued":
      return "Queued";
    case "in_progress":
      return "In progress";
    case "updated":
      return "Updated";
    case "waiting_to_start":
      return "Waiting";
  }
}

interface ReceiptCardProps {
  receipt: ProjectQueueReceiptWidget;
}

/**
 * Strictly read-only, inert outbound receipt card tied to an app-verified ProjectStack.
 * Never submits input, triggers scheduling, or executes model-supplied UI.
 */
const ProjectQueueReceiptCard: React.FC<ReceiptCardProps> = React.memo(({ receipt }) => {
  const boardItems = receipt.items ?? [];
  const activeCount = boardItems.filter((it) => it.status === "in_progress").length;
  const headerStatusText =
    receipt.status === "in_progress" && activeCount >= 2
      ? `${activeCount} in progress`
      : statusLabel(receipt.status);

  return (
    <div
      className={`queue-receipt-card status-${receipt.status}`}
      data-receipt-key={receipt.receipt_key}
      data-project-id={receipt.project_id}
      data-status={receipt.status}
      role="status"
      aria-label={`${receipt.project_name}: ${headerStatusText} — ${receipt.goal}`}
    >
      <div className="queue-receipt-head">
        <span className="queue-receipt-project">
          <span className="queue-receipt-dot" aria-hidden="true" />
          <span>{receipt.project_name}</span>
        </span>
        <span className={`queue-receipt-badge status-${receipt.status}`}>
          {headerStatusText}
        </span>
      </div>

      <div className="queue-receipt-goal">{receipt.goal}</div>
      <div className="queue-receipt-understood">{receipt.understood}</div>

      {boardItems.length >= 2 && (
        <ul className="queue-receipt-board" aria-label={`${receipt.project_name} task board`}>
          {boardItems.map((it, idx) => (
            <li
              key={`${receipt.receipt_key}-item-${idx}`}
              className={`queue-receipt-board-row status-${it.status}`}
            >
              <span className={`queue-receipt-board-dot status-${it.status}`} aria-hidden="true" />
              <span className="queue-receipt-board-title">{it.title}</span>
              <span className={`queue-receipt-board-status status-${it.status}`}>
                {itemStatusLabel(it.status)}
              </span>
            </li>
          ))}
        </ul>
      )}

      <div className="queue-receipt-foot">
        <span className="queue-receipt-next">Next: {receipt.next_step}</span>
        {receipt.supersedes_key && (
          <span className="queue-receipt-supersedes">Updates earlier goal</span>
        )}
      </div>
    </div>
  );
});

ProjectQueueReceiptCard.displayName = "ProjectQueueReceiptCard";

interface ChatWidgetListProps {
  widgets: ChatWidget[];
}

export const ChatWidgetList: React.FC<ChatWidgetListProps> = React.memo(({ widgets }) => {
  if (widgets.length === 0) return null;
  return (
    <div className="chat-widget-list">
      {widgets.map((w) => {
        switch (w.kind) {
          case "project_queue_receipt":
            return <ProjectQueueReceiptCard key={w.receipt_key} receipt={w} />;
        }
      })}
    </div>
  );
});

ChatWidgetList.displayName = "ChatWidgetList";
