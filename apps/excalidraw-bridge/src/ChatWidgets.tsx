import React, { useEffect, useState } from "react";
import type {
  ChatWidget,
  GoalDispatchNoticeWidget,
  GoalDispatchStatus,
  ProjectQueueReceiptWidget,
  QuestionAnswer,
  QuestionOption,
  QuestionPromptSource,
  QuestionPromptStatus,
  QuestionPromptWidget,
  QueueReceiptItem,
  QueueReceiptStatus,
  StructuredQuestion,
} from "./types";

const ALLOWED_QUESTION_STATUSES: ReadonlySet<QuestionPromptStatus> = new Set([
  "pending",
  "answered",
  "answered_by_pm",
  "dismissed",
  "expired",
]);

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
    if (obj.kind === "question_prompt") {
      const parsed = parseQuestionPromptObject(obj);
      if (parsed) valid.push(parsed);
      continue;
    }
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

    const parseStringList = (val: unknown): string[] | undefined => {
      if (!Array.isArray(val)) return undefined;
      const list = val.filter((v): v is string => isNonEmptyString(v)).map((v) => v.trim());
      return list.length > 0 ? list : undefined;
    };
    const parseCount = (val: unknown): number | undefined =>
      typeof val === "number" && Number.isFinite(val) && val >= 0 ? Math.floor(val) : undefined;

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
      work_item_ids: parseStringList(obj.work_item_ids),
      active_work_item_id: isNonEmptyString(obj.active_work_item_id)
        ? obj.active_work_item_id.trim()
        : null,
      executing_node: isNonEmptyString(obj.executing_node) ? obj.executing_node.trim() : null,
      project_remaining_active: parseCount(obj.project_remaining_active),
      project_remaining_queued: parseCount(obj.project_remaining_queued),
      cluster_remaining_active: parseCount(obj.cluster_remaining_active),
      cluster_remaining_queued: parseCount(obj.cluster_remaining_queued),
      cluster_active_projects: parseStringList(obj.cluster_active_projects),
      warnings: parseStringList(obj.warnings),
      dependency_issues: parseStringList(obj.dependency_issues),
      technical_caveats: parseStringList(obj.technical_caveats),
      files_modified: parseStringList(obj.files_modified),
      verification_evidence: parseStringList(obj.verification_evidence),
      artifact_paths: parseStringList(obj.artifact_paths),
    });
  }
  return valid;
}

export function parseQuestionPromptObject(raw: unknown): QuestionPromptWidget | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  if (!isNonEmptyString(obj.prompt_id) || !isNonEmptyString(obj.title)) {
    return null;
  }
  const rawQuestions = Array.isArray(obj.questions) ? obj.questions : [];
  const questions: StructuredQuestion[] = [];
  for (let i = 0; i < rawQuestions.length; i += 1) {
    const rq = rawQuestions[i];
    if (!rq || typeof rq !== "object") continue;
    const qObj = rq as Record<string, unknown>;
    if (!isNonEmptyString(qObj.question)) continue;
    const rawOpts = Array.isArray(qObj.options) ? qObj.options : [];
    const options: QuestionOption[] = [];
    for (const ro of rawOpts) {
      if (!ro || typeof ro !== "object") continue;
      const oObj = ro as Record<string, unknown>;
      if (!isNonEmptyString(oObj.label)) continue;
      options.push({
        label: oObj.label.trim(),
        description: isNonEmptyString(oObj.description) ? oObj.description.trim() : null,
        recommended: Boolean(oObj.recommended),
      });
    }
    questions.push({
      id: isNonEmptyString(qObj.id) ? qObj.id.trim() : `q${i + 1}`,
      header: isNonEmptyString(qObj.header) ? qObj.header.trim() : null,
      question: qObj.question.trim(),
      options,
      multi_select: Boolean(qObj.multi_select),
      allow_other: qObj.allow_other === undefined ? true : Boolean(qObj.allow_other),
      is_secret: Boolean(qObj.is_secret),
    });
  }
  if (questions.length === 0) return null;

  const rawAnswers = Array.isArray(obj.answers) ? obj.answers : [];
  const answers: QuestionAnswer[] = [];
  for (const ra of rawAnswers) {
    if (!ra || typeof ra !== "object") continue;
    const aObj = ra as Record<string, unknown>;
    if (!isNonEmptyString(aObj.question_id)) continue;
    const selected = Array.isArray(aObj.selected)
      ? aObj.selected.filter((v): v is string => isNonEmptyString(v)).map((v) => v.trim())
      : [];
    const other_text = isNonEmptyString(aObj.other_text) ? aObj.other_text.trim() : null;
    answers.push({ question_id: aObj.question_id.trim(), selected, other_text });
  }

  const rawStatus = isNonEmptyString(obj.status) ? obj.status.trim() : "pending";
  const status: QuestionPromptStatus = ALLOWED_QUESTION_STATUSES.has(
    rawStatus as QuestionPromptStatus
  )
    ? (rawStatus as QuestionPromptStatus)
    : "pending";
  const source: QuestionPromptSource =
    obj.source === "builder_harness" ? "builder_harness" : "anvil_agent";

  return {
    kind: "question_prompt",
    prompt_id: obj.prompt_id.trim(),
    source,
    title: obj.title.trim(),
    summary: isNonEmptyString(obj.summary) ? obj.summary.trim() : null,
    project_id: isNonEmptyString(obj.project_id) ? obj.project_id.trim() : null,
    harness: isNonEmptyString(obj.harness) ? obj.harness.trim() : null,
    worker_id: isNonEmptyString(obj.worker_id) ? obj.worker_id.trim() : null,
    thread_id: isNonEmptyString(obj.thread_id) ? obj.thread_id.trim() : null,
    destination: isNonEmptyString(obj.destination) ? obj.destination.trim() : null,
    questions,
    status,
    answers,
    resolved_by: isNonEmptyString(obj.resolved_by) ? obj.resolved_by.trim() : null,
    created_at: isNonEmptyString(obj.created_at) ? obj.created_at.trim() : "",
    resolved_at: isNonEmptyString(obj.resolved_at) ? obj.resolved_at.trim() : null,
  };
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
  onOpenWorkItem?: (projectId: string, workItemId: string) => void;
}

/**
 * Strictly read-only, inert outbound receipt card tied to an app-verified ProjectStack.
 * Never submits input, triggers scheduling, or executes model-supplied UI.
 */
const ProjectQueueReceiptCard: React.FC<ReceiptCardProps> = React.memo(
  ({ receipt, onOpenWorkItem }) => {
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
          {receipt.executing_node && (
            <span
              className="queue-receipt-node-badge"
              style={{
                marginLeft: 6,
                fontSize: "0.72rem",
                padding: "1px 6px",
                borderRadius: 999,
                background: "rgba(56, 189, 248, 0.14)",
                color: "#38bdf8",
                fontWeight: 500,
              }}
              title={`Executing node: ${receipt.executing_node}`}
            >
              @ {receipt.executing_node}
            </span>
          )}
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

      {((receipt.warnings && receipt.warnings.length > 0) ||
        (receipt.dependency_issues && receipt.dependency_issues.length > 0) ||
        (receipt.technical_caveats && receipt.technical_caveats.length > 0)) && (
        <div
          className="queue-receipt-advisories"
          style={{
            marginTop: 8,
            padding: "6px 8px",
            borderRadius: 6,
            background: "rgba(245, 158, 11, 0.1)",
            border: "1px solid rgba(245, 158, 11, 0.28)",
            fontSize: "0.78rem",
            display: "flex",
            flexDirection: "column",
            gap: 4,
          }}
        >
          {receipt.warnings?.map((w, i) => (
            <div key={`warn-${i}`}>
              <strong>Warning:</strong> {w}
            </div>
          ))}
          {receipt.dependency_issues?.map((d, i) => (
            <div key={`dep-${i}`}>
              <strong>Dependency:</strong> {d}
            </div>
          ))}
          {receipt.technical_caveats?.map((c, i) => (
            <div key={`cav-${i}`} style={{ whiteSpace: "pre-wrap" }}>
              <strong>Caveat:</strong> {c}
            </div>
          ))}
        </div>
      )}

      {((receipt.verification_evidence && receipt.verification_evidence.length > 0) ||
        (receipt.files_modified && receipt.files_modified.length > 0) ||
        (receipt.artifact_paths && receipt.artifact_paths.length > 0)) && (
        <details
          className="queue-receipt-evidence"
          style={{ marginTop: 8, fontSize: "0.76rem", opacity: 0.92 }}
        >
          <summary style={{ cursor: "pointer", fontWeight: 500 }}>
            Evidence &amp; Artifacts (
            {(receipt.verification_evidence?.length ?? 0) +
              (receipt.files_modified?.length ?? 0) +
              (receipt.artifact_paths?.length ?? 0)}
            )
          </summary>
          <div style={{ marginTop: 4, display: "flex", flexDirection: "column", gap: 3 }}>
            {receipt.verification_evidence?.map((ev, i) => (
              <div key={`ev-${i}`}>• {ev}</div>
            ))}
            {receipt.files_modified && receipt.files_modified.length > 0 && (
              <div>
                <strong>Files:</strong> <code>{receipt.files_modified.join(", ")}</code>
              </div>
            )}
            {receipt.artifact_paths?.map((ap, i) => (
              <div key={`art-${i}`}>
                <strong>Artifact:</strong> <code>{ap}</code>
              </div>
            ))}
          </div>
        </details>
      )}

      {((receipt.cluster_remaining_active ?? 0) > 0 ||
        (receipt.cluster_remaining_queued ?? 0) > 0) && (
        <div
          className="queue-receipt-cluster-scope"
          style={{ marginTop: 6, fontSize: "0.75rem", opacity: 0.85 }}
        >
          Other cluster work still open: {receipt.cluster_remaining_active ?? 0} active,{" "}
          {receipt.cluster_remaining_queued ?? 0} queued
          {receipt.cluster_active_projects && receipt.cluster_active_projects.length > 0
            ? ` (${receipt.cluster_active_projects.join(", ")})`
            : ""}
          .
        </div>
      )}

      <div className="queue-receipt-foot">
        <span className="queue-receipt-next">
          {receipt.status === "completed" ? "Status" : "Next"}: {receipt.next_step}
        </span>
        {onOpenWorkItem &&
          (receipt.active_work_item_id || (receipt.work_item_ids && receipt.work_item_ids.length > 0)) && (
            <span style={{ display: "inline-flex", gap: 4, flexWrap: "wrap", marginLeft: "auto" }}>
              {Array.from(
                new Set([
                  ...(receipt.active_work_item_id ? [receipt.active_work_item_id] : []),
                  ...(receipt.work_item_ids ?? []),
                ])
              )
                .slice(0, 3)
                .map((wid) => (
                  <button
                    key={wid}
                    type="button"
                    className="btn-link-chip"
                    onClick={() => onOpenWorkItem(receipt.project_id, wid)}
                  >
                    Inspect {wid} →
                  </button>
                ))}
            </span>
          )}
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

interface QuestionPromptCardProps {
  prompt: QuestionPromptWidget;
  livePrompt?: QuestionPromptWidget;
  onAnswer?: (promptId: string, answers: QuestionAnswer[]) => Promise<void> | void;
  onDismiss?: (promptId: string, reason?: string) => Promise<void> | void;
}

function questionStatusLabel(status: QuestionPromptStatus): string {
  switch (status) {
    case "pending":
      return "Waiting for answer";
    case "answered":
      return "✓ Answered";
    case "answered_by_pm":
      return "✓ Answered by PM";
    case "dismissed":
      return "Dismissed";
    case "expired":
      return "Expired";
  }
}

function formatQuestionSourceLabel(prompt: QuestionPromptWidget): string {
  if (prompt.source === "builder_harness") {
    const h = prompt.harness ? prompt.harness.toUpperCase() : "BUILDER";
    return prompt.project_id ? `${h} · ${prompt.project_id}` : h;
  }
  return prompt.project_id ? `Anvil · ${prompt.project_id}` : "Anvil Question";
}

const QuestionPromptCard: React.FC<QuestionPromptCardProps> = React.memo(
  ({ prompt, livePrompt, onAnswer, onDismiss }) => {
    const active = livePrompt ?? prompt;
    const isPending = active.status === "pending";

    const [selections, setSelections] = useState<Record<string, string[]>>({});
    const [otherInputs, setOtherInputs] = useState<Record<string, string>>({});
    const [otherActive, setOtherActive] = useState<Record<string, boolean>>({});
    const [revealedSecrets, setRevealedSecrets] = useState<Record<string, boolean>>({});
    const [busyAction, setBusyAction] = useState<"submit" | "dismiss" | null>(null);
    const [submitError, setSubmitError] = useState<string | null>(null);

    const toggleOption = (q: StructuredQuestion, label: string) => {
      if (!isPending || busyAction !== null) return;
      setSubmitError(null);
      setSelections((prev) => {
        const cur = prev[q.id] ?? [];
        if (q.multi_select) {
          const exists = cur.includes(label);
          return {
            ...prev,
            [q.id]: exists ? cur.filter((v) => v !== label) : [...cur, label],
          };
        }
        return { ...prev, [q.id]: [label] };
      });
      if (!q.multi_select) {
        setOtherActive((prev) => ({ ...prev, [q.id]: false }));
      }
    };

    const activateOther = (q: StructuredQuestion) => {
      if (!isPending || busyAction !== null) return;
      setSubmitError(null);
      if (!q.multi_select) {
        setSelections((prev) => ({ ...prev, [q.id]: [] }));
        setOtherActive((prev) => ({ ...prev, [q.id]: true }));
      } else {
        setOtherActive((prev) => ({ ...prev, [q.id]: !prev[q.id] }));
      }
    };

    const buildAnswers = (): { answers: QuestionAnswer[]; missing: number } => {
      let missing = 0;
      const answers: QuestionAnswer[] = active.questions.map((q) => {
        const selected = selections[q.id] ?? [];
        const useOther =
          q.options.length === 0 || Boolean(otherActive[q.id]) || Boolean((otherInputs[q.id] ?? "").trim());
        const otherTrimmed = useOther ? (otherInputs[q.id] ?? "").trim() : "";
        if (selected.length === 0 && otherTrimmed.length === 0) {
          missing += 1;
        }
        return {
          question_id: q.id,
          selected,
          other_text: otherTrimmed.length > 0 ? otherTrimmed : null,
        };
      });
      return { answers, missing };
    };

    const { answers: draftAnswers, missing: missingCount } = buildAnswers();
    const canSubmit = isPending && missingCount === 0 && busyAction === null && Boolean(onAnswer);

    const handleSubmit = async (e: React.FormEvent) => {
      e.preventDefault();
      if (!onAnswer || !isPending || busyAction !== null) return;
      const { answers, missing } = buildAnswers();
      if (missing > 0) {
        setSubmitError(
          missing === 1
            ? "Select an option or enter a custom answer before submitting."
            : `Please answer all ${active.questions.length} questions before submitting.`
        );
        return;
      }
      setBusyAction("submit");
      setSubmitError(null);
      try {
        await onAnswer(active.prompt_id, answers);
      } catch (err) {
        setSubmitError(err instanceof Error ? err.message : String(err));
      } finally {
        setBusyAction(null);
      }
    };

    const handleDismiss = async () => {
      if (!onDismiss || !isPending || busyAction !== null) return;
      setBusyAction("dismiss");
      setSubmitError(null);
      try {
        await onDismiss(active.prompt_id, "Dismissed by user");
      } catch (err) {
        setSubmitError(err instanceof Error ? err.message : String(err));
      } finally {
        setBusyAction(null);
      }
    };

    const answersById = new Map<string, QuestionAnswer>();
    for (const ans of active.answers) {
      answersById.set(ans.question_id, ans);
    }

    return (
      <form
        className={`question-prompt-card status-${active.status} source-${active.source}`}
        data-prompt-id={active.prompt_id}
        onSubmit={handleSubmit}
      >
        <div className="question-prompt-head">
          <span className="question-prompt-source">
            <span className="question-prompt-dot" aria-hidden="true" />
            <span>{formatQuestionSourceLabel(active)}</span>
          </span>
          <span className={`question-prompt-badge status-${active.status}`}>
            {questionStatusLabel(active.status)}
          </span>
        </div>

        <div className="question-prompt-title">{active.title}</div>
        {active.summary && <div className="question-prompt-summary">{active.summary}</div>}

        <div className="question-prompt-list">
          {active.questions.map((q, qIdx) => {
            const chosen = selections[q.id] ?? [];
            const isOtherOn =
              q.options.length === 0 ||
              Boolean(otherActive[q.id]) ||
              (q.multi_select && Boolean((otherInputs[q.id] ?? "").trim()));
            const resolvedAns = answersById.get(q.id);
            const resolvedValues = resolvedAns
              ? [
                  ...resolvedAns.selected,
                  ...(resolvedAns.other_text ? [resolvedAns.other_text] : []),
                ]
              : [];

            return (
              <div key={q.id || `q-${qIdx}`} className="question-prompt-item">
                <div className="question-prompt-qhead">
                  {q.header && <span className="question-prompt-qtag">{q.header}</span>}
                  <span className="question-prompt-qtext">{q.question}</span>
                  {isPending && (
                    <span className="question-prompt-qhint">
                      {q.options.length === 0
                        ? q.is_secret
                          ? "Secret input"
                          : "Free response"
                        : q.multi_select
                          ? "Select all that apply"
                          : "Select one"}
                    </span>
                  )}
                </div>

                {isPending ? (
                  <div className="question-prompt-options">
                    {q.options.map((opt) => {
                      const isSelected = chosen.includes(opt.label);
                      return (
                        <button
                          key={opt.label}
                          type="button"
                          className={`question-option-btn${isSelected ? " selected" : ""}`}
                          disabled={busyAction !== null}
                          onClick={() => toggleOption(q, opt.label)}
                          aria-pressed={isSelected}
                        >
                          <span
                            className={`question-option-marker${q.multi_select ? " multi" : " single"}${isSelected ? " checked" : ""}`}
                            aria-hidden="true"
                          >
                            {isSelected ? (q.multi_select ? "✓" : "●") : ""}
                          </span>
                          <span className="question-option-body">
                            <span className="question-option-label-row">
                              <span className="question-option-label">{opt.label}</span>
                              {opt.recommended && (
                                <span className="question-option-rec">Recommended</span>
                              )}
                            </span>
                            {opt.description && (
                              <span className="question-option-desc">{opt.description}</span>
                            )}
                          </span>
                        </button>
                      );
                    })}

                    {(q.allow_other || q.options.length === 0) && (
                      <div className={`question-other-row${isOtherOn ? " active" : ""}`}>
                        {q.options.length > 0 && (
                          <button
                            type="button"
                            className={`question-option-btn other-toggle${isOtherOn ? " selected" : ""}`}
                            disabled={busyAction !== null}
                            onClick={() => activateOther(q)}
                            aria-pressed={isOtherOn}
                          >
                            <span
                              className={`question-option-marker${q.multi_select ? " multi" : " single"}${isOtherOn ? " checked" : ""}`}
                              aria-hidden="true"
                            >
                              {isOtherOn ? (q.multi_select ? "✓" : "●") : ""}
                            </span>
                            <span className="question-option-label">Other (custom answer)</span>
                          </button>
                        )}
                        {isOtherOn && (
                          <div className="question-other-input-wrap">
                            <input
                              type={q.is_secret && !revealedSecrets[q.id] ? "password" : "text"}
                              className="question-other-input"
                              placeholder={
                                q.is_secret
                                  ? "Enter secret value…"
                                  : q.options.length > 0
                                    ? "Type your custom answer…"
                                    : "Type your answer…"
                              }
                              value={otherInputs[q.id] ?? ""}
                              disabled={busyAction !== null}
                              onChange={(ev) => {
                                const val = ev.target.value;
                                setSubmitError(null);
                                setOtherInputs((prev) => ({ ...prev, [q.id]: val }));
                                if (!q.multi_select && val.length > 0) {
                                  setSelections((prev) => ({ ...prev, [q.id]: [] }));
                                  setOtherActive((prev) => ({ ...prev, [q.id]: true }));
                                }
                              }}
                            />
                            {q.is_secret && (
                              <button
                                type="button"
                                className="mini-btn"
                                onClick={() =>
                                  setRevealedSecrets((prev) => ({
                                    ...prev,
                                    [q.id]: !prev[q.id],
                                  }))
                                }
                              >
                                {revealedSecrets[q.id] ? "Hide" : "Show"}
                              </button>
                            )}
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                ) : (
                  <div className="question-prompt-resolved-ans">
                    {active.status === "dismissed" || active.status === "expired" ? (
                      <span className="question-resolved-muted">No answer submitted</span>
                    ) : resolvedValues.length > 0 ? (
                      resolvedValues.map((val, vIdx) => (
                        <span key={`${q.id}-ans-${vIdx}`} className="question-resolved-chip">
                          {q.is_secret ? "••••••" : val}
                        </span>
                      ))
                    ) : (
                      <span className="question-resolved-muted">Resolved</span>
                    )}
                  </div>
                )}
              </div>
            );
          })}
        </div>

        {submitError && <div className="question-prompt-error">{submitError}</div>}

        {isPending ? (
          <div className="question-prompt-actions">
            <button type="submit" className="question-submit-btn" disabled={!canSubmit}>
              {busyAction === "submit"
                ? "Submitting…"
                : active.source === "builder_harness"
                  ? "Send to builder"
                  : "Submit answer"}
            </button>
            {onDismiss && (
              <button
                type="button"
                className="question-dismiss-btn"
                disabled={busyAction !== null}
                onClick={() => void handleDismiss()}
              >
                {busyAction === "dismiss" ? "Dismissing…" : "Dismiss"}
              </button>
            )}
            {draftAnswers.some((a) => a.selected.length > 0 || a.other_text) &&
              missingCount > 0 && (
                <span className="question-prompt-remaining">
                  {missingCount} remaining
                </span>
              )}
          </div>
        ) : (
          active.resolved_by && (
            <div className="question-prompt-foot">
              Resolved by <strong>{active.resolved_by}</strong>
            </div>
          )
        )}
      </form>
    );
  }
);

QuestionPromptCard.displayName = "QuestionPromptCard";

interface ChatWidgetListProps {
  widgets: ChatWidget[];
  liveGoalDispatchStatuses?: Record<string, GoalDispatchStatus>;
  liveQuestionPrompts?: Record<string, QuestionPromptWidget>;
  onVetoGoalDispatch?: (dispatchId: string) => Promise<void> | void;
  onExecuteGoalDispatchNow?: (dispatchId: string) => Promise<void> | void;
  onAnswerQuestion?: (promptId: string, answers: QuestionAnswer[]) => Promise<void> | void;
  onDismissQuestion?: (promptId: string, reason?: string) => Promise<void> | void;
  onOpenWorkItem?: (projectId: string, workItemId: string) => void;
}

export const ChatWidgetList: React.FC<ChatWidgetListProps> = React.memo(
  ({
    widgets,
    liveGoalDispatchStatuses,
    liveQuestionPrompts,
    onVetoGoalDispatch,
    onExecuteGoalDispatchNow,
    onAnswerQuestion,
    onDismissQuestion,
    onOpenWorkItem,
  }) => {
    if (widgets.length === 0) return null;
    return (
      <div className="chat-widget-list">
        {widgets.map((w) => {
          switch (w.kind) {
            case "project_queue_receipt":
              return (
                <ProjectQueueReceiptCard
                  key={w.receipt_key}
                  receipt={w}
                  onOpenWorkItem={onOpenWorkItem}
                />
              );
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
            case "question_prompt":
              return (
                <QuestionPromptCard
                  key={w.prompt_id}
                  prompt={w}
                  livePrompt={liveQuestionPrompts?.[w.prompt_id]}
                  onAnswer={onAnswerQuestion}
                  onDismiss={onDismissQuestion}
                />
              );
          }
        })}
      </div>
    );
  }
);

ChatWidgetList.displayName = "ChatWidgetList";
