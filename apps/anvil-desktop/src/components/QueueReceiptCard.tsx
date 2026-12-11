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
  onSelectProject?: (projectId: string) => void;
}> = React.memo(({ receipt, onSelectProject }) => {
  const items = receipt.items ?? [];
  const statusClass = receipt.status.toLowerCase();

  return (
    <div
      className={`queue-receipt-card status-${statusClass}`}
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
          <span className={`status-dot-sm tone-${statusClass}`} />
          <span>{receipt.project_name}</span>
        </button>
        <span className={`receipt-pill tone-${statusClass}`}>
          {formatStatusLabel(receipt.status)}
        </span>
      </div>

      {receipt.goal && <div className="queue-receipt-goal">{receipt.goal}</div>}
      {receipt.understood && (
        <div className="queue-receipt-understood">{receipt.understood}</div>
      )}

      {items.length > 0 && (
        <ul className="queue-receipt-items">
          {items.map((it, idx) => (
            <li key={`${receipt.receipt_key}-${idx}`} className="queue-receipt-item">
              <span className={`status-dot-sm tone-${it.status.toLowerCase()}`} />
              <span className="queue-receipt-item-title">{it.title}</span>
              <span className={`queue-receipt-item-status tone-${it.status.toLowerCase()}`}>
                {formatStatusLabel(it.status)}
              </span>
            </li>
          ))}
        </ul>
      )}

      {receipt.next_step && (
        <div className="queue-receipt-foot">
          <span className="mono-label">Next:</span>
          <span className="queue-receipt-next">{receipt.next_step}</span>
        </div>
      )}
    </div>
  );
});

QueueReceiptCard.displayName = "QueueReceiptCard";
