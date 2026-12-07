import React from "react";
import type { MobileQueueReceipt } from "../types";

interface QueueReceiptCardProps {
  receipt: MobileQueueReceipt;
}

/** 1:1 visual equivalent of `QueueReceiptCardView.swift`. */
export const QueueReceiptCard: React.FC<QueueReceiptCardProps> = ({ receipt }) => {
  const statusDisplay =
    receipt.status === "in_progress"
      ? "In progress"
      : receipt.status === "waiting_to_start"
      ? "Waiting"
      : receipt.status === "updated"
      ? "Updated"
      : "Queued";

  return (
    <div className={`ios-receipt status-${receipt.status}`}>
      <div className="ios-receipt-head">
        <span className="ios-receipt-proj">
          <span className={`ios-dot status-${receipt.status}`} />
          {receipt.project_name || receipt.project_id}
        </span>
        <span className={`ios-receipt-badge status-${receipt.status}`}>{statusDisplay}</span>
      </div>

      <div className="ios-receipt-goal">{receipt.goal}</div>
      {receipt.understood && <div className="ios-receipt-understood">{receipt.understood}</div>}

      {receipt.items.length >= 2 && (
        <div className="ios-receipt-board">
          {receipt.items.map((item, idx) => (
            <div key={`${item.title}-${idx}`} className="ios-receipt-row">
              <span>{item.title}</span>
              <span className="ios-receipt-row-status">{item.status.replace(/_/g, " ")}</span>
            </div>
          ))}
        </div>
      )}

      {receipt.next_step && <div className="ios-receipt-next">Next: {receipt.next_step}</div>}
    </div>
  );
};
