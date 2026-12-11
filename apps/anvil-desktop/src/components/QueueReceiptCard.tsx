import React from "react";
import type { ChatReceiptDto } from "../types";

function formatStatusLabel(raw: string): string {
  switch (raw) {
    case "in_progress":
      return "In progress";
    case "queued":
      return "Queued";
    case "updated":
      return "Updated";
    case "waiting_to_start":
      return "Waiting";
    case "completed":
    case "done":
      return "Completed";
    default:
      return raw.replace(/_/g, " ");
  }
}

export const QueueReceiptCard: React.FC<{
  receipt: ChatReceiptDto;
  supersededByStatus?: string | null;
  onSelectProject?: (projectId: string) => void;
}> = React.memo(({ receipt, supersededByStatus, onSelectProject }) => {
  const items = receipt.items ?? [];
  const statusClass = receipt.status.toLowerCase();
  const isCompleted = statusClass === "completed" || statusClass === "done";
  const isSupersededCompleted =
    !isCompleted &&
    (supersededByStatus === "completed" || supersededByStatus === "done");

  return (
    <div
      className={`queue-receipt-card status-${statusClass}${
        isSupersededCompleted ? " is-superseded" : ""
      }`}
      role="status"
      aria-label={`${receipt.project_name}: ${formatStatusLabel(receipt.status)} — ${receipt.goal}`}
    >
      <div className="queue-receipt-head">
        <button
          type="button"
          className="queue-receipt-project-btn"
          onClick={() => onSelectProject?.(receipt.project_id)}
          title={`Inspect ${receipt.project_name} in Projects drawer`}
        >
          {isCompleted ? (
            <span className="status-check-sm" aria-hidden="true">
              ✓
            </span>
          ) : (
            <span className={`status-dot-sm tone-${statusClass}`} />
          )}
          <span>{receipt.project_name}</span>
        </button>
        <div className="queue-receipt-badges">
          {isSupersededCompleted && (
            <span className="receipt-pill tone-completed-muted">Completed ↓</span>
          )}
          <span className={`receipt-pill tone-${statusClass}`}>
            {isCompleted ? "✓ Completed" : formatStatusLabel(receipt.status)}
          </span>
        </div>
      </div>

      {receipt.goal && <div className="queue-receipt-goal">{receipt.goal}</div>}
      {receipt.understood && (
        <div className="queue-receipt-understood">{receipt.understood}</div>
      )}

      {items.length > 0 && (
        <ul className="queue-receipt-items">
          {items.map((it, idx) => {
            const itStatus = it.status.toLowerCase();
            const itDone = itStatus === "completed" || itStatus === "done";
            return (
              <li
                key={`${receipt.receipt_key}-${idx}`}
                className={`queue-receipt-item ${itDone ? "is-done" : ""}`}
              >
                {itDone ? (
                  <span className="status-check-sm" aria-hidden="true">
                    ✓
                  </span>
                ) : (
                  <span className={`status-dot-sm tone-${itStatus}`} />
                )}
                <span className="queue-receipt-item-title">{it.title}</span>
                <span className={`queue-receipt-item-status tone-${itStatus}`}>
                  {formatStatusLabel(it.status)}
                </span>
              </li>
            );
          })}
        </ul>
      )}

      {receipt.next_step && (
        <div className="queue-receipt-foot">
          <span className="mono-label">{isCompleted ? "Status:" : "Next:"}</span>
          <span className="queue-receipt-next">{receipt.next_step}</span>
          {receipt.supersedes_key && (
            <span className="queue-receipt-supersedes">
              {isCompleted ? "Closes earlier queued task" : "Updates earlier goal"}
            </span>
          )}
        </div>
      )}
    </div>
  );
});

QueueReceiptCard.displayName = "QueueReceiptCard";
