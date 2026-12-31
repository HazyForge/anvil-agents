import React, { useDeferredValue, useEffect, useMemo, useRef, useState } from "react";
import {
  ProductSpecChangeCard,
  normalizeQuestionMultiSelect,
  parseProductSpecChangeCard,
} from "@anvil/ui";
import { ChatMarkdown } from "./ChatMarkdown";
import { bridgeApi } from "./client";
import { truncatePreview } from "./dockWindowing";
import {
  hasQuestionAnswer,
  hiddenTechnicalDetails,
  splitQuestionBody,
  type QuestionDraftAnswer,
} from "./inboxQuestions";
import { renderSpecMarkdown, studioProductSpecApi } from "./ProductSpecPanel";
import {
  acknowledgeAllLabel,
  effectiveAttentionLevel,
  failureReasons,
  repeatsReason,
  type FailureReason,
} from "./inboxStatus";
import type { InboxFilter, InboxLayout } from "./studioNavigation";
import {
  INBOX_CARDS_PAGE_SIZE,
  inboxActionDisplayLabel,
  paginateItems,
  resolveInboxProject,
} from "./studioPolish";
import { VoiceCallModal } from "./VoiceCallModal";
import {
  collectReviewableTargets,
  computeInboxCategoryCounts,
  unwrapStewardText,
} from "./studioFormatters";
import type {
  ExecutionInboxDto,
  InboxActionDto,
  InboxAttentionLevel,
  InboxEntryDto,
  ReconciliationStrategy,
  ReplyContextDto,
  WorkspaceSyncResolution,
} from "./types";

interface StructuredInboxQuestion {
  id: string;
  header?: string;
  question?: string;
  options?: Array<{ id?: string; label?: string; description?: string; recommended?: boolean }>;
  allow_multiple?: boolean;
  is_secret?: boolean;
}

interface ExecutionInboxViewProps {
  inbox: ExecutionInboxDto | null;
  loading: boolean;
  connected: boolean;
  /** Why the last refresh failed; shown only while there is no inbox to display. */
  error: string | null;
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
  onOpenProductSpec: (projectId: string) => void;
  /** Lets the chat timeline settle the same card without waiting for the event stream. */
  onPromptResolved: (prompt: unknown) => void;
  /** Every project Studio knows, so a scope stays valid when its last card is resolved. */
  projects: ReadonlyArray<{ id: string; name: string }>;
  /** Filters, search, and layout live in the app so they can be kept in the URL. */
  filter: InboxFilter;
  onFilterChange: (filter: InboxFilter) => void;
  viewMode: InboxLayout;
  onViewModeChange: (mode: InboxLayout) => void;
  projectFilter: string;
  onProjectFilterChange: (projectId: string) => void;
  searchQuery: string;
  onSearchQueryChange: (query: string) => void;
}

const CATEGORY_META: Array<{ id: InboxFilter; label: string }> = [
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

function attentionBadgeMeta(level: InboxAttentionLevel): { dot: string; label: string } {
  switch (level) {
    case "decision_required":
      return { dot: "🔴", label: "Decision required" };
    case "review_recommended":
      return { dot: "🟠", label: "Review recommended" };
    default:
      return { dot: "🟢", label: "Informational" };
  }
}

/** Question text as prose plus scrollable quoted documents, never raw fences. */
const QuestionBody: React.FC<{ text: string }> = React.memo(({ text }) => (
  <div className="wb-question-body">
    {splitQuestionBody(text).map((block, idx) =>
      block.kind === "doc" ? (
        <div key={idx}>
          <div className="wb-question-doc" tabIndex={0} role="group" aria-label="Quoted document">
            <ChatMarkdown content={block.markdown} />
          </div>
          {block.truncated && (
            <p className="wb-question-doc-note">
              Preview only: the text was shortened before it reached this card.
            </p>
          )}
        </div>
      ) : (
        <ChatMarkdown key={idx} content={block.markdown} />
      )
    )}
  </div>
));
QuestionBody.displayName = "QuestionBody";

const REASON_PREVIEW_CHARS = 280;

const FailureReasonText: React.FC<{ reason: FailureReason }> = ({ reason }) => {
  const [expanded, setExpanded] = useState(false);
  const isLong = reason.text.length > REASON_PREVIEW_CHARS;
  return (
    <li>
      <span className="wb-failure-reason-text">
        {isLong && !expanded ? truncatePreview(reason.text, REASON_PREVIEW_CHARS) : reason.text}
        {reason.count > 1 && <strong> ({reason.count} times)</strong>}
      </span>
      {isLong && (
        <button
          type="button"
          className="btn-ghost-xs wb-inline-expand-btn"
          aria-expanded={expanded}
          onClick={() => setExpanded((v) => !v)}
        >
          {expanded ? "Show less" : "Show full reason"}
        </button>
      )}
    </li>
  );
};

/** Placeholder for the first load, so an unknown inbox never reads as an empty one. */
const InboxPending: React.FC<{ connected: boolean; error: string | null; onRetry: () => void }> = ({
  connected,
  error,
  onRetry,
}) => {
  if (connected && error) {
    return (
      <div className="wb-empty-hero" role="alert">
        <h3>Couldn&apos;t load the inbox</h3>
        <p className="wb-muted">{error}</p>
        <button type="button" className="btn-secondary-sm" onClick={onRetry}>
          Try again
        </button>
      </div>
    );
  }
  return (
    <div className="wb-inbox-pending">
      <p className="wb-muted" role="status">
        {connected ? "Loading inbox…" : "Waiting for the Studio server…"}
      </p>
      {[0, 1, 2].map((i) => (
        <div key={i} className="wb-skeleton-card" aria-hidden="true">
          <span style={{ width: "28%" }} />
          <span style={{ width: "62%" }} />
          <span style={{ width: "84%" }} />
        </div>
      ))}
    </div>
  );
};

export const ExecutionInboxView: React.FC<ExecutionInboxViewProps> = ({
  inbox,
  loading,
  connected,
  error,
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
  onOpenProductSpec,
  onPromptResolved,
  filter,
  onFilterChange: setFilter,
  viewMode,
  onViewModeChange: setViewMode,
  projects,
  projectFilter: requestedProject,
  onProjectFilterChange: setProjectFilter,
  searchQuery,
  onSearchQueryChange: setSearchQuery,
}) => {
  const [triageIndex, setTriageIndex] = useState(0);
  const [addressedCount, setAddressedCount] = useState(0);
  const [batchBusy, setBatchBusy] = useState(false);
  const [busyEntryId, setBusyEntryId] = useState<string | null>(null);
  const [busyActionKind, setBusyActionKind] = useState<string | null>(null);
  const [optimisticallyResolvedIds, setOptimisticallyResolvedIds] = useState<
    Record<string, true>
  >({});
  const [questionDrafts, setQuestionDrafts] = useState<
    Record<string, Record<string, QuestionDraftAnswer>>
  >({});
  /** Entry whose empty reply was just submitted; shows why nothing was sent. */
  const [emptyAnswerId, setEmptyAnswerId] = useState<string | null>(null);
  const [reopenDrafts, setReopenDrafts] = useState<Record<string, string>>({});
  const [reopenOpenId, setReopenOpenId] = useState<string | null>(null);
  const [pendingReplyDrafts, setPendingReplyDrafts] = useState<Record<string, string>>({});
  const [curating, setCurating] = useState(false);
  const [curatedDrawerOpen, setCuratedDrawerOpen] = useState(false);
  const [restoringId, setRestoringId] = useState<string | null>(null);
  const [expandedBundles, setExpandedBundles] = useState<Record<string, boolean>>({});
  const [expandedTechDetails, setExpandedTechDetails] = useState<Record<string, boolean>>({});
  const [stewardSummaryExpanded, setStewardSummaryExpanded] = useState(false);
  const deferredSearch = useDeferredValue(searchQuery);
  const [cardsPage, setCardsPage] = useState(1);
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const scrollCardsToTop = () => {
    const cards = scrollContainerRef.current;
    if (!cards) return;
    cards.scrollTop = 0;
    // On narrow screens the whole view scrolls instead of this container.
    const view = cards.parentElement;
    if (view && cards.getBoundingClientRect().top < view.getBoundingClientRect().top) {
      cards.scrollIntoView({ block: "start" });
    }
  };
  const [voiceModalOpen, setVoiceModalOpen] = useState(false);

  const runStewardCuration = async () => {
    if (curating) return;
    setCurating(true);
    try {
      const res = await bridgeApi.triggerInboxCuration(true);
      const summary = unwrapStewardText(res.inbox.steward_status?.last_summary);
      onNotify(summary || "Inbox Steward curation pass complete.");
      onRefresh();
    } catch (err) {
      onNotify(
        `Steward curation failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setCurating(false);
    }
  };

  const restoreCuratedEntry = async (entryId: string) => {
    if (restoringId) return;
    setRestoringId(entryId);
    try {
      await bridgeApi.restoreInboxCuration(entryId);
      setOptimisticallyResolvedIds((prev) => {
        if (!prev[entryId]) return prev;
        const next = { ...prev };
        delete next[entryId];
        return next;
      });
      onNotify("Restored entry to Execution Inbox (pinned against Steward auto-hiding).");
      onRefresh();
    } catch (err) {
      onNotify(
        `Restore failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setRestoringId(null);
    }
  };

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
    if (busyEntryId === entry.id) return;
    const trimmed = answerText.trim();
    if (!trimmed) {
      setEmptyAnswerId(entry.id);
      return;
    }
    const md = (entry.metadata ?? {}) as Record<string, unknown>;
    const destination = md.destination ? String(md.destination) : undefined;
    const messageId = md.message_id ? String(md.message_id) : "";
    const replyContext = buildPendingReplyContext(entry);
    setBusyEntryId(entry.id);
    setBusyActionKind("inline_pending_reply");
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
      setOptimisticallyResolvedIds((prev) => ({ ...prev, [entry.id]: true }));
      onNotify("Reply sent with routing metadata.");
      setAddressedCount((c) => c + 1);
      onRefresh();
    } catch (err) {
      onNotify(
        `Reply failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setBusyEntryId(null);
      setBusyActionKind(null);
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
            ? (q.options as Array<{
                id?: string;
                label?: string;
                description?: string;
                recommended?: boolean;
              }>)
            : [],
          allow_multiple: normalizeQuestionMultiSelect({
            multi_select: typeof q.multi_select === "boolean" ? q.multi_select : undefined,
            allow_multiple: typeof q.allow_multiple === "boolean" ? q.allow_multiple : undefined,
          }),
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
    setEmptyAnswerId(null);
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

  // Prune optimistic tombstones once server-refreshed inbox no longer returns those entries.
  useEffect(() => {
    const liveIds = new Set((inbox?.entries ?? []).map((e) => e.id));
    setOptimisticallyResolvedIds((prev) => {
      const keys = Object.keys(prev);
      if (keys.length === 0) return prev;
      let changed = false;
      const next: Record<string, true> = {};
      for (const k of keys) {
        if (liveIds.has(k)) {
          next[k] = true;
        } else {
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [inbox]);

  const activeEntries = useMemo(
    () => (inbox?.entries ?? []).filter((e) => !optimisticallyResolvedIds[e.id]),
    [inbox, optimisticallyResolvedIds]
  );

  const liveCounts = useMemo(() => {
    if (inbox?.entries) {
      return computeInboxCategoryCounts(activeEntries);
    }
    return {
      total: inbox?.total_count ?? 0,
      critical: inbox?.critical_count ?? 0,
      byCategory: inbox?.counts_by_category ?? {},
    };
  }, [inbox, activeEntries]);

  const projectOptions = useMemo(() => {
    const map = new Map<string, string>();
    for (const entry of activeEntries) {
      const pid = entry.project_id?.trim();
      if (!pid) continue;
      const mdName =
        typeof entry.metadata?.project_name === "string" && entry.metadata.project_name.trim()
          ? entry.metadata.project_name.trim()
          : pid;
      if (!map.has(pid)) map.set(pid, mdName);
    }
    // Keep the selected project listed even when it has no open cards (or none loaded yet).
    if (requestedProject !== "all" && !map.has(requestedProject)) {
      const known = projects.find((p) => p.id === requestedProject);
      if (known || !inbox) map.set(requestedProject, known?.name ?? requestedProject);
    }
    return Array.from(map.entries()).sort((a, b) => a[1].localeCompare(b[1]));
  }, [activeEntries, inbox, projects, requestedProject]);

  const projectFilter = resolveInboxProject(
    requestedProject,
    projectOptions.map(([id]) => id),
    Boolean(inbox)
  );
  // Drop an unknown project from the URL, but only once the project list can vouch for that.
  useEffect(() => {
    if (projects.length > 0 && projectFilter !== requestedProject) setProjectFilter(projectFilter);
  }, [projects.length, projectFilter, requestedProject, setProjectFilter]);

  const hasSecondaryFilter = projectFilter !== "all" || deferredSearch.trim().length > 0;

  const scopedEntries = useMemo(() => {
    const q = deferredSearch.trim().toLowerCase();
    if (projectFilter === "all" && !q) return activeEntries;
    return activeEntries.filter((e) => {
      if (projectFilter !== "all" && e.project_id !== projectFilter) return false;
      if (!q) return true;
      const projName =
        typeof e.metadata?.project_name === "string" ? e.metadata.project_name : "";
      const hay = [
        e.title,
        e.summary,
        e.id,
        e.project_id ?? "",
        projName,
        e.work_item_id ?? "",
        e.operator_brief?.headline ?? "",
        e.operator_brief?.what_was_done ?? "",
      ]
        .join("\n")
        .toLowerCase();
      return hay.includes(q);
    });
  }, [activeEntries, projectFilter, deferredSearch]);

  const scopedCounts = useMemo(
    () => (hasSecondaryFilter ? computeInboxCategoryCounts(scopedEntries) : liveCounts),
    [hasSecondaryFilter, scopedEntries, liveCounts]
  );

  const filteredEntries = useMemo(() => {
    if (filter === "all") return scopedEntries;
    return scopedEntries.filter((e) => e.category === filter);
  }, [scopedEntries, filter]);

  const pagedGridEntries = useMemo(
    () => paginateItems(filteredEntries, cardsPage, INBOX_CARDS_PAGE_SIZE),
    [filteredEntries, cardsPage]
  );

  const reviewableInFilter = useMemo(
    () => collectReviewableTargets(filteredEntries),
    [filteredEntries]
  );

  // Clamp triage index cleanly as items are resolved or filter changes.
  const clampedTriageIndex =
    filteredEntries.length === 0
      ? 0
      : Math.min(triageIndex, filteredEntries.length - 1);

  useEffect(() => {
    setTriageIndex(0);
    setCardsPage(1);
    setEmptyAnswerId(null);
  }, [filter, projectFilter, deferredSearch]);

  useEffect(() => {
    if (viewMode !== "triage" || filteredEntries.length <= 1) return;
    const onKeyDown = (e: KeyboardEvent) => {
      const tag = (e.target as HTMLElement | null)?.tagName;
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
      if (e.key === "]" || (e.altKey && e.key === "ArrowRight")) {
        e.preventDefault();
        setTriageIndex((i) => (i + 1) % filteredEntries.length);
      } else if (e.key === "[" || (e.altKey && e.key === "ArrowLeft")) {
        e.preventDefault();
        setTriageIndex((i) => (i - 1 + filteredEntries.length) % filteredEntries.length);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [viewMode, filteredEntries.length]);

  const approveAllReviewed = async () => {
    if (reviewableInFilter.targets.length === 0 || batchBusy) return;
    setBatchBusy(true);
    let okCount = 0;
    const totalByEntry = new Map<string, number>();
    const okByEntry = new Map<string, number>();
    const settledCards = () =>
      Array.from(totalByEntry).filter(([eid, total]) => (okByEntry.get(eid) ?? 0) >= total).length;
    for (const target of reviewableInFilter.targets) {
      totalByEntry.set(target.entryId, (totalByEntry.get(target.entryId) ?? 0) + 1);
    }
    try {
      for (const target of reviewableInFilter.targets) {
        await bridgeApi.acknowledgeWorkReview(
          target.projectId,
          target.workItemId,
          true,
          "Batch acknowledged from Execution Inbox"
        );
        okCount += 1;
        okByEntry.set(target.entryId, (okByEntry.get(target.entryId) ?? 0) + 1);
      }
      if (okCount > 0) {
        setOptimisticallyResolvedIds((prev) => {
          const next = { ...prev };
          for (const [eid, total] of totalByEntry) {
            if ((okByEntry.get(eid) ?? 0) >= total) {
              next[eid] = true;
            }
          }
          return next;
        });
        // Progress is counted in cards, like the rest of the triage bar.
        setAddressedCount((c) => c + settledCards());
        onNotify(`Acknowledged ${okCount} completed work item${okCount === 1 ? "" : "s"}.`);
        onRefresh();
      }
    } catch (err) {
      onNotify(
        `Batch acknowledge failed after ${okCount} item(s): ${err instanceof Error ? err.message : String(err)}`,
        true
      );
      if (okCount > 0) onRefresh();
    } finally {
      setBatchBusy(false);
    }
  };

  const executeAction = async (entry: InboxEntryDto, action: InboxActionDto) => {
    if (busyEntryId === entry.id) return;
    const p = action.payload ?? {};
    setBusyEntryId(entry.id);
    setBusyActionKind(action.kind);
    let optimisticallyResolve = false;
    try {
      switch (action.kind) {
        case "answer_question": {
          const promptId = String(p.prompt_id ?? "");
          const destination = p.destination ? String(p.destination) : undefined;
          const questions = parseEntryQuestions(entry);
          const entryDraft = questionDrafts[entry.id] ?? {};
          if (!hasQuestionAnswer(questions.map((q) => q.id), entryDraft)) {
            setEmptyAnswerId(entry.id);
            return;
          }
          const answers = questions.map((q) => {
            const d = entryDraft[q.id] ?? { selected: [], other_text: "" };
            const trimmed = d.other_text.trim();
            return {
              question_id: q.id,
              selected: d.selected,
              other_text: trimmed ? trimmed : undefined,
            };
          });
          await bridgeApi.answerQuestion(promptId, answers, destination);
          setQuestionDrafts((prev) => {
            const next = { ...prev };
            delete next[entry.id];
            return next;
          });
          optimisticallyResolve = true;
          onNotify("Answer submitted.");
          break;
        }
        case "dismiss_question": {
          await bridgeApi.dismissQuestion(String(p.prompt_id ?? ""), "Dismissed from Execution Inbox");
          optimisticallyResolve = true;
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
        case "close_browser_handoff": {
          await bridgeApi.closeBrowserHandoff(String(p.session_id ?? ""));
          onNotify("Browser handoff closed.");
          break;
        }
        case "retry_message": {
          await bridgeApi.retryMessageProcessing(
            String(p.message_id ?? ""),
            p.destination ? String(p.destination) : undefined
          );
          onNotify("Retry requested.");
          break;
        }
        case "cancel_work": {
          const projId = String(p.project_id ?? entry.project_id ?? "");
          const wid = String(p.work_item_id ?? entry.work_item_id ?? "");
          if (!projId || !wid) {
            onNotify("Missing project or work item ID.", true);
            return;
          }
          await bridgeApi.cancel(projId, "Cancelled from Execution Inbox", wid);
          onNotify(`Cancelled ${wid}.`);
          break;
        }
        case "ask_ops_disk_cleanup": {
          const nodeLabel = String(p.node_label ?? "local");
          await bridgeApi.sendMessage(
            `Please run safe regenerable disk cache & untouched target/ cleanup on ${nodeLabel} and report before/after free GiB.`,
            "user",
            "studio"
          );
          await bridgeApi
            .dismissInboxEntry(entry.id, undefined, 7200)
            .catch(() => {});
          onNotify(`Requested System Ops safe disk cleanup on ${nodeLabel}.`);
          break;
        }
        case "dismiss_inbox_entry": {
          const entryId = String(p.entry_id ?? entry.id);
          const fp = p.fingerprint ? String(p.fingerprint) : undefined;
          const snooze =
            typeof p.snooze_secs === "number" && Number.isFinite(p.snooze_secs)
              ? p.snooze_secs
              : undefined;
          const customLabel =
            typeof p.dismiss_label === "string" && p.dismiss_label.trim()
              ? p.dismiss_label.trim()
              : undefined;
          await bridgeApi.dismissInboxEntry(entryId, fp, snooze);
          onNotify(
            customLabel ??
              (snooze
                ? `Alert snoozed for ${Math.max(1, Math.round(snooze / 3600))}h.`
                : "Inbox item dismissed.")
          );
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
          await bridgeApi.acknowledgeWorkReview(projId, wid, true, "Acknowledged from Execution Inbox");
          onNotify(`Acknowledged ${wid}.`);
          break;
        }
        case "approve_bundle": {
          const items = Array.isArray(p.items)
            ? (p.items as Array<{ project_id?: string; work_item_id?: string }>)
            : [];
          let approved = 0;
          for (const item of items) {
            if (!item?.project_id || !item?.work_item_id) continue;
            await bridgeApi.acknowledgeWorkReview(
              String(item.project_id),
              String(item.work_item_id),
              true,
              "Bundle acknowledged from Execution Inbox"
            );
            approved += 1;
          }
          onNotify(`Acknowledged ${approved} bundled work item${approved === 1 ? "" : "s"}.`);
          break;
        }
        case "dismiss_bundle": {
          const ids = Array.isArray(p.entry_ids)
            ? (p.entry_ids as unknown[]).map(String).filter(Boolean)
            : [];
          for (const eid of ids) {
            await bridgeApi.dismissInboxEntry(eid, undefined, undefined);
          }
          onNotify(`Dismissed ${ids.length} bundled item${ids.length === 1 ? "" : "s"}.`);
          break;
        }
        case "unbundle_entries": {
          const ids = Array.isArray(p.entry_ids)
            ? (p.entry_ids as unknown[]).map(String).filter(Boolean)
            : [];
          for (const eid of ids) {
            await bridgeApi.restoreInboxCuration(eid);
          }
          onNotify(`Expanded ${ids.length} bundled item${ids.length === 1 ? "" : "s"}.`);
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
      if (
        optimisticallyResolve ||
        [
          "resolve_pending_reply",
          "complete_browser_handoff",
          "close_browser_handoff",
          "cancel_work",
          "ask_ops_disk_cleanup",
          "dismiss_inbox_entry",
          "resolve_conflict",
          "approve_goal_dispatch",
          "veto_goal_dispatch",
          "approve_work",
          "approve_bundle",
          "dismiss_bundle",
          "unbundle_entries",
          "reopen_work",
        ].includes(action.kind)
      ) {
        setOptimisticallyResolvedIds((prev) => ({ ...prev, [entry.id]: true }));
      }
      setAddressedCount((c) => c + 1);
      onRefresh();
    } catch (err) {
      onNotify(
        `Action failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setBusyEntryId(null);
      setBusyActionKind(null);
    }
  };

  const renderEntryCard = (entry: InboxEntryDto, focused = false) => {
    const busy = busyEntryId === entry.id;
    const isQuestion =
      entry.category === "question_awaiting_answer" &&
      entry.actions.some((a) => a.kind === "answer_question");
    const isPendingReply =
      !isQuestion &&
      entry.actions.some((a) => a.kind === "open_chat_reply") &&
      entry.id.startsWith("pending_reply:");
    const pendingChoices =
      isPendingReply &&
      Array.isArray((entry.metadata as Record<string, unknown> | undefined)?.choices)
        ? ((entry.metadata as Record<string, unknown>).choices as unknown[])
            .map(String)
            .filter(Boolean)
        : [];
    const parsedQuestions = isQuestion ? parseEntryQuestions(entry) : [];
    const entryDraft = questionDrafts[entry.id] ?? {};
    const answerAction = entry.actions.find((a) => a.kind === "answer_question");
    const specChange = isQuestion
      ? parseProductSpecChangeCard(entry.metadata?.product_spec_change, {
          promptId: entry.id.replace(/^question:/, ""),
          projectId: entry.project_id,
        })
      : null;
    const bundledIds = entry.bundled_entry_ids ?? [];
    const supersededIds = entry.superseded_entry_ids ?? [];
    const bundleMembers = Array.isArray(
      (entry.metadata as Record<string, unknown> | undefined)?.bundle_members
    )
      ? ((entry.metadata as Record<string, unknown>).bundle_members as Array<
          Record<string, unknown>
        >)
      : [];
    const bundleExpanded = Boolean(expandedBundles[entry.id]);
    const techExpanded = Boolean(expandedTechDetails[entry.id]);
    const brief = entry.operator_brief ?? null;
    const attnLevel = effectiveAttentionLevel(entry);
    const attnMeta = attnLevel ? attentionBadgeMeta(attnLevel) : null;
    const isFailure = entry.category === "failed_task";
    const reasons = failureReasons(entry);
    const showWhatWasDone = Boolean(brief?.what_was_done) && !repeatsReason(brief!.what_was_done, reasons);
    const answerMissing =
      isQuestion && !hasQuestionAnswer(parsedQuestions.map((q) => q.id), entryDraft);
    const questionTexts = parsedQuestions.map((q) => q.question?.trim()).filter(Boolean);
    // The daemon repeats the first question as the summary; the answer box below already shows it.
    const summaryRepeatsQuestion = isQuestion && questionTexts.includes(entry.summary.trim());
    const technicalText = hiddenTechnicalDetails(brief?.technical_details || entry.detail, [
      isQuestion || !brief ? entry.summary : brief.what_was_done,
      ...reasons.map((r) => r.text),
    ]);
    const failureSection = (
      <div className="wb-op-brief-section">
        <div className="wb-op-brief-label">Why did it fail?</div>
        {reasons.length > 0 ? (
          <ul className="wb-failure-reasons">
            {reasons.map((reason) => (
              <FailureReasonText key={reason.text} reason={reason} />
            ))}
          </ul>
        ) : (
          <p className="wb-op-brief-text">No reason was recorded for this failure.</p>
        )}
      </div>
    );
    const techBodyId = `inbox-tech-${entry.id}`;
    const answerErrorId = `inbox-answer-error-${entry.id}`;
    const projectLabel =
      typeof entry.metadata?.project_name === "string" && entry.metadata.project_name.trim()
        ? entry.metadata.project_name.trim()
        : entry.project_id;

    return (
      <article
        key={entry.id}
        className={`wb-inbox-card sev-${entry.severity} ${attnLevel ? `attn-${attnLevel}` : ""} ${isFailure ? "is-failure" : ""} ${focused ? "is-triage-focused" : ""}`}
      >
        <div className="wb-inbox-card-head">
          <div className="wb-chip-wrap">
            {brief && attnMeta ? (
              <span className={`wb-attn-badge attn-${attnLevel}`}>
                {attnMeta.dot} {attnMeta.label}
              </span>
            ) : (
              <span className={`wb-sev-badge sev-${entry.severity}`}>{entry.severity}</span>
            )}
            <span className="wb-pill-muted">
              {entry.category === "completed_awaiting_inspection"
                ? "Completed"
                : entry.category.replace(/_/g, " ")}
            </span>
            {projectLabel && <span className="wb-pill-blue">{projectLabel}</span>}
            {bundledIds.length > 0 && (
              <span className="wb-pill-steward">Bundle · {bundledIds.length} items</span>
            )}
            {supersededIds.length > 0 && (
              <span className="wb-pill-steward">
                Merged +{supersededIds.length} dup{supersededIds.length === 1 ? "" : "s"}
              </span>
            )}
          </div>
          <span className="wb-meta-xs">{fmtTime(entry.created_at)}</span>
        </div>

        {!specChange && <h3 className="wb-inbox-title">{brief?.headline || entry.title}</h3>}
        {specChange ? (
          <ProductSpecChangeCard
            change={specChange}
            api={studioProductSpecApi}
            renderMarkdown={renderSpecMarkdown}
            hideProject
            onOpenSpec={onOpenProductSpec}
            onResolved={(result) => {
              // Settle only this entry; sibling spec cards keep their state and drafts.
              setOptimisticallyResolvedIds((prev) => ({ ...prev, [entry.id]: true }));
              setAddressedCount((c) => c + 1);
              onPromptResolved(result.prompt);
              onNotify(
                result.applied
                  ? `Applied to ${specChange.target_path}.`
                  : "Kept the current Product Spec."
              );
              onRefresh();
            }}
          />
        ) : brief && !isQuestion ? (
          <div className="wb-op-brief">
            {showWhatWasDone && (
              <div className="wb-op-brief-section">
                <div className="wb-op-brief-label">
                  {isFailure ? "What happened?" : "What was done?"}
                </div>
                <p className="wb-op-brief-text">{brief.what_was_done}</p>
              </div>
            )}
            {isFailure && failureSection}
            {brief.why_it_matters && (
              <div className="wb-op-brief-section">
                <div className="wb-op-brief-label">Why does it matter?</div>
                <p className="wb-op-brief-text">{brief.why_it_matters}</p>
              </div>
            )}
            {(brief.results?.length ?? 0) > 0 && (
              <div className="wb-op-brief-section">
                <div className="wb-op-brief-label">Results</div>
                <ul className="wb-op-brief-list">
                  {brief.results!.map((item, idx) => (
                    <li key={idx}>
                      <span>{isFailure ? "•" : "✅"}</span>
                      <span>{item}</span>
                    </li>
                  ))}
                </ul>
              </div>
            )}
            {(brief.risks?.length ?? 0) > 0 && (
              <div className="wb-op-brief-section">
                <div className="wb-op-brief-label">Risks &amp; caveats</div>
                <ul className="wb-op-brief-list is-risk">
                  {brief.risks!.map((risk, idx) => (
                    <li key={idx}>
                      <span>⚠️</span>
                      <span>{risk}</span>
                    </li>
                  ))}
                </ul>
              </div>
            )}
            {brief.attention_reason && attnMeta && (
              <div className="wb-op-brief-section">
                <div className="wb-op-brief-label">Requires your attention?</div>
                <div className={`wb-op-brief-attn attn-${attnLevel}`}>
                  {attnMeta.dot} {brief.attention_reason}
                </div>
              </div>
            )}
            {brief.whats_next && (
              <div className="wb-op-brief-section">
                <div className="wb-op-brief-label">What&apos;s next?</div>
                <p className="wb-op-brief-text">{brief.whats_next}</p>
              </div>
            )}
          </div>
        ) : isQuestion ? (
          !summaryRepeatsQuestion && <QuestionBody text={entry.summary} />
        ) : isFailure ? (
          failureSection
        ) : (
          <p className="wb-inbox-summary">{entry.summary}</p>
        )}
        {entry.curation_note && (
          <div className="wb-steward-note">
            <span>✦ Steward:</span> {unwrapStewardText(entry.curation_note)}
          </div>
        )}
        {bundledIds.length > 0 && (
          <div className="wb-bundle-box">
            <button
              type="button"
              className="wb-bundle-toggle"
              onClick={() =>
                setExpandedBundles((prev) => ({ ...prev, [entry.id]: !prev[entry.id] }))
              }
            >
              {bundleExpanded ? "▾" : "▸"} Included items ({bundledIds.length})
            </button>
            {bundleExpanded && (
              <ul className="wb-bundle-list">
                {bundleMembers.length > 0
                  ? bundleMembers.map((m, mIdx) => {
                      const mid = String(m.id ?? bundledIds[mIdx] ?? mIdx);
                      const mTitle = String(m.title ?? mid);
                      const mSummary = typeof m.summary === "string" ? m.summary : "";
                      const mProj = typeof m.project_id === "string" ? m.project_id : null;
                      const mWid = typeof m.work_item_id === "string" ? m.work_item_id : null;
                      return (
                        <li key={mid} className="wb-bundle-member">
                          <div className="wb-bundle-member-text">
                            <strong>{mTitle}</strong>
                            {mSummary && <span className="wb-meta-xs">{mSummary}</span>}
                          </div>
                          {mProj && mWid && (
                            <button
                              type="button"
                              className="btn-ghost-xs"
                              onClick={() => onOpenWorkItem(mProj, mWid)}
                            >
                              Open work item
                            </button>
                          )}
                        </li>
                      );
                    })
                  : bundledIds.map((bid) => (
                      <li key={bid} className="wb-bundle-member">
                        <span className="wb-meta-xs">{bid}</span>
                      </li>
                    ))}
              </ul>
            )}
          </div>
        )}
        {technicalText && !specChange && (
          <div className="wb-tech-disclosure">
            <button
              type="button"
              className="wb-bundle-toggle"
              aria-expanded={techExpanded}
              aria-controls={techExpanded ? techBodyId : undefined}
              onClick={() =>
                setExpandedTechDetails((prev) => ({ ...prev, [entry.id]: !prev[entry.id] }))
              }
            >
              {techExpanded ? "▾ Hide technical details" : "▸ Technical details"}
            </button>
            {techExpanded && (
              <div id={techBodyId} className="wb-tech-disclosure-body" style={{ overflowWrap: "anywhere" }}>
                {technicalText.replace(/https?:\/\/\S+/g, (raw) => {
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
          </div>
        )}

        {isQuestion && !specChange && (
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
                    <>
                      <div className="wb-meta-xs" style={{ fontWeight: 600, color: "#0f172a" }}>
                        {q.header || `Question ${qIdx + 1}`}
                        {q.allow_multiple ? " (select multiple)" : ""}
                        {q.is_secret ? " (secret)" : ""}
                      </div>
                      {q.question && <QuestionBody text={q.question} />}
                    </>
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
                            disabled={busy}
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
                            {opt.recommended ? " ★" : ""}
                          </button>
                        );
                      })}
                    </div>
                  )}
                  <input
                    type={q.is_secret ? "password" : "text"}
                    className="wb-input"
                    disabled={busy}
                    aria-label={q.header ? `Answer: ${q.header}` : "Your answer"}
                    aria-invalid={emptyAnswerId === entry.id || undefined}
                    aria-describedby={emptyAnswerId === entry.id ? answerErrorId : undefined}
                    autoComplete={q.is_secret ? "off" : undefined}
                    value={qDraft.other_text}
                    onChange={(e) =>
                      updateQuestionDraft(entry.id, q.id, (cur) => ({
                        ...cur,
                        other_text: e.target.value,
                      }))
                    }
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && !busy && parsedQuestions.length === 1 && answerAction) {
                        e.preventDefault();
                        void executeAction(entry, answerAction);
                      }
                    }}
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
            {emptyAnswerId === entry.id && (
              <div id={answerErrorId} className="wb-answer-error" role="alert">
                {parsedQuestions.some((q) => (q.options ?? []).length > 0)
                  ? "Pick an option or type an answer first."
                  : "Type an answer first."}
              </div>
            )}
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
                disabled={busy}
                value={pendingReplyDrafts[entry.id] ?? ""}
                aria-label="Your reply"
                aria-invalid={emptyAnswerId === entry.id || undefined}
                aria-describedby={emptyAnswerId === entry.id ? answerErrorId : undefined}
                onChange={(e) => {
                  const text = e.target.value;
                  setEmptyAnswerId(null);
                  setPendingReplyDrafts((prev) => ({ ...prev, [entry.id]: text }));
                }}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !busy) {
                    e.preventDefault();
                    void submitPendingInlineReply(entry, pendingReplyDrafts[entry.id] ?? "");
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
                  void submitPendingInlineReply(entry, pendingReplyDrafts[entry.id] ?? "")
                }
              >
                {busy && busyActionKind === "inline_pending_reply" ? "Sending…" : "Send"}
              </button>
            </div>
            {emptyAnswerId === entry.id && (
              <div id={answerErrorId} className="wb-answer-error" role="alert">
                Type a reply first.
              </div>
            )}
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
          {entry.actions
            .filter(
              (act) =>
                // Spec cards settle through Approve / Edit & apply / Keep baseline only.
                !specChange || (act.kind !== "answer_question" && act.kind !== "dismiss_question")
            )
            .map((act, idx) => (
            <button
              key={`${act.kind}-${idx}`}
              type="button"
              disabled={busy || (act.kind === "answer_question" && answerMissing)}
              title={
                act.kind === "answer_question" && answerMissing
                  ? "Pick an option or type an answer first"
                  : undefined
              }
              className={
                act.style === "primary"
                  ? "btn-primary-sm"
                  : act.style === "danger"
                    ? "btn-danger-sm"
                    : "btn-secondary-sm"
              }
              onClick={() => void executeAction(entry, act)}
            >
              {busy && busyActionKind === act.kind
                ? act.kind === "answer_question"
                  ? "Submitting…"
                  : act.kind.startsWith("dismiss_")
                    ? "Dismissing…"
                    : act.kind.startsWith("approve_")
                      ? "Acknowledging…"
                      : act.kind === "resolve_conflict" || act.kind === "resolve_pending_reply"
                        ? "Resolving…"
                        : "Working…"
                : act.kind === "reopen_work" && reopenOpenId === entry.id
                  ? "Confirm Reopen"
                  : inboxActionDisplayLabel(act)}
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
  };

  const focusedEntry = filteredEntries[clampedTriageIndex] ?? null;
  const totalWithAddressed = filteredEntries.length + addressedCount;
  const progressPct =
    totalWithAddressed > 0 ? Math.round((addressedCount / totalWithAddressed) * 100) : 100;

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
          <div className="wb-mode-toggle" role="tablist" aria-label="Inbox layout">
            <button
              type="button"
              role="tab"
              aria-selected={viewMode === "triage"}
              className={viewMode === "triage" ? "active" : ""}
              onClick={() => setViewMode("triage")}
              title="Go through items one by one swiftly with auto-advance ([ / ] to skip)"
            >
              Swift Triage
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={viewMode === "grid"}
              className={viewMode === "grid" ? "active" : ""}
              onClick={() => setViewMode("grid")}
            >
              All Cards
            </button>
          </div>
          {reviewableInFilter.targets.length >= 2 && (
            <button
              type="button"
              className="btn-primary-sm"
              disabled={batchBusy}
              onClick={() => void approveAllReviewed()}
              title={
                `Acknowledges only completed work matching the current filters${
                  filteredEntries.length > INBOX_CARDS_PAGE_SIZE ? ", on every page" : ""
                }.${reviewableInFilter.hasBundledTargets ? " Bundled cards hold more than one update." : ""}`
              }
            >
              {batchBusy ? "Acknowledging…" : `✓ ${acknowledgeAllLabel(
                    reviewableInFilter.targets.length,
                    reviewableInFilter.coveredEntryIds.length
                  )}`}
            </button>
          )}
          {inbox && <span className="wb-pill-muted">{liveCounts.total} total</span>}
          {liveCounts.critical > 0 && (
            <span className="wb-pill-danger">{liveCounts.critical} critical</span>
          )}
          <button
            type="button"
            className="btn-primary-sm"
            onClick={() => setVoiceModalOpen(true)}
            title="Start a conversational voice briefing with Inbox Steward (decisions, blockers, and clarifications — routine FYI suppressed)"
          >
            🎙 Talk Through Inbox
          </button>
          <button
            type="button"
            className="btn-secondary-sm"
            onClick={() => void runStewardCuration()}
            disabled={curating || Boolean(inbox?.steward_status?.running)}
            title="Run the LLM Inbox Steward right now to deduplicate, clean up answered siblings, and bundle reviews"
          >
            {curating || inbox?.steward_status?.running ? "Curating…" : "✦ Curate Now"}
          </button>
          <button
            type="button"
            className="btn-secondary-sm"
            onClick={() => {
              setOptimisticallyResolvedIds({});
              onRefresh();
            }}
            disabled={loading}
          >
            {loading ? "Refreshing…" : "↻ Refresh"}
          </button>
        </div>
      </header>

      {inbox?.steward_status && (
        <div className="wb-steward-strip">
          <div className="wb-steward-strip-body">
            <div className="wb-chip-wrap">
              <span className="wb-pill-steward">
                ✦ Inbox Steward · {inbox.steward_status.active_model || "default"}
              </span>
              <span
                className="wb-meta-xs"
                title="Live open attention items vs entries currently curated (bundled, snoozed, or hidden) by Inbox Steward. Steward's last-pass note reflects the snapshot at the time of that pass."
              >
                {liveCounts.total} open · {inbox.steward_status.active_curations_count} curated by
                Steward · {inbox.steward_status.total_passes} pass
                {inbox.steward_status.total_passes === 1 ? "" : "es"} ·{" "}
                {inbox.steward_status.total_zero_llm_skips} zero-LLM skip
                {inbox.steward_status.total_zero_llm_skips === 1 ? "" : "s"}
                {inbox.steward_status.last_run_at
                  ? ` · last pass ${fmtTime(inbox.steward_status.last_run_at)}`
                  : ""}
              </span>
              {inbox.steward_status.last_error && (
                <span className="wb-pill-danger" title={inbox.steward_status.last_error}>
                  Steward error
                </span>
              )}
            </div>
            {(() => {
              const stewardSummary = unwrapStewardText(inbox.steward_status.last_summary);
              if (!stewardSummary) return null;
              const isLong = stewardSummary.length > 180;
              const visibleText =
                isLong && !stewardSummaryExpanded
                  ? truncatePreview(stewardSummary, 180)
                  : stewardSummary;
              return (
                <div className="wb-steward-summary-row">
                  <span className="wb-meta-xs wb-steward-summary" title={stewardSummary}>
                    Last pass: {visibleText}
                  </span>
                  {isLong && (
                    <button
                      type="button"
                      className="btn-ghost-xs wb-inline-expand-btn"
                      aria-expanded={stewardSummaryExpanded}
                      onClick={() => setStewardSummaryExpanded((v) => !v)}
                    >
                      {stewardSummaryExpanded ? "Show less" : "Show full"}
                    </button>
                  )}
                </div>
              );
            })()}
          </div>
          <button
            type="button"
            className="btn-ghost-xs wb-steward-inspect-btn"
            onClick={() => onInspectBuilding("inbox_steward", "debug")}
          >
            Inspect Steward
          </button>
        </div>
      )}

      <div className="wb-filter-bar">
        <div className="wb-filter-pills">
          {CATEGORY_META.map((cat) => {
            const count =
              cat.id === "all"
                ? scopedCounts.total
                : (scopedCounts.byCategory as Record<string, number>)[cat.id] ?? 0;
            return (
              <button
                key={cat.id}
                type="button"
                className={`wb-filter-pill ${filter === cat.id ? "active" : ""}`}
                onClick={() => setFilter(cat.id)}
              >
                <span>{cat.label}</span>
                <span className="wb-pill-count">{inbox ? count : "–"}</span>
              </button>
            );
          })}
        </div>
        <div className="wb-inbox-filter-controls">
          <input
            type="search"
            className="wb-input wb-inbox-search-input"
            aria-label="Search inbox"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder="Search inbox…"
            title="Search by title, summary, project, or ID"
          />
          <select
            className="wb-select wb-inbox-project-select"
            aria-label="Filter inbox by project"
            value={projectFilter}
            onChange={(e) => setProjectFilter(e.target.value)}
          >
            <option value="all">All projects</option>
            {projectOptions.map(([id, label]) => (
              <option key={id} value={id}>
                {label}
              </option>
            ))}
          </select>
          {hasSecondaryFilter && (
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={() => {
                setSearchQuery("");
                setProjectFilter("all");
              }}
            >
              Clear
            </button>
          )}
        </div>
      </div>

      <div ref={scrollContainerRef} className="wb-view-scroll">
        {!inbox ? (
          <InboxPending connected={connected} error={error} onRetry={onRefresh} />
        ) : filteredEntries.length === 0 ? (
          <div className="wb-empty-hero">
            <h3>
              {hasSecondaryFilter
                ? "No matching inbox items"
                : liveCounts.total > 0
                  ? "Nothing in this category"
                  : "Inbox zero"}
            </h3>
            <p className="wb-muted">
              {hasSecondaryFilter
                ? "No open inbox entries match your current search or project filter."
                : addressedCount > 0
                  ? `All clear — you addressed ${addressedCount} item${addressedCount === 1 ? "" : "s"} in this sweep.`
                  : "No items currently require attention in this category."}
            </p>
            {hasSecondaryFilter && (
              <button
                type="button"
                className="btn-secondary-sm"
                onClick={() => {
                  setSearchQuery("");
                  setProjectFilter("all");
                }}
              >
                Clear filters
              </button>
            )}
          </div>
        ) : viewMode === "triage" && focusedEntry ? (
          <div className="wb-triage-shell">
            <div className="wb-triage-bar">
              <div className="wb-triage-meta">
                <strong>
                  Item {clampedTriageIndex + 1} of {filteredEntries.length}
                </strong>
                {addressedCount > 0 && (
                  <span className="wb-pill-ok">{addressedCount} addressed</span>
                )}
                <span className="wb-meta-xs">Use [ / ] to skip · actions auto-advance</span>
              </div>
              <div className="wb-triage-nav">
                <button
                  type="button"
                  className="btn-secondary-sm"
                  disabled={filteredEntries.length <= 1}
                  onClick={() =>
                    setTriageIndex(
                      (clampedTriageIndex - 1 + filteredEntries.length) % filteredEntries.length
                    )
                  }
                >
                  ← Prev
                </button>
                <button
                  type="button"
                  className="btn-secondary-sm"
                  disabled={filteredEntries.length <= 1}
                  onClick={() =>
                    setTriageIndex((clampedTriageIndex + 1) % filteredEntries.length)
                  }
                >
                  Skip →
                </button>
              </div>
            </div>
            <div className="wb-triage-progress" aria-hidden="true">
              <div
                className="wb-triage-progress-fill"
                style={{ width: `${Math.max(4, progressPct)}%` }}
              />
            </div>

            <div className="wb-triage-card-wrap">{renderEntryCard(focusedEntry, true)}</div>

            {filteredEntries.length > 1 && (
              <div className="wb-triage-queue">
                <div className="wb-meta-xs" style={{ fontWeight: 700, marginBottom: 6 }}>
                  Up Next ({filteredEntries.length - 1} remaining)
                </div>
                <div className="wb-triage-queue-list">
                  {filteredEntries.map((item, idx) => {
                    if (idx === clampedTriageIndex) return null;
                    return (
                      <button
                        key={item.id}
                        type="button"
                        className={`wb-triage-queue-item sev-${item.severity}`}
                        onClick={() => setTriageIndex(idx)}
                      >
                        <span className={`wb-sev-badge sev-${item.severity}`}>
                          {item.severity}
                        </span>
                        {item.project_id && (
                          <span className="wb-pill-blue">{item.project_id}</span>
                        )}
                        <span className="wb-triage-queue-title">{item.title}</span>
                      </button>
                    );
                  })}
                </div>
              </div>
            )}
          </div>
        ) : (
          <>
            {pagedGridEntries.totalPages > 1 && (
              <nav
                className="wb-pagination-bar wb-pagination-card"
                aria-label="Inbox cards pages"
                data-testid="inbox-cards-pagination"
              >
                <span className="wb-meta-xs">
                  Showing {pagedGridEntries.startIndex + 1}–{pagedGridEntries.endIndex} of{" "}
                  {pagedGridEntries.totalCount} cards
                </span>
                <div className="wb-pagination-actions">
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    disabled={pagedGridEntries.page <= 1}
                    onClick={() => {
                      setCardsPage(pagedGridEntries.page - 1);
                      scrollCardsToTop();
                    }}
                  >
                    ← Prev
                  </button>
                  <span className="wb-meta-xs">
                    Page {pagedGridEntries.page} of {pagedGridEntries.totalPages}
                  </span>
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    disabled={pagedGridEntries.page >= pagedGridEntries.totalPages}
                    onClick={() => {
                      setCardsPage(pagedGridEntries.page + 1);
                      scrollCardsToTop();
                    }}
                  >
                    Next →
                  </button>
                </div>
              </nav>
            )}
            <div className="wb-inbox-grid">
              {pagedGridEntries.items.map((entry) => renderEntryCard(entry, false))}
            </div>
            {pagedGridEntries.totalPages > 1 && (
              <nav className="wb-pagination-bar wb-pagination-card" aria-label="Inbox cards pages footer">
                <span className="wb-meta-xs">
                  Showing {pagedGridEntries.startIndex + 1}–{pagedGridEntries.endIndex} of{" "}
                  {pagedGridEntries.totalCount} cards
                </span>
                <div className="wb-pagination-actions">
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    disabled={pagedGridEntries.page <= 1}
                    onClick={() => {
                      setCardsPage(pagedGridEntries.page - 1);
                      scrollCardsToTop();
                    }}
                  >
                    ← Prev
                  </button>
                  <span className="wb-meta-xs">
                    Page {pagedGridEntries.page} of {pagedGridEntries.totalPages}
                  </span>
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    disabled={pagedGridEntries.page >= pagedGridEntries.totalPages}
                    onClick={() => {
                      setCardsPage(pagedGridEntries.page + 1);
                      scrollCardsToTop();
                    }}
                  >
                    Next →
                  </button>
                </div>
              </nav>
            )}
          </>
        )}

        {(inbox?.curated_entries?.length ?? 0) > 0 && (
          <section className="wb-curated-drawer">
            <button
              type="button"
              className="wb-curated-drawer-toggle"
              onClick={() => setCuratedDrawerOpen((open) => !open)}
            >
              <span>
                {curatedDrawerOpen ? "▾" : "▸"} Curated by Steward (
                {inbox!.curated_entries!.length})
              </span>
              <span className="wb-meta-xs">
                Reversible — click Restore on any item to pin it back into your Inbox
              </span>
            </button>
            {curatedDrawerOpen && (
              <div className="wb-curated-list">
                {inbox!.curated_entries!.map((rec) => (
                  <div key={rec.entry_id} className="wb-curated-row">
                    <div className="wb-curated-row-main">
                      <div className="wb-chip-wrap">
                        <span className="wb-pill-steward">
                          {rec.decision_kind.replace(/_/g, " ")}
                        </span>
                        {rec.law_id && (
                          <span className="wb-pill-muted">Law: {rec.law_id}</span>
                        )}
                        <strong className="wb-curated-title">
                          {rec.original_title || rec.entry_id}
                        </strong>
                      </div>
                      <div className="wb-meta-xs">
                        {unwrapStewardText(rec.reason)} · {fmtTime(rec.updated_at)}
                      </div>
                    </div>
                    <button
                      type="button"
                      className="btn-secondary-sm"
                      disabled={restoringId === rec.entry_id}
                      onClick={() => void restoreCuratedEntry(rec.entry_id)}
                    >
                      {restoringId === rec.entry_id ? "Restoring…" : "↩ Restore"}
                    </button>
                  </div>
                ))}
              </div>
            )}
          </section>
        )}
      </div>
      <VoiceCallModal
        open={voiceModalOpen}
        onClose={() => setVoiceModalOpen(false)}
        onInboxChanged={() => {
          setOptimisticallyResolvedIds({});
          onRefresh();
        }}
        onNotify={onNotify}
      />
    </div>
  );
};
