import React, { useEffect, useState } from "react";
import type {
  ChatWidget,
  GoalDispatchNoticeWidget,
  GoalDispatchStatus,
  ProjectQueueReceiptWidget,
  QueueReceiptItem,
  QueueReceiptStatus,
} from "./types";

const ALLOWED_STATUSES: ReadonlySet<QueueReceiptStatus> = new Set([
  "queued",
  "in_progress",
  "updated",
  "waiting_to_start",
  "completed",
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
    if (obj.kind === "goal_dispatch_notice") {
      if (
        !isNonEmptyString(obj.dispatch_id) ||
        !isNonEmptyString(obj.goal_id) ||
        !isNonEmptyString(obj.goal_title) ||
        !isNonEmptyString(obj.project_id) ||
        !isNonEmptyString(obj.title) ||
        !isNonEmptyString(obj.provider) ||
        !isNonEmptyString(obj.required_harness)
      ) {
        continue;
      }
      valid.push({
        kind: "goal_dispatch_notice",
        dispatch_id: obj.dispatch_id.trim(),
        goal_id: obj.goal_id.trim(),
        goal_title: obj.goal_title.trim(),
        project_id: obj.project_id.trim(),
        title: obj.title.trim(),
        provider: obj.provider.trim(),
        required_harness: obj.required_harness.trim(),
        required_model: isNonEmptyString(obj.required_model) ? obj.required_model.trim() : null,
        rationale: isNonEmptyString(obj.rationale) ? obj.rationale.trim() : "",
        status: (isNonEmptyString(obj.status) ? obj.status.trim() : "pending_veto") as GoalDispatchStatus,
        execute_at: isNonEmptyString(obj.execute_at) ? obj.execute_at.trim() : null,
        remaining_percent_label: isNonEmptyString(obj.remaining_percent_label)
          ? obj.remaining_percent_label.trim()
          : null,
        reset_countdown_label: isNonEmptyString(obj.reset_countdown_label)
          ? obj.reset_countdown_label.trim()
          : null,
      });
      continue;
    }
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
    case "completed":
      return "✓ Completed";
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
    case "completed":
      return "Completed";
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

      {(boardItems.length >= 2 || (boardItems.length >= 1 && receipt.status === "completed")) && (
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
        <span className="queue-receipt-next">
          {receipt.status === "completed" ? "Status" : "Next"}: {receipt.next_step}
        </span>
        {receipt.supersedes_key && (
          <span className="queue-receipt-supersedes">
            {receipt.status === "completed" ? "Completed earlier goal" : "Updates earlier goal"}
          </span>
        )}
      </div>
    </div>
  );
});

ProjectQueueReceiptCard.displayName = "ProjectQueueReceiptCard";

interface GoalDispatchCardProps {
  notice: GoalDispatchNoticeWidget;
  liveStatus?: GoalDispatchStatus;
  onVeto?: (dispatchId: string) => Promise<void> | void;
  onRunNow?: (dispatchId: string) => Promise<void> | void;
}

function goalDispatchStatusLabel(status: GoalDispatchStatus, countdownText: string): string {
  switch (status) {
    case "pending_veto":
      return countdownText ? `Starts in ${countdownText}` : "Pending veto";
    case "awaiting_approval":
      return "Awaiting approval";
    case "dispatched":
      return "Dispatched";
    case "completed":
      return "✓ Completed";
    case "vetoed":
      return "Stopped / Vetoed";
    case "failed":
      return "Failed";
    case "skipped":
      return "Skipped";
    default:
      return status;
  }
}

const GoalDispatchNoticeCard: React.FC<GoalDispatchCardProps> = React.memo(
  ({ notice, liveStatus, onVeto, onRunNow }) => {
    const [nowMs, setNowMs] = useState(() => Date.now());
    const [busyAction, setBusyAction] = useState<"veto" | "run" | null>(null);
    const [localStatus, setLocalStatus] = useState<GoalDispatchStatus>(notice.status);

    useEffect(() => {
      setLocalStatus(notice.status);
    }, [notice.status]);

    const effectiveStatus: GoalDispatchStatus = liveStatus ?? localStatus;
    const execMs = notice.execute_at ? Date.parse(notice.execute_at) : NaN;
    const isPendingVeto = effectiveStatus === "pending_veto" && Number.isFinite(execMs);
    const remainingSec = isPendingVeto ? Math.max(0, Math.ceil((execMs - nowMs) / 1000)) : 0;

    useEffect(() => {
      if (!isPendingVeto || remainingSec <= 0) return;
      const timer = window.setInterval(() => setNowMs(Date.now()), 1000);
      return () => window.clearInterval(timer);
    }, [isPendingVeto, remainingSec]);

    const countdownText =
      remainingSec > 0
        ? `${Math.floor(remainingSec / 60)}:${String(remainingSec % 60).padStart(2, "0")}`
        : isPendingVeto
        ? "dispatching…"
        : "";

    const canAct =
      (effectiveStatus === "pending_veto" && remainingSec > 0) ||
      effectiveStatus === "awaiting_approval";
    const isCompleted = effectiveStatus === "completed";
    const isDispatched = effectiveStatus === "dispatched";
    const isFailed = effectiveStatus === "failed";
    const badgeBg = canAct
      ? "#fef3c7"
      : isCompleted
      ? "#dcfce7"
      : isDispatched
      ? "#e0f2fe"
      : isFailed
      ? "#fee2e2"
      : "#f1f5f9";
    const badgeColor = canAct
      ? "#92400e"
      : isCompleted
      ? "#166534"
      : isDispatched
      ? "#075985"
      : isFailed
      ? "#991b1b"
      : "#475569";
    const badgeBorder = canAct
      ? "#f59e0b"
      : isCompleted
      ? "#22c55e"
      : isDispatched
      ? "#38bdf8"
      : isFailed
      ? "#ef4444"
      : "#cbd5e1";

    return (
      <div
        className="queue-receipt-card"
        style={{
          borderColor: canAct ? "#d97706" : badgeBorder,
          background: canAct ? "rgba(254, 243, 199, 0.55)" : undefined,
        }}
        role="status"
      >
        <div className="queue-receipt-head">
          <span className="queue-receipt-project">
            <span
              className="queue-receipt-dot"
              style={{ background: canAct ? "#d97706" : badgeColor }}
              aria-hidden="true"
            />
            <span>Goal Director · {notice.goal_title}</span>
          </span>
          <span
            className="queue-receipt-badge"
            style={{
              background: badgeBg,
              color: badgeColor,
              borderColor: badgeBorder,
            }}
          >
            {goalDispatchStatusLabel(effectiveStatus, countdownText)}
          </span>
        </div>
        <div className="queue-receipt-goal">
          {notice.title} → <code>{notice.project_id}</code>
        </div>
        {notice.rationale && <div className="queue-receipt-understood">{notice.rationale}</div>}
        <div className="queue-receipt-foot" style={{ flexWrap: "wrap", gap: 8 }}>
          <span className="queue-receipt-next">
            {notice.provider} · <code>{notice.required_harness}</code>
            {notice.remaining_percent_label ? ` · ${notice.remaining_percent_label}` : ""}
            {notice.reset_countdown_label ? ` · resets in ${notice.reset_countdown_label}` : ""}
          </span>
          {canAct && (onVeto || onRunNow) && (
            <span style={{ display: "inline-flex", gap: 6, marginLeft: "auto" }}>
              {onVeto && (
                <button
                  type="button"
                  className="mini-btn"
                  disabled={busyAction !== null}
                  style={{ borderColor: "#dc2626", color: "#b91c1c" }}
                  onClick={async () => {
                    setBusyAction("veto");
                    try {
                      await onVeto(notice.dispatch_id);
                      setLocalStatus("vetoed");
                    } finally {
                      setBusyAction(null);
                    }
                  }}
                >
                  {busyAction === "veto" ? "Stopping…" : "Stop / Veto"}
                </button>
              )}
              {onRunNow && (
                <button
                  type="button"
                  className="mini-btn"
                  disabled={busyAction !== null}
                  style={{ borderColor: "#059669", color: "#047857" }}
                  onClick={async () => {
                    setBusyAction("run");
                    try {
                      await onRunNow(notice.dispatch_id);
                      setLocalStatus("dispatched");
                    } finally {
                      setBusyAction(null);
                    }
                  }}
                >
                  {busyAction === "run" ? "Starting…" : "Run Now"}
                </button>
              )}
            </span>
          )}
        </div>
      </div>
    );
  }
);

GoalDispatchNoticeCard.displayName = "GoalDispatchNoticeCard";

interface ChatWidgetListProps {
  widgets: ChatWidget[];
  liveGoalDispatchStatuses?: Record<string, GoalDispatchStatus>;
  onVetoGoalDispatch?: (dispatchId: string) => Promise<void> | void;
  onExecuteGoalDispatchNow?: (dispatchId: string) => Promise<void> | void;
}

export const ChatWidgetList: React.FC<ChatWidgetListProps> = React.memo(
  ({ widgets, liveGoalDispatchStatuses, onVetoGoalDispatch, onExecuteGoalDispatchNow }) => {
    if (widgets.length === 0) return null;
    return (
      <div className="chat-widget-list">
        {widgets.map((w) => {
          switch (w.kind) {
            case "project_queue_receipt":
              return <ProjectQueueReceiptCard key={w.receipt_key} receipt={w} />;
            case "goal_dispatch_notice":
              return (
                <GoalDispatchNoticeCard
                  key={w.dispatch_id}
                  notice={w}
                  liveStatus={liveGoalDispatchStatuses?.[w.dispatch_id]}
                  onVeto={onVetoGoalDispatch}
                  onRunNow={onExecuteGoalDispatchNow}
                />
              );
          }
        })}
      </div>
    );
  }
);

ChatWidgetList.displayName = "ChatWidgetList";
