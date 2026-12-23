import React, { useEffect, useMemo, useState } from "react";
import { normalizeQuestionMultiSelect, parseProductSpecChangeCard } from "@anvil/ui";
import { desktopApi } from "../ipc";
import type {
  BrowserHandoffSessionDto,
  ChatAsideAnchorDto,
  DesktopSnapshot,
  InboxActionDto,
  InboxAttentionLevel,
  InboxCategory,
  InboxEntryDto,
  PendingReplyItem,
  QuestionAnswerDto,
  QuestionPromptDto,
  ReconciliationStrategy,
  StructuredQuestionDto,
  WorkspaceSyncResolution,
} from "../types";
import { formatPendingReplySummary } from "../utils/pendingReply";
import { ChatMarkdown } from "./ChatMarkdown";
import { QuestionPromptCard } from "./QuestionPromptCard";

interface ExecutionInboxPaneProps {
  mode: "drawer" | "modal";
  snapshot: DesktopSnapshot;
  onSnapshot: (snap: DesktopSnapshot) => void;
  onExpandModal?: () => void;
  onCloseModal?: () => void;
  onSelectProject: (projectId: string) => void;
  onJumpToChat: (destination: string, messageId?: string | null) => void;
  onReplyInComposer: (item: PendingReplyItem) => void;
  onReplyPending: (item: PendingReplyItem, choice: string) => Promise<void>;
  onOpenHandoff: (session: BrowserHandoffSessionDto) => void;
  onOpenQuotas: () => void;
  onInspectDiff: (projectId: string, projectName: string) => void;
  onOpenIsoStudio: (opts?: { view?: string; projectId?: string }) => void;
  onOpenAside?: (anchor: ChatAsideAnchorDto) => void;
}

const CATEGORIES: Array<{ id: "all" | InboxCategory; label: string; short: string }> = [
  { id: "all", label: "All Attention", short: "All" },
  { id: "question_awaiting_answer", label: "Questions", short: "Questions" },
  { id: "blocked_agent", label: "Blocked", short: "Blocked" },
  { id: "failed_task", label: "Failed", short: "Failed" },
  { id: "conflicting_change", label: "Conflicts", short: "Conflicts" },
  { id: "completed_awaiting_inspection", label: "Awaiting Review", short: "Review" },
  { id: "decision_awaiting_approval", label: "Approvals", short: "Approvals" },
  { id: "agent_waiting_resources", label: "Resources", short: "Resources" },
];

function categoryLabel(cat: InboxCategory): string {
  return CATEGORIES.find((c) => c.id === cat)?.short ?? cat.replace(/_/g, " ");
}

function desktopAttentionBadge(level: InboxAttentionLevel): { dot: string; label: string } {
  switch (level) {
    case "decision_required":
      return { dot: "🔴", label: "Decision required" };
    case "review_recommended":
      return { dot: "🟠", label: "Review recommended" };
    default:
      return { dot: "🟢", label: "Informational" };
  }
}

function fmtTime(iso: string): string {
  try {
    return new Date(iso).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  } catch {
    return "";
  }
}

function synthesizeQuestionPrompt(
  entry: InboxEntryDto,
  snapshot: DesktopSnapshot
): QuestionPromptDto | null {
  const md = (entry.metadata ?? {}) as Record<string, unknown>;
  const answerAction = entry.actions.find((a) => a.kind === "answer_question");
  const promptId =
    String(md.prompt_id ?? answerAction?.payload?.prompt_id ?? "").trim() ||
    entry.id.replace(/^question:/, "");
  if (!promptId) return null;

  // Prefer the full live QuestionPromptDto from pending_replies if present.
  const matchedPending = snapshot.pending_replies.find(
    (pr) => pr.question_prompt?.prompt_id === promptId
  );
  if (matchedPending?.question_prompt && matchedPending.question_prompt.status === "pending") {
    return matchedPending.question_prompt;
  }

  const rawQuestions = Array.isArray(md.questions) ? md.questions : [];
  const questions: StructuredQuestionDto[] =
    rawQuestions.length > 0
      ? rawQuestions.map((raw, idx) => {
          const q = (raw ?? {}) as Record<string, unknown>;
          return {
            id: typeof q.id === "string" && q.id.trim() ? q.id : `q${idx + 1}`,
            header: typeof q.header === "string" ? q.header : null,
            question: typeof q.question === "string" ? q.question : entry.summary,
            options: Array.isArray(q.options)
              ? (q.options as Array<Record<string, unknown>>)
                  .map((o) => ({
                    label: String(o.label ?? o.id ?? ""),
                    description:
                      typeof o.description === "string" ? o.description : null,
                    recommended: Boolean(o.recommended),
                  }))
                  .filter((o) => o.label.length > 0)
              : [],
            multi_select: normalizeQuestionMultiSelect({
              multi_select: typeof q.multi_select === "boolean" ? q.multi_select : undefined,
              allow_multiple: typeof q.allow_multiple === "boolean" ? q.allow_multiple : undefined,
            }),
            allow_other: q.allow_other === undefined ? true : Boolean(q.allow_other),
            is_secret: Boolean(q.is_secret),
          };
        })
      : [
          {
            id: "q1",
            header: null,
            question: entry.summary,
            options: [],
            multi_select: false,
            allow_other: true,
            is_secret: false,
          },
        ];

  return {
    prompt_id: promptId,
    source:
      md.source === "builder_harness" ? "builder_harness" : "anvil_agent",
    title: entry.title,
    summary: entry.detail ?? null,
    project_id: entry.project_id ?? null,
    harness: typeof md.harness === "string" ? md.harness : null,
    worker_id: typeof md.worker_id === "string" ? md.worker_id : null,
    thread_id: typeof md.thread_id === "string" ? md.thread_id : null,
    destination:
      typeof md.destination === "string"
        ? md.destination
        : typeof answerAction?.payload?.destination === "string"
          ? answerAction.payload.destination
          : null,
    questions,
    status: "pending",
    created_at: entry.created_at,
    product_spec_change: parseProductSpecChangeCard(md.product_spec_change, {
      promptId,
      projectId: entry.project_id,
    }),
  };
}

function synthesizePendingReply(
  entry: InboxEntryDto,
  snapshot: DesktopSnapshot
): PendingReplyItem {
  const md = (entry.metadata ?? {}) as Record<string, unknown>;
  const messageId =
    String(md.message_id ?? "").trim() || entry.id.replace(/^pending_reply:/, "");
  const matched = snapshot.pending_replies.find((p) => p.message_id === messageId);
  if (matched) return matched;
  return {
    seq: 0,
    message_id: messageId,
    destination:
      typeof md.destination === "string" && md.destination.trim()
        ? md.destination
        : snapshot.active_destination || "local_chat",
    project_id: entry.project_id ?? null,
    kind: typeof md.kind === "string" ? md.kind : "clarify",
    title: entry.title,
    content: entry.detail || entry.summary,
    question: typeof md.question === "string" ? md.question : entry.summary,
    choices: Array.isArray(md.choices) ? md.choices.map(String).filter(Boolean) : [],
    question_prompt: null,
    created_at: entry.created_at,
    resolved: false,
  };
}

function resolveHandoffSession(
  entry: InboxEntryDto,
  payload: Record<string, unknown>,
  snapshot: DesktopSnapshot
): BrowserHandoffSessionDto | null {
  const sessionId =
    String(payload.session_id ?? entry.metadata?.session_id ?? "").trim() ||
    entry.id.replace(/^browser_handoff:/, "");
  const matched = snapshot.browser_handoffs.find((h) => h.session_id === sessionId);
  if (matched) return matched;
  const md = entry.metadata as unknown as Partial<BrowserHandoffSessionDto> | undefined;
  if (md && typeof md.session_id === "string" && md.session_id.trim()) {
    return {
      session_id: md.session_id,
      node_id: md.node_id ?? "local",
      node_label: md.node_label ?? "local",
      project_id: md.project_id ?? entry.project_id ?? null,
      backend: md.backend ?? "cua_driver",
      status: md.status ?? "waiting_for_user",
      title: md.title ?? entry.title,
      reason: md.reason ?? entry.summary,
      target_url: md.target_url ?? null,
      current_url: md.current_url ?? null,
      page_title: md.page_title ?? null,
      oauth_url: md.oauth_url ?? null,
      callback_port: md.callback_port ?? null,
      profile: md.profile ?? "default",
      cdp_port: md.cdp_port ?? null,
      interactive_stream: md.interactive_stream ?? true,
      completion_note: md.completion_note ?? null,
      created_at: md.created_at ?? entry.created_at,
      updated_at: md.updated_at ?? entry.created_at,
    };
  }
  return null;
}

export const ExecutionInboxPane: React.FC<ExecutionInboxPaneProps> = ({
  mode,
  snapshot,
  onSnapshot,
  onExpandModal,
  onCloseModal,
  onSelectProject,
  onJumpToChat,
  onReplyInComposer,
  onReplyPending,
  onOpenHandoff,
  onOpenQuotas,
  onInspectDiff,
  onOpenIsoStudio,
  onOpenAside,
}) => {
  const inbox = snapshot.execution_inbox ?? null;
  const [filter, setFilter] = useState<"all" | InboxCategory>("all");
  const [viewMode, setViewMode] = useState<"triage" | "list">("triage");
  const [triageIndex, setTriageIndex] = useState(0);
  const [addressedCount, setAddressedCount] = useState(0);
  const [busyEntryId, setBusyEntryId] = useState<string | null>(null);
  const [batchBusy, setBatchBusy] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [reopenOpenId, setReopenOpenId] = useState<string | null>(null);
  const [reopenDrafts, setReopenDrafts] = useState<Record<string, string>>({});
  const [replyDrafts, setReplyDrafts] = useState<Record<string, string>>({});
  const [expandedDetails, setExpandedDetails] = useState<Record<string, boolean>>({});
  const [expandedBundles, setExpandedBundles] = useState<Record<string, boolean>>({});
  const [curating, setCurating] = useState(false);
  const [curatedOpen, setCuratedOpen] = useState(false);
  const [restoringId, setRestoringId] = useState<string | null>(null);
  const [notice, setNotice] = useState<{ text: string; isError?: boolean } | null>(null);

  const entries = inbox?.entries ?? [];

  const filteredEntries = useMemo(() => {
    if (filter === "all") return entries;
    return entries.filter((e) => e.category === filter);
  }, [entries, filter]);

  const reviewableInFilter = useMemo(() => {
    const targets: Array<{ projectId: string; workItemId: string }> = [];
    const seen = new Set<string>();
    for (const e of filteredEntries) {
      if (e.category !== "completed_awaiting_inspection") continue;
      if (e.project_id && e.work_item_id) {
        const key = `${e.project_id}:${e.work_item_id}`;
        if (!seen.has(key)) {
          seen.add(key);
          targets.push({ projectId: e.project_id, workItemId: e.work_item_id });
        }
        continue;
      }
      const bundleAct = e.actions.find((a) => a.kind === "approve_bundle");
      const items = Array.isArray(bundleAct?.payload?.items)
        ? (bundleAct!.payload!.items as Array<{ project_id?: string; work_item_id?: string }>)
        : [];
      for (const it of items) {
        if (!it?.project_id || !it?.work_item_id) continue;
        const key = `${it.project_id}:${it.work_item_id}`;
        if (!seen.has(key)) {
          seen.add(key);
          targets.push({ projectId: String(it.project_id), workItemId: String(it.work_item_id) });
        }
      }
    }
    return targets;
  }, [filteredEntries]);

  const clampedIndex =
    filteredEntries.length === 0 ? 0 : Math.min(triageIndex, filteredEntries.length - 1);

  useEffect(() => {
    setTriageIndex(0);
  }, [filter]);

  // Clear stale notice gently after 4 seconds.
  useEffect(() => {
    if (!notice) return;
    const t = window.setTimeout(() => setNotice(null), 4000);
    return () => window.clearTimeout(t);
  }, [notice]);

  // Keyboard navigation (`[` / `]` or `Alt+Left` / `Alt+Right`) in Swift Triage mode.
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

  const refreshInbox = async () => {
    setRefreshing(true);
    try {
      const next = await desktopApi.refreshExecutionInbox();
      onSnapshot(next);
    } catch (err) {
      setNotice({
        text: `Refresh failed: ${err instanceof Error ? err.message : String(err)}`,
        isError: true,
      });
    } finally {
      setRefreshing(false);
    }
  };

  const runStewardCuration = async () => {
    if (curating) return;
    setCurating(true);
    try {
      const next = await desktopApi.triggerInboxCuration(true);
      onSnapshot(next);
      const summary = next.execution_inbox?.steward_status?.last_summary;
      setNotice({ text: summary || "Inbox Steward curation pass complete." });
    } catch (err) {
      setNotice({
        text: `Steward curation failed: ${err instanceof Error ? err.message : String(err)}`,
        isError: true,
      });
    } finally {
      setCurating(false);
    }
  };

  const restoreCuratedEntry = async (entryId: string) => {
    if (restoringId) return;
    setRestoringId(entryId);
    try {
      const next = await desktopApi.restoreInboxCuration(entryId);
      onSnapshot(next);
      setNotice({ text: "Restored entry to Inbox (pinned against Steward auto-hiding)." });
    } catch (err) {
      setNotice({
        text: `Restore failed: ${err instanceof Error ? err.message : String(err)}`,
        isError: true,
      });
    } finally {
      setRestoringId(null);
    }
  };

  const approveAllReviewed = async () => {
    if (reviewableInFilter.length === 0 || batchBusy) return;
    setBatchBusy(true);
    let okCount = 0;
    try {
      let lastSnap: DesktopSnapshot | null = null;
      for (const target of reviewableInFilter) {
        lastSnap = await desktopApi.acknowledgeWorkReview(
          target.projectId,
          target.workItemId,
          true,
          "Batch acknowledged from Desktop Inbox"
        );
        okCount += 1;
      }
      if (lastSnap) onSnapshot(lastSnap);
      if (okCount > 0) {
        setAddressedCount((c) => c + okCount);
        setNotice({ text: `Acknowledged ${okCount} completed item${okCount === 1 ? "" : "s"}.` });
      }
    } catch (err) {
      setNotice({
        text: `Batch acknowledge failed after ${okCount}: ${err instanceof Error ? err.message : String(err)}`,
        isError: true,
      });
      await refreshInbox();
    } finally {
      setBatchBusy(false);
    }
  };

  const handleAnswerQuestion = async (
    promptId: string,
    answers: QuestionAnswerDto[],
    destination?: string | null
  ) => {
    const next = await desktopApi.answerQuestion(promptId, answers, destination ?? null);
    onSnapshot(next);
    setAddressedCount((c) => c + 1);
    setNotice({ text: "Answer submitted." });
  };

  const handleDismissQuestion = async (promptId: string, reason?: string | null) => {
    const next = await desktopApi.dismissQuestion(
      promptId,
      reason ?? "Dismissed from Desktop Inbox"
    );
    onSnapshot(next);
    setAddressedCount((c) => c + 1);
    setNotice({ text: "Question dismissed." });
  };

  const executeAction = async (entry: InboxEntryDto, action: InboxActionDto) => {
    const p = (action.payload ?? {}) as Record<string, unknown>;
    setBusyEntryId(entry.id);
    setNotice(null);
    try {
      let updatedSnap: DesktopSnapshot | null = null;
      switch (action.kind) {
        case "open_browser_handoff": {
          const sess = resolveHandoffSession(entry, p, snapshot);
          if (sess) {
            onOpenHandoff(sess);
          } else {
            onOpenIsoStudio({ view: "inbox", projectId: entry.project_id ?? undefined });
          }
          return;
        }
        case "complete_browser_handoff": {
          const sid = String(p.session_id ?? entry.metadata?.session_id ?? "");
          updatedSnap = await desktopApi.completeHandoff(
            sid,
            "Completed from Desktop Inbox"
          );
          setNotice({ text: "Browser handoff marked complete." });
          break;
        }
        case "close_browser_handoff": {
          const sid = String(p.session_id ?? entry.metadata?.session_id ?? "");
          updatedSnap = await desktopApi.closeHandoff(sid);
          setNotice({ text: "Browser handoff closed." });
          break;
        }
        case "resolve_pending_reply": {
          const mid = String(p.message_id ?? entry.metadata?.message_id ?? "");
          updatedSnap = await desktopApi.resolvePendingReply(mid);
          setNotice({ text: "Pending reply resolved." });
          break;
        }
        case "open_chat_reply": {
          const dest = String(
            p.destination ?? entry.metadata?.destination ?? snapshot.active_destination
          );
          const mid = String(p.message_id ?? entry.metadata?.message_id ?? "");
          if (entry.id.startsWith("pending_reply:")) {
            onReplyInComposer(synthesizePendingReply(entry, snapshot));
          } else {
            onJumpToChat(dest, mid || null);
          }
          if (mode === "modal") onCloseModal?.();
          return;
        }
        case "retry_message": {
          const mid = String(p.message_id ?? entry.metadata?.message_id ?? "");
          const dest = p.destination
            ? String(p.destination)
            : entry.metadata?.destination
              ? String(entry.metadata.destination)
              : null;
          updatedSnap = await desktopApi.retryMessage(mid, dest);
          setNotice({ text: "Message retry requested." });
          break;
        }
        case "approve_work": {
          const pid = String(p.project_id ?? entry.project_id ?? "");
          const wid = String(p.work_item_id ?? entry.work_item_id ?? "");
          updatedSnap = await desktopApi.acknowledgeWorkReview(
            pid,
            wid,
            true,
            "Acknowledged from Desktop Inbox"
          );
          setNotice({ text: `Acknowledged ${wid}.` });
          break;
        }
        case "approve_bundle": {
          const items = Array.isArray(p.items)
            ? (p.items as Array<{ project_id?: string; work_item_id?: string }>)
            : [];
          let approved = 0;
          for (const item of items) {
            if (!item?.project_id || !item?.work_item_id) continue;
            updatedSnap = await desktopApi.acknowledgeWorkReview(
              String(item.project_id),
              String(item.work_item_id),
              true,
              "Bundle acknowledged from Desktop Inbox"
            );
            approved += 1;
          }
          setNotice({
            text: `Acknowledged ${approved} bundled work item${approved === 1 ? "" : "s"}.`,
          });
          break;
        }
        case "dismiss_bundle": {
          const ids = Array.isArray(p.entry_ids)
            ? (p.entry_ids as unknown[]).map(String).filter(Boolean)
            : [];
          for (const eid of ids) {
            updatedSnap = await desktopApi.dismissInboxEntry(eid, null, null);
          }
          setNotice({
            text: `Dismissed ${ids.length} bundled item${ids.length === 1 ? "" : "s"}.`,
          });
          break;
        }
        case "unbundle_entries": {
          const ids = Array.isArray(p.entry_ids)
            ? (p.entry_ids as unknown[]).map(String).filter(Boolean)
            : [];
          for (const eid of ids) {
            updatedSnap = await desktopApi.restoreInboxCuration(eid);
          }
          setNotice({
            text: `Expanded ${ids.length} bundled item${ids.length === 1 ? "" : "s"}.`,
          });
          break;
        }
        case "reopen_work": {
          if (reopenOpenId !== entry.id) {
            setReopenOpenId(entry.id);
            return;
          }
          const pid = String(p.project_id ?? entry.project_id ?? "");
          const wid = String(p.work_item_id ?? entry.work_item_id ?? "");
          const reason =
            (reopenDrafts[entry.id] ?? "").trim() ||
            "Evidence did not satisfy original request";
          updatedSnap = await desktopApi.reopenWorkItem(pid, wid, reason);
          setReopenOpenId(null);
          setReopenDrafts((prev) => ({ ...prev, [entry.id]: "" }));
          setNotice({ text: `Reopened ${wid}.` });
          break;
        }
        case "inspect_work": {
          const pid = String(p.project_id ?? entry.project_id ?? "");
          if (pid) {
            onOpenIsoStudio({ view: "factory", projectId: pid });
          }
          return;
        }
        case "cancel_work": {
          const pid = String(p.project_id ?? entry.project_id ?? "");
          const wid = String(p.work_item_id ?? entry.work_item_id ?? "");
          await desktopApi.cancelWork(pid, wid, "Cancelled from Desktop Inbox");
          updatedSnap = await desktopApi.refreshExecutionInbox();
          setNotice({ text: `Cancelled ${wid}.` });
          break;
        }
        case "resume_checkpoint": {
          const cid = String(p.checkpoint_id ?? "");
          updatedSnap = await desktopApi.resumeCheckpoint(cid);
          setNotice({ text: "Checkpoint resumed." });
          break;
        }
        case "resolve_conflict": {
          const cid = String(p.conflict_id ?? "");
          const resolution = String(
            p.resolution ?? "keep_destination"
          ) as WorkspaceSyncResolution;
          updatedSnap = await desktopApi.resolveWorkspaceSyncConflict(cid, resolution);
          setNotice({ text: "Workspace sync conflict resolved." });
          break;
        }
        case "open_conflicts_modal": {
          onOpenIsoStudio({ view: "inbox", projectId: entry.project_id ?? undefined });
          return;
        }
        case "reconcile_cluster": {
          const raw = String(p.strategy ?? "backup_and_adopt_leader");
          const strategy = (
            raw === "acknowledge_local" ? "acknowledge" : raw
          ) as ReconciliationStrategy;
          updatedSnap = await desktopApi.reconcileCluster(strategy);
          setNotice({ text: "Cluster reconciliation applied." });
          break;
        }
        case "approve_goal_dispatch": {
          const did = String(p.dispatch_id ?? "");
          await desktopApi.executeGoalDispatchNow(did);
          updatedSnap = await desktopApi.refreshExecutionInbox();
          setNotice({ text: "Goal dispatch approved and running." });
          break;
        }
        case "veto_goal_dispatch": {
          const did = String(p.dispatch_id ?? "");
          await desktopApi.vetoGoalDispatch(did, "Vetoed from Desktop Inbox");
          updatedSnap = await desktopApi.refreshExecutionInbox();
          setNotice({ text: "Goal dispatch vetoed." });
          break;
        }
        case "unpause_builder": {
          const pid = String(p.project_id ?? entry.project_id ?? "");
          updatedSnap = await desktopApi.setBuilderPaused(pid, false);
          setNotice({ text: `Resumed builder on ${pid}.` });
          break;
        }
        case "trigger_feeder": {
          const pid = String(p.project_id ?? entry.project_id ?? "");
          await desktopApi.triggerFeeder(pid);
          updatedSnap = await desktopApi.refreshExecutionInbox();
          setNotice({ text: `Nudged PM/feeder on ${pid}.` });
          break;
        }
        case "reassign_machine": {
          const pid = String(p.project_id ?? entry.project_id ?? "");
          const target = String(p.target_worker_id ?? "");
          if (!pid || !target) {
            onOpenIsoStudio({ view: "factory", projectId: pid || undefined });
            return;
          }
          updatedSnap = await desktopApi.executeIntervention({
            action: "reassign_machine",
            project_id: pid,
            work_item_id: entry.work_item_id ?? null,
            target_worker_id: target,
            harness: p.harness ? String(p.harness) : null,
          });
          setNotice({ text: `Reassigned ${pid} to ${target}.` });
          break;
        }
        case "open_resources_view": {
          onOpenQuotas();
          return;
        }
        case "ask_ops_disk_cleanup": {
          const nodeLabel = String(p.node_label ?? "local");
          await desktopApi.sendMessage(
            `Please run safe regenerable disk cache & untouched target/ cleanup on ${nodeLabel} and report before/after free GiB.`
          );
          updatedSnap = await desktopApi.dismissInboxEntry(entry.id, null, 7200);
          setNotice({ text: `Asked System Ops for safe disk cleanup on ${nodeLabel}.` });
          break;
        }
        case "dismiss_inbox_entry": {
          const entryId = String(p.entry_id ?? entry.id);
          const fp = p.fingerprint ? String(p.fingerprint) : null;
          const snooze =
            typeof p.snooze_secs === "number" && Number.isFinite(p.snooze_secs)
              ? p.snooze_secs
              : null;
          const customLabel =
            typeof p.dismiss_label === "string" && p.dismiss_label.trim()
              ? p.dismiss_label.trim()
              : null;
          updatedSnap = await desktopApi.dismissInboxEntry(entryId, fp, snooze);
          setNotice({
            text:
              customLabel ??
              (snooze
                ? `Snoozed for ${Math.max(1, Math.round(snooze / 3600))}h.`
                : "Dismissed."),
          });
          break;
        }
        default: {
          onOpenIsoStudio({
            view: "inbox",
            projectId: entry.project_id ?? undefined,
          });
          return;
        }
      }
      if (updatedSnap) onSnapshot(updatedSnap);
      setAddressedCount((c) => c + 1);
    } catch (err) {
      setNotice({
        text: err instanceof Error ? err.message : String(err),
        isError: true,
      });
    } finally {
      setBusyEntryId(null);
    }
  };

  const renderEntryCard = (entry: InboxEntryDto, focused = false) => {
    const busy = busyEntryId === entry.id;
    const isStructuredQuestion =
      entry.category === "question_awaiting_answer" &&
      entry.actions.some((a) => a.kind === "answer_question");
    const isPendingReply = !isStructuredQuestion && entry.id.startsWith("pending_reply:");

    if (isStructuredQuestion) {
      const prompt = synthesizeQuestionPrompt(entry, snapshot);
      if (prompt) {
        return (
          <div
            key={entry.id}
            className={`inbox-question-wrap ${focused ? "inbox-triage-focus" : ""}`}
          >
            <div className="inbox-question-nav">
              <div className="inbox-card-title-group">
                <span className={`inbox-sev-pill sev-${entry.severity}`}>
                  {entry.severity}
                </span>
                <span className="inbox-kind-pill">Question</span>
                {(entry.superseded_entry_ids?.length ?? 0) > 0 && (
                  <span className="inbox-steward-pill">
                    Merged +{entry.superseded_entry_ids!.length}
                  </span>
                )}
              </div>
              {prompt.destination && (
                <button
                  type="button"
                  className="btn-link-xs"
                  onClick={() => {
                    onJumpToChat(prompt.destination!, null);
                    if (mode === "modal") onCloseModal?.();
                  }}
                >
                  View in chat ↗
                </button>
              )}
            </div>
            {entry.curation_note && (
              <div className="inbox-steward-note">✦ {entry.curation_note}</div>
            )}
            <QuestionPromptCard
              prompt={prompt}
              onAnswer={handleAnswerQuestion}
              onDismiss={handleDismissQuestion}
              onSpecChangeResolved={(applied) => {
                setAddressedCount((c) => c + 1);
                setNotice({
                  text: applied ? "Applied to the Product Spec." : "Kept the current Product Spec.",
                });
              }}
              onSelectProject={(pid) => {
                onSelectProject(pid);
                if (mode === "modal") onCloseModal?.();
              }}
            />
          </div>
        );
      }
    }

    if (isPendingReply) {
      const pr = synthesizePendingReply(entry, snapshot);
      const summary = formatPendingReplySummary(pr, 300);
      const isExpanded = Boolean(expandedDetails[entry.id]);
      const hasRichDetails =
        Boolean(pr.content?.trim()) && pr.content.trim() !== summary.trim();
      const draftVal = replyDrafts[entry.id] ?? "";
      return (
        <article
          key={entry.id}
          className={`inbox-card sev-${entry.severity} ${focused ? "inbox-triage-focus" : ""}`}
        >
          <div className="inbox-card-head">
            <div className="inbox-card-title-group">
              <span className={`inbox-sev-pill sev-${entry.severity}`}>
                {entry.severity}
              </span>
              <span className="inbox-kind-pill">
                {pr.kind === "blocker" ? "Blocker" : "Reply Needed"}
              </span>
              {pr.project_id && (
                <button
                  type="button"
                  className="mono-chip"
                  onClick={() => {
                    onSelectProject(pr.project_id!);
                    if (mode === "modal") onCloseModal?.();
                  }}
                >
                  {pr.project_id}
                </button>
              )}
            </div>
            <button
              type="button"
              className="btn-link-xs"
              onClick={() => {
                onJumpToChat(pr.destination, pr.message_id);
                if (mode === "modal") onCloseModal?.();
              }}
            >
              View in chat ↗
            </button>
          </div>
          <div className="inbox-card-title">{pr.title || entry.title}</div>
          <p className="inbox-card-body">{summary}</p>
          {isExpanded && pr.content && (
            <div className="pending-banner-details">
              <ChatMarkdown content={pr.content} />
            </div>
          )}
          {(pr.choices ?? []).length > 0 && (
            <div className="inbox-card-actions">
              {(pr.choices ?? []).map((c, idx) => (
                <button
                  key={`${entry.id}-c-${idx}`}
                  type="button"
                  disabled={busy}
                  className={idx === 0 ? "btn-amber-sm" : "btn-ghost-xs"}
                  onClick={() => {
                    setBusyEntryId(entry.id);
                    void onReplyPending(pr, c)
                      .then(() => setAddressedCount((n) => n + 1))
                      .finally(() => setBusyEntryId(null));
                  }}
                >
                  {c}
                </button>
              ))}
            </div>
          )}
          <div className="work-item-steer" style={{ width: "100%" }}>
            <input
              type="text"
              className="mini-input"
              placeholder={
                (pr.choices ?? []).length > 0
                  ? "Or type custom answer…"
                  : "Type your answer…"
              }
              value={draftVal}
              onChange={(e) =>
                setReplyDrafts((prev) => ({ ...prev, [entry.id]: e.target.value }))
              }
              onKeyDown={(e) => {
                const txt = draftVal.trim();
                if (e.key === "Enter" && txt && !busy) {
                  setBusyEntryId(entry.id);
                  void onReplyPending(pr, txt)
                    .then(() => {
                      setReplyDrafts((prev) => ({ ...prev, [entry.id]: "" }));
                      setAddressedCount((n) => n + 1);
                    })
                    .finally(() => setBusyEntryId(null));
                }
              }}
            />
            <button
              type="button"
              className="btn-amber-sm"
              disabled={busy || !draftVal.trim()}
              onClick={() => {
                const txt = draftVal.trim();
                if (!txt) return;
                setBusyEntryId(entry.id);
                void onReplyPending(pr, txt)
                  .then(() => {
                    setReplyDrafts((prev) => ({ ...prev, [entry.id]: "" }));
                    setAddressedCount((n) => n + 1);
                  })
                  .finally(() => setBusyEntryId(null));
              }}
            >
              Send
            </button>
          </div>
          <div className="inbox-card-actions">
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={() => {
                onReplyInComposer(pr);
                if (mode === "modal") onCloseModal?.();
              }}
            >
              ↩ Reply in composer
            </button>
            {hasRichDetails && (
              <button
                type="button"
                className="btn-ghost-xs"
                onClick={() =>
                  setExpandedDetails((prev) => ({
                    ...prev,
                    [entry.id]: !prev[entry.id],
                  }))
                }
              >
                {isExpanded ? "Hide details" : "Details"}
              </button>
            )}
            <button
              type="button"
              className="btn-ghost-xs"
              disabled={busy}
              onClick={() =>
                void executeAction(entry, {
                  kind: "resolve_pending_reply",
                  label: "Dismiss",
                  payload: { message_id: pr.message_id },
                })
              }
            >
              Mark Resolved
            </button>
          </div>
        </article>
      );
    }

    const projectObj = entry.project_id
      ? snapshot.projects.find((p) => p.project_id === entry.project_id)
      : undefined;
    const bundledIds = entry.bundled_entry_ids ?? [];
    const supersededIds = entry.superseded_entry_ids ?? [];
    const bundleMembers = Array.isArray(
      (entry.metadata as Record<string, unknown> | undefined)?.bundle_members
    )
      ? ((entry.metadata as Record<string, unknown>).bundle_members as Array<
          Record<string, unknown>
        >)
      : [];
    const isBundleOpen = Boolean(expandedBundles[entry.id]);
    const isTechOpen = Boolean(expandedDetails[entry.id]);
    const brief = entry.operator_brief ?? null;
    const attn = brief ? desktopAttentionBadge(brief.attention_level) : null;
    const techBody = brief?.technical_details || entry.detail || null;
    const projectDisplay =
      projectObj?.name ||
      (typeof entry.metadata?.project_name === "string" && entry.metadata.project_name.trim()
        ? entry.metadata.project_name.trim()
        : entry.project_id);

    return (
      <article
        key={entry.id}
        className={`inbox-card sev-${entry.severity} ${brief ? `attn-${brief.attention_level}` : ""} ${focused ? "inbox-triage-focus" : ""}`}
      >
        <div className="inbox-card-head">
          <div className="inbox-card-title-group">
            {brief && attn ? (
              <span className={`inbox-attn-pill attn-${brief.attention_level}`}>
                {attn.dot} {attn.label}
              </span>
            ) : (
              <span className={`inbox-sev-pill sev-${entry.severity}`}>
                {entry.severity}
              </span>
            )}
            <span className="inbox-cat-pill">
              {entry.category === "completed_awaiting_inspection"
                ? "Completed"
                : categoryLabel(entry.category)}
            </span>
            {bundledIds.length > 0 && (
              <span className="inbox-steward-pill">Bundle · {bundledIds.length}</span>
            )}
            {supersededIds.length > 0 && (
              <span className="inbox-steward-pill">Merged +{supersededIds.length}</span>
            )}
            {entry.project_id && (
              <button
                type="button"
                className="mono-chip"
                onClick={() => {
                  onSelectProject(entry.project_id!);
                  if (mode === "modal") onCloseModal?.();
                }}
              >
                {projectDisplay}
              </button>
            )}
          </div>
          <span className="inbox-card-time">{fmtTime(entry.created_at)}</span>
        </div>

        <div className="inbox-card-title">{brief?.headline || entry.title}</div>
        {brief ? (
          <div className="inbox-op-brief">
            {brief.what_was_done && (
              <div className="inbox-op-brief-sec">
                <div className="inbox-op-brief-label">What was done?</div>
                <p className="inbox-card-body">{brief.what_was_done}</p>
              </div>
            )}
            {brief.why_it_matters && (
              <div className="inbox-op-brief-sec">
                <div className="inbox-op-brief-label">Why does it matter?</div>
                <p className="inbox-card-body">{brief.why_it_matters}</p>
              </div>
            )}
            {(brief.results?.length ?? 0) > 0 && (
              <div className="inbox-op-brief-sec">
                <div className="inbox-op-brief-label">Results</div>
                <ul className="inbox-op-brief-list">
                  {brief.results!.map((r, i) => (
                    <li key={i}>
                      <span>✅</span>
                      <span>{r}</span>
                    </li>
                  ))}
                </ul>
              </div>
            )}
            {(brief.risks?.length ?? 0) > 0 && (
              <div className="inbox-op-brief-sec">
                <div className="inbox-op-brief-label">Risks &amp; caveats</div>
                <ul className="inbox-op-brief-list is-risk">
                  {brief.risks!.map((r, i) => (
                    <li key={i}>
                      <span>⚠️</span>
                      <span>{r}</span>
                    </li>
                  ))}
                </ul>
              </div>
            )}
            {brief.attention_reason && attn && (
              <div className="inbox-op-brief-sec">
                <div className="inbox-op-brief-label">Requires your attention?</div>
                <div className={`inbox-op-brief-attn attn-${brief.attention_level}`}>
                  {attn.dot} {brief.attention_reason}
                </div>
              </div>
            )}
            {brief.whats_next && (
              <div className="inbox-op-brief-sec">
                <div className="inbox-op-brief-label">What&apos;s next?</div>
                <p className="inbox-card-body">{brief.whats_next}</p>
              </div>
            )}
          </div>
        ) : (
          <p className="inbox-card-body">{entry.summary}</p>
        )}
        {entry.curation_note && (
          <div className="inbox-steward-note">✦ {entry.curation_note}</div>
        )}
        {bundledIds.length > 0 && (
          <div className="inbox-bundle-box">
            <button
              type="button"
              className="inbox-bundle-toggle"
              onClick={() =>
                setExpandedBundles((prev) => ({ ...prev, [entry.id]: !prev[entry.id] }))
              }
            >
              {isBundleOpen ? "▾" : "▸"} Included items ({bundledIds.length})
            </button>
            {isBundleOpen && (
              <ul className="inbox-bundle-list">
                {bundleMembers.length > 0
                  ? bundleMembers.map((m, idx) => {
                      const mid = String(m.id ?? bundledIds[idx] ?? idx);
                      const mTitle = String(m.title ?? mid);
                      const mSummary = typeof m.summary === "string" ? m.summary : "";
                      return (
                        <li key={mid} className="inbox-bundle-member">
                          <strong>{mTitle}</strong>
                          {mSummary && <span>{mSummary}</span>}
                        </li>
                      );
                    })
                  : bundledIds.map((bid) => (
                      <li key={bid} className="inbox-bundle-member">
                        <span>{bid}</span>
                      </li>
                    ))}
              </ul>
            )}
          </div>
        )}
        {techBody && (
          <div className="inbox-tech-disclosure">
            <button
              type="button"
              className="inbox-bundle-toggle"
              onClick={() =>
                setExpandedDetails((prev) => ({ ...prev, [entry.id]: !prev[entry.id] }))
              }
            >
              {isTechOpen ? "▾ Hide technical details" : "▸ Technical details"}
            </button>
            {isTechOpen && (
              <pre className="inbox-tech-body">{techBody}</pre>
            )}
          </div>
        )}

        {reopenOpenId === entry.id && (
          <div className="work-item-steer" style={{ width: "100%" }}>
            <input
              type="text"
              className="mini-input"
              placeholder="Why reopen this work item?"
              value={reopenDrafts[entry.id] ?? ""}
              onChange={(e) =>
                setReopenDrafts((prev) => ({ ...prev, [entry.id]: e.target.value }))
              }
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  const reopenAct = entry.actions.find((a) => a.kind === "reopen_work");
                  if (reopenAct) void executeAction(entry, reopenAct);
                }
              }}
              autoFocus
            />
          </div>
        )}

        <div className="inbox-card-actions">
          {entry.actions.map((act, idx) => (
            <button
              key={`${act.kind}-${idx}`}
              type="button"
              disabled={busy}
              className={
                act.style === "primary"
                  ? "btn-amber-sm"
                  : act.style === "danger"
                    ? "btn-ghost-xs danger"
                    : "btn-ghost-xs"
              }
              onClick={() => void executeAction(entry, act)}
            >
              {act.kind === "reopen_work" && reopenOpenId === entry.id
                ? "Confirm Reopen"
                : act.label}
            </button>
          ))}
          {entry.category === "completed_awaiting_inspection" && projectObj && (
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={() => onInspectDiff(projectObj.project_id, projectObj.name)}
            >
              Files &amp; Diff
            </button>
          )}
          {onOpenAside && (
            <button
              type="button"
              className="btn-ghost-xs inbox-aside-btn"
              onClick={() =>
                onOpenAside({
                  kind:
                    entry.category === "conflicting_change"
                      ? "conflict"
                      : entry.category === "question_awaiting_answer"
                        ? "question"
                        : "inbox_entry",
                  entry_id: entry.id,
                  prompt_id:
                    typeof entry.metadata?.prompt_id === "string"
                      ? entry.metadata.prompt_id
                      : null,
                  project_id: entry.project_id ?? null,
                  title: entry.title,
                  excerpt: [entry.summary, entry.detail].filter(Boolean).join("\n\n").slice(0, 900),
                })
              }
              title="Open read-only Aside Advisor to inspect live state & code for this inbox card"
            >
              Aside
            </button>
          )}
        </div>
      </article>
    );
  };

  const focusedEntry = filteredEntries[clampedIndex] ?? null;
  const totalWithAddressed = filteredEntries.length + addressedCount;
  const progressPct =
    totalWithAddressed > 0 ? Math.round((addressedCount / totalWithAddressed) * 100) : 100;

  return (
    <div className={`exec-inbox-pane mode-${mode}`}>
      <div className="inbox-toolbar">
        <div className="inbox-mode-toggle" role="tablist" aria-label="Inbox triage mode">
          <button
            type="button"
            role="tab"
            aria-selected={viewMode === "triage"}
            className={`inbox-mode-btn ${viewMode === "triage" ? "active" : ""}`}
            onClick={() => setViewMode("triage")}
            title="Step through items one at a time ([ / ] to skip)"
          >
            Swift Triage
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={viewMode === "list"}
            className={`inbox-mode-btn ${viewMode === "list" ? "active" : ""}`}
            onClick={() => setViewMode("list")}
          >
            All ({entries.length})
          </button>
        </div>

        <div className="inbox-toolbar-right">
          {reviewableInFilter.length >= 2 && (
            <button
              type="button"
              className="btn-amber-sm"
              disabled={batchBusy}
              onClick={() => void approveAllReviewed()}
              title="Acknowledge all completed items in this view"
            >
              {batchBusy ? "Acknowledging…" : `✓ Acknowledge All (${reviewableInFilter.length})`}
            </button>
          )}
          <button
            type="button"
            className="btn-ghost-xs"
            disabled={curating || Boolean(inbox?.steward_status?.running)}
            onClick={() => void runStewardCuration()}
            title="Run LLM Inbox Steward now to deduplicate, clean up answered siblings, and bundle reviews"
          >
            {curating || inbox?.steward_status?.running ? "Curating…" : "✦ Curate"}
          </button>
          <button
            type="button"
            className="btn-ghost-xs"
            disabled={refreshing}
            onClick={() => void refreshInbox()}
            title="Refresh Execution Inbox"
          >
            {refreshing ? "…" : "↻"}
          </button>
          {mode === "drawer" && onExpandModal && (
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={onExpandModal}
              title="Open spacious Inbox Triage modal (Ctrl+I)"
            >
              ⤢ Focus
            </button>
          )}
        </div>
      </div>

      <div className="inbox-filter-bar" role="tablist" aria-label="Filter inbox categories">
        {CATEGORIES.map((cat) => {
          const count =
            cat.id === "all"
              ? inbox?.total_count ?? entries.length
              : inbox?.counts_by_category?.[cat.id] ??
                entries.filter((e) => e.category === cat.id).length;
          if (mode === "drawer" && cat.id !== "all" && count === 0 && filter !== cat.id) {
            return null;
          }
          return (
            <button
              key={cat.id}
              type="button"
              role="tab"
              aria-selected={filter === cat.id}
              className={`inbox-filter-pill ${filter === cat.id ? "active" : ""}`}
              onClick={() => setFilter(cat.id)}
            >
              <span>{mode === "modal" ? cat.label : cat.short}</span>
              {count > 0 && <span className="inbox-filter-count">{count}</span>}
            </button>
          );
        })}
      </div>

      {notice && (
        <div className={`inbox-notice-bar ${notice.isError ? "is-error" : ""}`}>
          {notice.text}
        </div>
      )}

      {inbox?.steward_status && (
        <div className="inbox-steward-strip">
          <span className="inbox-steward-pill">
            ✦ Steward · {inbox.steward_status.active_model || "default"}
          </span>
          <span className="inbox-steward-meta">
            {inbox.steward_status.total_passes} passes ·{" "}
            {inbox.steward_status.total_zero_llm_skips} 0-LLM skips ·{" "}
            {inbox.steward_status.active_curations_count} curated
          </span>
          {inbox.steward_status.last_summary && (
            <span className="inbox-steward-summary" title={inbox.steward_status.last_summary}>
              {inbox.steward_status.last_summary}
            </span>
          )}
        </div>
      )}

      {!inbox && snapshot.connection_phase === "connected" ? (
        <div className="drawer-empty">
          Loading Execution Inbox…{" "}
          <button
            type="button"
            className="btn-link-xs"
            onClick={() => void refreshInbox()}
          >
            Refresh
          </button>
        </div>
      ) : filteredEntries.length === 0 ? (
        <div className="inbox-zero-card">
          <div className="inbox-zero-icon">✓</div>
          <div className="inbox-zero-title">
            {filter === "all" ? "Inbox Zero" : "Category Clear"}
          </div>
          <p className="inbox-zero-sub">
            {addressedCount > 0
              ? `You addressed ${addressedCount} item${addressedCount === 1 ? "" : "s"} this session.`
              : filter === "all"
                ? "Nothing across your cluster requires your attention right now."
                : "No remaining items in this category."}
          </p>
          {filter !== "all" && entries.length > 0 && (
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={() => setFilter("all")}
            >
              Show all remaining ({entries.length})
            </button>
          )}
        </div>
      ) : viewMode === "triage" && focusedEntry ? (
        <div className={`inbox-triage-layout mode-${mode}`}>
          <div className="inbox-triage-main">
            <div className="inbox-triage-bar">
              <div className="inbox-triage-progress-wrap">
                <div className="inbox-triage-progress-label">
                  <span>
                    Item <strong>{clampedIndex + 1}</strong> of{" "}
                    <strong>{filteredEntries.length}</strong>
                  </span>
                  {addressedCount > 0 && (
                    <span className="inbox-addressed-pill">
                      {addressedCount} addressed
                    </span>
                  )}
                </div>
                <div className="inbox-triage-track" aria-hidden="true">
                  <div
                    className="inbox-triage-fill"
                    style={{ width: `${Math.max(progressPct, addressedCount > 0 ? 8 : 0)}%` }}
                  />
                </div>
              </div>
              <div className="inbox-triage-nav">
                <button
                  type="button"
                  className="btn-ghost-xs"
                  disabled={filteredEntries.length <= 1}
                  onClick={() =>
                    setTriageIndex(
                      (i) => (i - 1 + filteredEntries.length) % filteredEntries.length
                    )
                  }
                  title="Previous item ([)"
                >
                  ← Prev
                </button>
                <button
                  type="button"
                  className="btn-ghost-xs"
                  disabled={filteredEntries.length <= 1}
                  onClick={() =>
                    setTriageIndex((i) => (i + 1) % filteredEntries.length)
                  }
                  title="Skip to next item (])"
                >
                  Skip →
                </button>
              </div>
            </div>

            {renderEntryCard(focusedEntry, true)}
          </div>

          {filteredEntries.length > 1 && (
            <div className="inbox-triage-queue">
              <div className="drawer-subhead">
                Up Next ({filteredEntries.length - 1})
              </div>
              <div className="inbox-triage-queue-list">
                {filteredEntries.map((item, idx) => {
                  const isCurrent = idx === clampedIndex;
                  return (
                    <button
                      key={item.id}
                      type="button"
                      className={`inbox-queue-row sev-${item.severity} ${
                        isCurrent ? "active" : ""
                      }`}
                      onClick={() => setTriageIndex(idx)}
                    >
                      <span className="inbox-queue-idx">{idx + 1}</span>
                      <span className="inbox-queue-title">{item.title}</span>
                      {item.project_id && (
                        <span className="mono-chip">{item.project_id}</span>
                      )}
                    </button>
                  );
                })}
              </div>
            </div>
          )}
        </div>
      ) : (
        <div className="drawer-section-stack">
          {filteredEntries.map((entry) => renderEntryCard(entry, false))}
        </div>
      )}

      {(inbox?.curated_entries?.length ?? 0) > 0 && (
        <div className="inbox-curated-drawer">
          <button
            type="button"
            className="inbox-curated-toggle"
            onClick={() => setCuratedOpen((v) => !v)}
          >
            <span>
              {curatedOpen ? "▾" : "▸"} Curated by Steward ({inbox!.curated_entries!.length})
            </span>
            <span className="inbox-steward-meta">1-click Restore</span>
          </button>
          {curatedOpen && (
            <div className="inbox-curated-list">
              {inbox!.curated_entries!.map((rec) => (
                <div key={rec.entry_id} className="inbox-curated-row">
                  <div className="inbox-curated-main">
                    <div className="inbox-card-title-group">
                      <span className="inbox-steward-pill">
                        {rec.decision_kind.replace(/_/g, " ")}
                      </span>
                      <span className="inbox-curated-title">
                        {rec.original_title || rec.entry_id}
                      </span>
                    </div>
                    <div className="inbox-curated-reason">
                      {rec.reason}
                      {rec.law_id ? ` · Law: ${rec.law_id}` : ""}
                    </div>
                  </div>
                  <button
                    type="button"
                    className="btn-ghost-xs"
                    disabled={restoringId === rec.entry_id}
                    onClick={() => void restoreCuratedEntry(rec.entry_id)}
                  >
                    {restoringId === rec.entry_id ? "…" : "↩ Restore"}
                  </button>
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
};
