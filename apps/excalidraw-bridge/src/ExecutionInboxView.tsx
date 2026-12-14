import React, { useMemo, useState } from "react";
import { bridgeApi } from "./client";
import type {
  ExecutionInboxDto,
  InboxActionDto,
  InboxCategory,
  InboxEntryDto,
  ReconciliationStrategy,
  ReplyContextDto,
  WorkspaceSyncResolution,
} from "./types";

interface StructuredInboxQuestion {
  id: string;
  header?: string;
  question?: string;
  options?: Array<{ id?: string; label?: string; description?: string }>;
  allow_multiple?: boolean;
  is_secret?: boolean;
}

interface QuestionDraftAnswer {
  selected: string[];
  other_text: string;
}

interface ExecutionInboxViewProps {
  inbox: ExecutionInboxDto | null;
  loading: boolean;
  onRefresh: () => void;
  onFocusIsoNode: (nodeId: string) => void;
  onOpenWorkItem: (projectId: string, workItemId: string) => void;
  onInspectBuilding: (buildingId: string, initialTab?: "debug" | "context" | "intervene") => void;
  onOpenChat: (destination?: string, replyContext?: ReplyContextDto | null) => void;
  onOpenResources?: () => void;
  onOpenBrowserHandoff: (sessionId?: string) => void;
  onOpenSyncConflicts: () => void;
  onOpenClusterReconcile: (strategy?: ReconciliationStrategy) => void;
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
  onOpenResources,
  onOpenBrowserHandoff,
  onOpenSyncConflicts,
  onOpenClusterReconcile,
  onNotify,
}) => {
  const [filter, setFilter] = useState<"all" | InboxCategory>("all");
  const [busyEntryId, setBusyEntryId] = useState<string | null>(null);
  const [questionDrafts, setQuestionDrafts] = useState<
    Record<string, Record<string, QuestionDraftAnswer>>
  >({});
  const [reopenDrafts, setReopenDrafts] = useState<Record<string, string>>({});
  const [reopenOpenId, setReopenOpenId] = useState<string | null>(null);
  const [pendingReplyDrafts, setPendingReplyDrafts] = useState<Record<string, string>>({});

  const buildPendingReplyContext = (entry: InboxEntryDto, payload?: Record<string, unknown>): ReplyContextDto => {
    const md = (entry.metadata ?? {}) as Record<string, unknown>;
    const messageId =
      (payload?.message_id ? String(payload.message_id) : "") ||
      (md.message_id ? String(md.message_id) : "");
    const projectId =
      (payload?.project_id ? String(payload.project_id) : "") ||
      (md.project_id ? String(md.project_id) : "") ||
      entry.project_id ||
      "";
    const title =
      (payload?.question_title ? String(payload.question_title) : "") ||
      (md.title ? String(md.title) : "") ||
      entry.title;
    const preview =
      (payload?.question_preview ? String(payload.question_preview) : "") ||
      (md.question ? String(md.question) : "") ||
      entry.summary;
    return {
      reply_to_message_id: messageId || null,
      project_id: projectId || null,
      question_title: title || null,
      question_preview: preview ? preview.slice(0, 180) : null,
    };
  };

  const submitPendingInlineReply = async (entry: InboxEntryDto, answerText: string) => {
    const trimmed = answerText.trim();
    if (!trimmed) return;
    const md = (entry.metadata ?? {}) as Record<string, unknown>;
    const destination = md.destination ? String(md.destination) : undefined;
    const messageId = md.message_id ? String(md.message_id) : "";
    const replyContext = buildPendingReplyContext(entry);
    setBusyEntryId(entry.id);
    try {
      await bridgeApi.sendMessage(
        trimmed,
        "user",
        "studio",
        undefined,
        undefined,
        destination,
        undefined,
        replyContext
      );
      if (messageId) {
        await bridgeApi.resolvePendingReply(messageId).catch(() => {});
      }
      setPendingReplyDrafts((prev) => {
        const next = { ...prev };
        delete next[entry.id];
        return next;
      });
      onNotify("Reply sent with routing metadata.");
      onRefresh();
    } catch (err) {
      onNotify(
        `Reply failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setBusyEntryId(null);
    }
  };

  const parseEntryQuestions = (entry: InboxEntryDto): StructuredInboxQuestion[] => {
    const md = (entry.metadata ?? {}) as Record<string, unknown>;
    if (Array.isArray(md.questions) && md.questions.length > 0) {
      return md.questions.map((raw, idx) => {
        const q = (raw ?? {}) as Record<string, unknown>;
        return {
          id: typeof q.id === "string" && q.id.trim() ? q.id : `q${idx + 1}`,
          header: typeof q.header === "string" ? q.header : undefined,
          question: typeof q.question === "string" ? q.question : undefined,
          options: Array.isArray(q.options)
            ? (q.options as Array<{ id?: string; label?: string; description?: string }>)
            : [],
          allow_multiple: Boolean(q.allow_multiple),
          is_secret: Boolean(q.is_secret),
        };
      });
    }
    const choices = Array.isArray(md.choices) ? md.choices.map(String) : [];
    return [
      {
        id: "q1",
        options: choices.map((c) => ({ id: c, label: c })),
      },
    ];
  };

  const updateQuestionDraft = (
    entryId: string,
    qId: string,
    updater: (cur: QuestionDraftAnswer) => QuestionDraftAnswer
  ) => {
    setQuestionDrafts((prev) => {
      const entryMap = prev[entryId] ?? {};
      const cur = entryMap[qId] ?? { selected: [], other_text: "" };
      return {
        ...prev,
        [entryId]: {
          ...entryMap,
          [qId]: updater(cur),
        },
      };
    });
  };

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
          const questions = parseEntryQuestions(entry);
          const entryDraft = questionDrafts[entry.id] ?? {};
          const answers = questions.map((q) => {
            const d = entryDraft[q.id] ?? { selected: [], other_text: "" };
            const trimmed = d.other_text.trim();
            return {
              question_id: q.id,
              selected: d.selected,
              other_text: trimmed ? trimmed : undefined,
            };
          });
          const hasAnyAnswer = answers.some(
            (a) => a.selected.length > 0 || (a.other_text && a.other_text.length > 0)
          );
          if (!hasAnyAnswer) {
            onNotify("Type or pick an answer first.", true);
            return;
          }
          await bridgeApi.answerQuestion(promptId, answers, destination);
          setQuestionDrafts((prev) => {
            const next = { ...prev };
            delete next[entry.id];
            return next;
          });
          onNotify("Answer submitted.");
          break;
        }
        case "dismiss_question": {
          await bridgeApi.dismissQuestion(String(p.prompt_id ?? ""), "Dismissed from Execution Inbox");
          onNotify("Question dismissed.");
          break;
        }
        case "open_chat_reply": {
          const replyCtx = buildPendingReplyContext(entry, p);
          onOpenChat(
            p.destination ? String(p.destination) : undefined,
            replyCtx.reply_to_message_id || replyCtx.project_id ? replyCtx : null
          );
          return;
        }
        case "resolve_pending_reply": {
          const msgId = String(p.message_id ?? "");
          if (!msgId) {
            onNotify("Missing pending reply message ID.", true);
            return;
          }
          await bridgeApi.resolvePendingReply(msgId);
          onNotify("Pending reply resolved.");
          break;
        }
        case "open_resources_view": {
          if (onOpenResources) {
            onOpenResources();
          } else {
            onFocusIsoNode("cluster_mesh");
          }
          return;
        }
        case "reassign_machine": {
          const projId = String(p.project_id ?? entry.project_id ?? "");
          const targetWorker = String(p.target_worker_id ?? "");
          if (!projId || !targetWorker) {
            if (projId) {
              onInspectBuilding(`project:${projId}`, "intervene");
            }
            return;
          }
          const res = await bridgeApi.executeIntervention({
            action: "reassign_machine",
            project_id: projId,
            work_item_id: entry.work_item_id ?? undefined,
            target_worker_id: targetWorker,
            harness: p.harness ? String(p.harness) : undefined,
          });
          onNotify(res.intervention.ack_detail || `Reassigned ${projId} to ${targetWorker}.`);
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
          const rawStrategy = p.strategy ? String(p.strategy) : undefined;
          const strategy =
            rawStrategy === "acknowledge_local"
              ? ("acknowledge" as ReconciliationStrategy)
              : (rawStrategy as ReconciliationStrategy | undefined);
          onOpenClusterReconcile(strategy);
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
              const isPendingReply =
                !isQuestion && entry.actions.some((a) => a.kind === "open_chat_reply");
              const pendingChoices = isPendingReply && Array.isArray((entry.metadata as Record<string, unknown> | undefined)?.choices)
                ? ((entry.metadata as Record<string, unknown>).choices as unknown[]).map(String).filter(Boolean)
                : [];
              const parsedQuestions = isQuestion ? parseEntryQuestions(entry) : [];
              const entryDraft = questionDrafts[entry.id] ?? {};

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
                  {entry.detail && (
                    <div className="wb-meta-xs" style={{ overflowWrap: "anywhere" }}>
                      {entry.detail.replace(/https?:\/\/\S+/g, (raw) => {
                        try {
                          const u = new URL(raw);
                          const clean = `${u.origin}${u.pathname}`;
                          return clean.length > 96 ? `${clean.slice(0, 93)}…` : clean;
                        } catch {
                          return raw.length > 96 ? `${raw.slice(0, 93)}…` : raw;
                        }
                      })}
                    </div>
                  )}

                  {isQuestion && (
                    <div className="wb-inline-reply-box">
                      {parsedQuestions.map((q, qIdx) => {
                        const qDraft = entryDraft[q.id] ?? { selected: [], other_text: "" };
                        const opts = (q.options ?? []).filter((o) => o.label || o.id);
                        return (
                          <div
                            key={q.id}
                            style={{
                              display: "grid",
                              gap: 6,
                              paddingTop: qIdx > 0 ? 8 : 0,
                              borderTop: qIdx > 0 ? "1px solid #e2e8f0" : undefined,
                            }}
                          >
                            {(parsedQuestions.length > 1 || q.header || q.question) && (
                              <div className="wb-meta-xs" style={{ fontWeight: 600, color: "#0f172a" }}>
                                {q.header ? `${q.header}: ` : ""}
                                {q.question || `Question ${qIdx + 1}`}
                                {q.allow_multiple ? " (select multiple)" : ""}
                                {q.is_secret ? " (secret)" : ""}
                              </div>
                            )}
                            {opts.length > 0 && (
                              <div className="wb-chip-wrap">
                                {opts.map((opt) => {
                                  const optVal = opt.label || opt.id || "";
                                  const isPicked = qDraft.selected.includes(optVal);
                                  return (
                                    <button
                                      key={opt.id || optVal}
                                      type="button"
                                      className={isPicked ? "btn-primary-sm" : "btn-link-chip"}
                                      title={opt.description || optVal}
                                      onClick={() =>
                                        updateQuestionDraft(entry.id, q.id, (cur) => {
                                          if (q.allow_multiple) {
                                            const nextSel = cur.selected.includes(optVal)
                                              ? cur.selected.filter((x) => x !== optVal)
                                              : [...cur.selected, optVal];
                                            return { ...cur, selected: nextSel };
                                          }
                                          return {
                                            ...cur,
                                            selected: cur.selected.includes(optVal) ? [] : [optVal],
                                          };
                                        })
                                      }
                                    >
                                      {isPicked ? "✓ " : ""}
                                      {optVal}
                                    </button>
                                  );
                                })}
                              </div>
                            )}
                            <input
                              type={q.is_secret ? "password" : "text"}
                              className="wb-input"
                              autoComplete={q.is_secret ? "off" : undefined}
                              value={qDraft.other_text}
                              onChange={(e) =>
                                updateQuestionDraft(entry.id, q.id, (cur) => ({
                                  ...cur,
                                  other_text: e.target.value,
                                }))
                              }
                              placeholder={
                                q.is_secret
                                  ? "Enter secret value (masked)..."
                                  : opts.length > 0
                                    ? "Or type a custom answer..."
                                    : "Type your answer directly..."
                              }
                            />
                          </div>
                        );
                      })}
                    </div>
                  )}

                  {isPendingReply && (
                    <div className="wb-inline-reply-box">
                      {pendingChoices.length > 0 && (
                        <div className="wb-chip-wrap" style={{ marginBottom: 6 }}>
                          {pendingChoices.map((choice, cIdx) => (
                            <button
                              key={`${entry.id}-ch-${cIdx}`}
                              type="button"
                              disabled={busy}
                              className={cIdx === 0 ? "btn-primary-sm" : "btn-link-chip"}
                              onClick={() => void submitPendingInlineReply(entry, choice)}
                            >
                              {choice}
                            </button>
                          ))}
                        </div>
                      )}
                      <div style={{ display: "flex", gap: 6 }}>
                        <input
                          type="text"
                          className="wb-input"
                          style={{ flex: 1 }}
                          value={pendingReplyDrafts[entry.id] ?? ""}
                          onChange={(e) =>
                            setPendingReplyDrafts((prev) => ({
                              ...prev,
                              [entry.id]: e.target.value,
                            }))
                          }
                          onKeyDown={(e) => {
                            if (e.key === "Enter") {
                              e.preventDefault();
                              void submitPendingInlineReply(
                                entry,
                                pendingReplyDrafts[entry.id] ?? ""
                              );
                            }
                          }}
                          placeholder={
                            pendingChoices.length > 0
                              ? "Or type a custom tagged reply…"
                              : "Type a direct tagged reply…"
                          }
                        />
                        <button
                          type="button"
                          className="btn-primary-sm"
                          disabled={busy || !(pendingReplyDrafts[entry.id] ?? "").trim()}
                          onClick={() =>
                            void submitPendingInlineReply(
                              entry,
                              pendingReplyDrafts[entry.id] ?? ""
                            )
                          }
                        >
                          Send
                        </button>
                      </div>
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
