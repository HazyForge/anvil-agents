import React, { useMemo, useState } from "react";
import { bridgeApi } from "./client";
import type {
  ExecutionInboxDto,
  InboxActionDto,
  InboxCategory,
  InboxEntryDto,
  WorkspaceSyncResolution,
} from "./types";

interface ExecutionInboxViewProps {
  inbox: ExecutionInboxDto | null;
  loading: boolean;
  onRefresh: () => void;
  onFocusIsoNode: (nodeId: string) => void;
  onOpenWorkItem: (projectId: string, workItemId: string) => void;
  onInspectBuilding: (buildingId: string, initialTab?: "debug" | "context" | "intervene") => void;
  onOpenChat: () => void;
  onOpenBrowserHandoff: (sessionId?: string) => void;
  onOpenSyncConflicts: () => void;
  onOpenClusterReconcile: () => void;
  onNotify: (msg: string, isError?: boolean) => void;
}

const CATEGORY_META: Array<{ id: "all" | InboxCategory; label: string }> = [
  { id: "all", label: "All Attention" },
  { id: "question_awaiting_answer", label: "Questions" },
  { id: "blocked_agent", label: "Blocked Agents" },
  { id: "failed_task", label: "Failed Tasks" },
  { id: "conflicting_change", label: "Conflicts" },
  { id: "completed_awaiting_inspection", label: "Awaiting Inspection" },
  { id: "decision_awaiting_approval", label: "Decisions / Approvals" },
  { id: "agent_waiting_resources", label: "Waiting on Resources" },
];

function fmtTime(iso: string): string {
  try {
    return new Date(iso).toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
    });
  } catch {
    return iso;
  }
}

export const ExecutionInboxView: React.FC<ExecutionInboxViewProps> = ({
  inbox,
  loading,
  onRefresh,
  onFocusIsoNode,
  onOpenWorkItem,
  onInspectBuilding,
  onOpenChat,
  onOpenBrowserHandoff,
  onOpenSyncConflicts,
  onOpenClusterReconcile,
  onNotify,
}) => {
  const [filter, setFilter] = useState<"all" | InboxCategory>("all");
  const [busyEntryId, setBusyEntryId] = useState<string | null>(null);
  const [answerDrafts, setAnswerDrafts] = useState<Record<string, string>>({});
  const [reopenDrafts, setReopenDrafts] = useState<Record<string, string>>({});
  const [reopenOpenId, setReopenOpenId] = useState<string | null>(null);

  const filteredEntries = useMemo(() => {
    const entries = inbox?.entries ?? [];
    if (filter === "all") return entries;
    return entries.filter((e) => e.category === filter);
  }, [inbox, filter]);

  const executeAction = async (entry: InboxEntryDto, action: InboxActionDto) => {
    const p = action.payload ?? {};
    setBusyEntryId(entry.id);
    try {
      switch (action.kind) {
        case "answer_question": {
          const promptId = String(p.prompt_id ?? "");
          const destination = p.destination ? String(p.destination) : undefined;
          const draft = (answerDrafts[entry.id] ?? "").trim();
          const questionsRaw = Array.isArray((entry.metadata as Record<string, unknown>)?.questions)
            ? ((entry.metadata as Record<string, unknown>).questions as Array<{ id?: string }>)
            : [];
          const qId = questionsRaw[0]?.id ?? "q1";
          if (!draft) {
            onNotify("Type or pick an answer first.", true);
            return;
          }
          await bridgeApi.answerQuestion(
            promptId,
            [{ question_id: qId, selected: [], other_text: draft }],
            destination
          );
          setAnswerDrafts((prev) => ({ ...prev, [entry.id]: "" }));
          onNotify("Answer submitted.");
          break;
        }
        case "dismiss_question": {
          await bridgeApi.dismissQuestion(String(p.prompt_id ?? ""), "Dismissed from Execution Inbox");
          onNotify("Question dismissed.");
          break;
        }
        case "open_chat_reply": {
          onOpenChat();
          return;
        }
        case "resolve_pending_reply": {
          const dest = p.destination ? String(p.destination) : undefined;
          await bridgeApi.sendMessage(
            "Acknowledged and resolved from Execution Inbox.",
            "user",
            "studio",
            undefined,
            null,
            dest ?? null
          );
          onNotify("Reply sent to resolve pending prompt.");
          break;
        }
        case "open_browser_handoff": {
          onOpenBrowserHandoff(p.session_id ? String(p.session_id) : undefined);
          return;
        }
        case "complete_browser_handoff": {
          await bridgeApi.completeBrowserHandoff(
            String(p.session_id ?? ""),
            "Completed from Execution Inbox"
          );
          onNotify("Browser handoff marked complete.");
          break;
        }
        case "retry_message": {
          await bridgeApi.retryMessageProcessing(String(p.message_id ?? ""));
          onNotify("Retry requested.");
          break;
        }
        case "resolve_conflict": {
          await bridgeApi.resolveWorkspaceSyncConflict(
            String(p.conflict_id ?? ""),
            String(p.resolution ?? "keep_destination") as WorkspaceSyncResolution
          );
          onNotify("Workspace sync conflict resolved.");
          break;
        }
        case "open_conflicts_modal": {
          onOpenSyncConflicts();
          return;
        }
        case "reconcile_cluster": {
          onOpenClusterReconcile();
          return;
        }
        case "approve_goal_dispatch": {
          await bridgeApi.executeGoalDispatchNow(String(p.dispatch_id ?? ""));
          onNotify("Goal dispatch approved and running.");
          break;
        }
        case "veto_goal_dispatch": {
          await bridgeApi.vetoGoalDispatch(String(p.dispatch_id ?? ""), "Vetoed from Execution Inbox");
          onNotify("Goal dispatch vetoed.");
          break;
        }
        case "open_intervention": {
          const projId = String(p.project_id ?? entry.project_id ?? "");
          if (projId) {
            onInspectBuilding(`project:${projId}`, "intervene");
          }
          return;
        }
        case "trigger_feeder": {
          const projId = String(p.project_id ?? entry.project_id ?? "");
          if (projId) {
            await bridgeApi.triggerFeeder(projId, "Nudged from Execution Inbox");
            onNotify(`Nudged PM/feeder on ${projId}.`);
          }
          break;
        }
        case "unpause_builder": {
          const projId = String(p.project_id ?? entry.project_id ?? "");
          await bridgeApi.executeIntervention({
            action: "resume_agent",
            project_id: projId,
          });
          onNotify(`Resumed builder on ${projId}.`);
          break;
        }
        case "resume_checkpoint": {
          const res = await bridgeApi.resumeFromCheckpoint(String(p.checkpoint_id ?? ""), {});
          onNotify(res.result.message);
          break;
        }
        case "inspect_work": {
          const projId = String(p.project_id ?? entry.project_id ?? "");
          const wid = String(p.work_item_id ?? entry.work_item_id ?? "");
          if (projId && wid) {
            onOpenWorkItem(projId, wid);
          }
          return;
        }
        case "approve_work": {
          const projId = String(p.project_id ?? entry.project_id ?? "");
          const wid = String(p.work_item_id ?? entry.work_item_id ?? "");
          await bridgeApi.acknowledgeWorkReview(projId, wid, true, "Approved from Execution Inbox");
          onNotify(`Approved ${wid}.`);
          break;
        }
        case "reopen_work": {
          if (reopenOpenId !== entry.id) {
            setReopenOpenId(entry.id);
            return;
          }
          const projId = String(p.project_id ?? entry.project_id ?? "");
          const wid = String(p.work_item_id ?? entry.work_item_id ?? "");
          const reason =
            (reopenDrafts[entry.id] ?? "").trim() ||
            "Evidence did not satisfy original request";
          await bridgeApi.reopenWorkItem(projId, wid, reason);
          setReopenOpenId(null);
          setReopenDrafts((prev) => ({ ...prev, [entry.id]: "" }));
          onNotify(`Reopened ${wid}.`);
          break;
        }
        case "focus_iso_node": {
          const nodeId = String(p.node_id ?? entry.iso_node_id ?? "");
          if (nodeId) onFocusIsoNode(nodeId);
          return;
        }
        default: {
          if (entry.iso_node_id) {
            onFocusIsoNode(entry.iso_node_id);
          }
          return;
        }
      }
      onRefresh();
    } catch (err) {
      onNotify(
        `Action failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setBusyEntryId(null);
    }
  };

  return (
    <div className="wb-fullscreen-view">
      <header className="wb-view-header">
        <div>
          <h2>Execution Inbox</h2>
          <p className="wb-muted">
            Everything across the factory requiring your decision, answer, unblock, or review.
          </p>
        </div>
        <div className="wb-header-stats">
          <span className="wb-pill-muted">{inbox?.total_count ?? 0} total</span>
          {(inbox?.critical_count ?? 0) > 0 && (
            <span className="wb-pill-danger">{inbox!.critical_count} critical</span>
          )}
          <button
            type="button"
            className="btn-secondary-sm"
            onClick={onRefresh}
            disabled={loading}
          >
            {loading ? "Refreshing…" : "↻ Refresh"}
          </button>
        </div>
      </header>

      <div className="wb-filter-bar">
        {CATEGORY_META.map((cat) => {
          const count =
            cat.id === "all"
              ? inbox?.total_count ?? 0
              : inbox?.counts_by_category?.[cat.id] ?? 0;
          return (
            <button
              key={cat.id}
              type="button"
              className={`wb-filter-pill ${filter === cat.id ? "active" : ""}`}
              onClick={() => setFilter(cat.id)}
            >
              <span>{cat.label}</span>
              <span className="wb-pill-count">{count}</span>
            </button>
          );
        })}
      </div>

      <div className="wb-view-scroll">
        {filteredEntries.length === 0 ? (
          <div className="wb-empty-hero">
            <h3>Inbox zero</h3>
            <p className="wb-muted">
              No items currently require attention in this category.
            </p>
          </div>
        ) : (
          <div className="wb-inbox-grid">
            {filteredEntries.map((entry) => {
              const busy = busyEntryId === entry.id;
              const isQuestion = entry.category === "question_awaiting_answer" &&
                entry.actions.some((a) => a.kind === "answer_question");
              const choices: string[] = (() => {
                const md = entry.metadata as Record<string, unknown>;
                if (Array.isArray(md?.choices)) {
                  return md.choices.map(String);
                }
                if (Array.isArray(md?.questions)) {
                  const first = md.questions[0] as { options?: Array<{ label?: string }> } | undefined;
                  if (Array.isArray(first?.options)) {
                    return first.options.map((o) => o.label ?? "").filter(Boolean);
                  }
                }
                return [];
              })();

              return (
                <article
                  key={entry.id}
                  className={`wb-inbox-card sev-${entry.severity}`}
                >
                  <div className="wb-inbox-card-head">
                    <div className="wb-chip-wrap">
                      <span className={`wb-sev-badge sev-${entry.severity}`}>
                        {entry.severity}
                      </span>
                      <span className="wb-pill-muted">
                        {entry.category.replace(/_/g, " ")}
                      </span>
                      {entry.project_id && (
                        <span className="wb-pill-blue">{entry.project_id}</span>
                      )}
                    </div>
                    <span className="wb-meta-xs">{fmtTime(entry.created_at)}</span>
                  </div>

                  <h3 className="wb-inbox-title">{entry.title}</h3>
                  <p className="wb-inbox-summary">{entry.summary}</p>
                  {entry.detail && <div className="wb-meta-xs">{entry.detail}</div>}

                  {isQuestion && (
                    <div className="wb-inline-reply-box">
                      {choices.length > 0 && (
                        <div className="wb-chip-wrap">
                          {choices.map((ch) => (
                            <button
                              key={ch}
                              type="button"
                              className="btn-link-chip"
                              onClick={() =>
                                setAnswerDrafts((prev) => ({ ...prev, [entry.id]: ch }))
                              }
                            >
                              {ch}
                            </button>
                          ))}
                        </div>
                      )}
                      <input
                        type="text"
                        className="wb-input"
                        value={answerDrafts[entry.id] ?? ""}
                        onChange={(e) =>
                          setAnswerDrafts((prev) => ({
                            ...prev,
                            [entry.id]: e.target.value,
                          }))
                        }
                        placeholder="Type your answer directly..."
                      />
                    </div>
                  )}

                  {reopenOpenId === entry.id && (
                    <div className="wb-inline-reply-box">
                      <input
                        type="text"
                        className="wb-input"
                        value={reopenDrafts[entry.id] ?? ""}
                        onChange={(e) =>
                          setReopenDrafts((prev) => ({
                            ...prev,
                            [entry.id]: e.target.value,
                          }))
                        }
                        placeholder="Why is this work being reopened?"
                      />
                    </div>
                  )}

                  <div className="wb-inbox-actions">
                    {entry.actions.map((act, idx) => (
                      <button
                        key={`${act.kind}-${idx}`}
                        type="button"
                        disabled={busy}
                        className={
                          act.style === "primary"
                            ? "btn-primary-sm"
                            : act.style === "danger"
                              ? "btn-danger-sm"
                              : "btn-secondary-sm"
                        }
                        onClick={() => void executeAction(entry, act)}
                      >
                        {act.kind === "reopen_work" && reopenOpenId === entry.id
                          ? "Confirm Reopen"
                          : act.label}
                      </button>
                    ))}
                    {entry.iso_node_id && (
                      <button
                        type="button"
                        className="btn-ghost-xs"
                        onClick={() => onFocusIsoNode(entry.iso_node_id!)}
                      >
                        Show in Factory
                      </button>
                    )}
                  </div>
                </article>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
};
