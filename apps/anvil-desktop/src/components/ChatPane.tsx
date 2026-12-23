import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  formatArtifactBytes,
  formatArtifactDuration,
  resolveArtifactUrl,
} from "@anvil/ui";
import { desktopApi } from "../ipc";
import type {
  BrowserHandoffSessionDto,
  ChatAsideAnchorDto,
  ChatAsideThreadDto,
  DesktopSnapshot,
  PendingReplyItem,
  QuestionAnswerDto,
  ReplyContextDto,
} from "../types";
import {
  AnvilBrandMark,
  ExternalLinkIcon,
  IsoCubeIcon,
  PanelLeftIcon,
  PanelRightIcon,
} from "./AnvilIcon";
import { ChatAsidePanel } from "./ChatAsidePanel";
import { ChatMarkdown } from "./ChatMarkdown";
import { OpsActivityTray } from "./OpsInlineCard";
import { GlobalPauseBanner, GlobalPauseButton, useGlobalPause } from "./GlobalPauseControls";
import { QuestionPromptCard } from "./QuestionPromptCard";
import { QueueReceiptCard } from "./QueueReceiptCard";
import {
  buildReplyContextFromMessage,
  buildReplyContextFromPending,
  formatPendingReplySummary,
  isPendingReplyCoveredByHandoff,
} from "../utils/pendingReply";

interface ChatPaneProps {
  snapshot: DesktopSnapshot;
  sidebarCollapsed: boolean;
  drawerOpen: boolean;
  replyTarget: ReplyContextDto | null;
  asideOpen: boolean;
  asideAnchor: ChatAsideAnchorDto | null;
  asideThreads: ChatAsideThreadDto[];
  activeAsideThreadId: string | null;
  asideDraftSeed?: { text: string; nonce: number } | null;
  jumpToMessageReq?: { messageId: string; nonce: number } | null;
  onSetReplyTarget: (ctx: ReplyContextDto | null) => void;
  onToggleAside: () => void;
  onOpenAside: (anchor?: ChatAsideAnchorDto | null) => void;
  onSelectAsideThread: (threadId: string | null) => void;
  onUpdateAsideAnchor: (anchor: ChatAsideAnchorDto | null) => void;
  onAsideThreadsChanged: (next: ChatAsideThreadDto[], activeId?: string | null) => void;
  onDraftFromAside: (text: string) => void;
  onExpandSidebar: () => void;
  onToggleDrawer: (tab?: "runs" | "projects" | "inbox") => void;
  onSendMessage: (content: string, replyContext?: ReplyContextDto | null) => Promise<void>;
  onRetryMessage: (messageId: string) => Promise<void>;
  onFlushBurst: () => Promise<void>;
  onLoadOlder: () => Promise<void>;
  onSelectWorker: (worker: string | null) => void;
  onResolvePending: (messageId: string) => Promise<void>;
  onReplyPending: (item: PendingReplyItem, choice: string) => Promise<void>;
  onOpenHandoff: (session: BrowserHandoffSessionDto) => void;
  onCompleteHandoff: (sessionId: string) => Promise<void>;
  onCancelOps: (execId: string) => Promise<void>;
  onOpenConnections: (tab?: "connections" | "pair" | "preferences") => void;
  onOpenIsoStudio: (opts?: { view?: string; projectId?: string }) => void;
  onReconnect: () => void;
  onSelectProject: (projectId: string) => void;
  onVetoGoalDispatch?: (dispatchId: string) => Promise<void>;
  onRunGoalDispatchNow?: (dispatchId: string) => Promise<void>;
  onAnswerQuestion: (
    promptId: string,
    answers: QuestionAnswerDto[],
    destination?: string | null
  ) => Promise<void>;
  onDismissQuestion: (promptId: string, reason?: string | null) => Promise<void>;
}

const STARTER_PROMPTS = [
  "Give me a status overview of all active projects and cluster nodes.",
  "What tasks are currently queued or waiting on me?",
  "Check subscription quotas and available cluster capacity.",
];

function formatMsgTime(ms: number): string {
  const d = new Date(ms);
  return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

export const ChatPane: React.FC<ChatPaneProps> = ({
  snapshot,
  sidebarCollapsed,
  drawerOpen,
  replyTarget,
  asideOpen,
  asideAnchor,
  asideThreads,
  activeAsideThreadId,
  asideDraftSeed,
  jumpToMessageReq,
  onSetReplyTarget,
  onToggleAside,
  onOpenAside,
  onSelectAsideThread,
  onUpdateAsideAnchor,
  onAsideThreadsChanged,
  onDraftFromAside,
  onExpandSidebar,
  onToggleDrawer,
  onSendMessage,
  onRetryMessage,
  onFlushBurst,
  onLoadOlder,
  onSelectWorker,
  onResolvePending,
  onReplyPending,
  onOpenHandoff,
  onCompleteHandoff,
  onCancelOps,
  onOpenConnections,
  onOpenIsoStudio,
  onReconnect,
  onSelectProject,
  onVetoGoalDispatch,
  onRunGoalDispatchNow,
  onAnswerQuestion,
  onDismissQuestion,
}) => {
  const [draftsByProfile, setDraftsByProfile] = useState<Record<string, string>>({});
  const globalPause = useGlobalPause(snapshot);
  const runtimeProfileKey = `${snapshot.health?.active_profile_id ?? snapshot.profile_catalog?.active_profile_id ?? "main"}:${snapshot.active_destination}`;
  const draft = draftsByProfile[runtimeProfileKey] ?? "";
  const setDraft = (next: string) =>
    setDraftsByProfile((prev) => ({ ...prev, [runtimeProfileKey]: next }));

  useEffect(() => {
    if (!asideDraftSeed?.text) return;
    setDraftsByProfile((prev) => ({
      ...prev,
      [runtimeProfileKey]: prev[runtimeProfileKey]?.trim()
        ? `${prev[runtimeProfileKey]}\n\n${asideDraftSeed.text}`
        : asideDraftSeed.text,
    }));
    textareaRef.current?.focus();
  }, [asideDraftSeed?.nonce]);
  const [sending, setSending] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [expandedPendingIds, setExpandedPendingIds] = useState<Record<string, boolean>>({});
  const [highlightedMsgId, setHighlightedMsgId] = useState<string | null>(null);
  const highlightTimerRef = useRef<number | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const streamContentRef = useRef<HTMLDivElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const stickToBottomRef = useRef(true);
  const pendingSendScrollRef = useRef(false);
  const prevDestRef = useRef(snapshot.active_destination);
  const prevProfileIdRef = useRef(
    snapshot.health?.active_profile_id ?? snapshot.profile_catalog?.active_profile_id ?? ""
  );
  const prevMsgCountRef = useRef(0);
  const prevFirstMsgIdRef = useRef<string | null>(null);
  const prevLastMsgIdRef = useRef<string | null>(null);
  const prependAnchorRef = useRef<{ scrollHeight: number; scrollTop: number } | null>(null);

  const activeChat = snapshot.chats.find((c) => c.destination === snapshot.active_destination);
  const activeProfile = snapshot.profiles.find((p) => p.id === snapshot.active_profile_id);
  const studioUrlLabel = activeProfile?.resolved_studio_url || "http://127.0.0.1:4177/";
  const chatTitle = activeChat?.title || (snapshot.active_destination === "local_chat" ? "Main Chat" : snapshot.active_destination);

  const waitingHandoffs = useMemo(
    () => snapshot.browser_handoffs.filter((h) => h.status === "waiting_for_user"),
    [snapshot.browser_handoffs]
  );

  const supersededStatusByKey = useMemo(() => {
    const map = new Map<string, string>();
    for (const msg of snapshot.messages ?? []) {
      for (const w of msg.widgets ?? []) {
        if (w.widget === "queue_receipt" && w.supersedes_key) {
          map.set(w.supersedes_key, w.status.toLowerCase());
        }
      }
    }
    return map;
  }, [snapshot.messages]);

  const liveGoalDispatchStatusById = useMemo(() => {
    const map = new Map<string, string>();
    for (const d of snapshot.goals_overview?.dispatches ?? []) {
      map.set(d.id, d.status);
    }
    return map;
  }, [snapshot.goals_overview]);

  const inlineOpenPromptIds = useMemo(() => {
    const ids = new Set<string>();
    for (const msg of snapshot.messages ?? []) {
      for (const w of msg.widgets ?? []) {
        if (w.widget === "question_prompt" && w.status === "pending") {
          ids.add(w.prompt_id);
        }
      }
    }
    return ids;
  }, [snapshot.messages]);

  const pendingForActiveChat = useMemo(
    () =>
      snapshot.pending_replies.filter(
        (p) =>
          p.destination === snapshot.active_destination &&
          !(p.question_prompt && inlineOpenPromptIds.has(p.question_prompt.prompt_id)) &&
          !isPendingReplyCoveredByHandoff(p, waitingHandoffs)
      ),
    [snapshot.pending_replies, snapshot.active_destination, inlineOpenPromptIds, waitingHandoffs]
  );

  const loadedMessageIds = useMemo(
    () => new Set((snapshot.messages ?? []).map((m) => m.id)),
    [snapshot.messages]
  );

  const jumpToMessage = (messageId: string) => {
    const target = document.getElementById(`chat-msg-${messageId}`);
    if (!target) return;
    stickToBottomRef.current = false;
    target.scrollIntoView({ behavior: "smooth", block: "center" });
    setHighlightedMsgId(messageId);
    if (highlightTimerRef.current !== null) {
      window.clearTimeout(highlightTimerRef.current);
    }
    highlightTimerRef.current = window.setTimeout(() => {
      setHighlightedMsgId((cur) => (cur === messageId ? null : cur));
      highlightTimerRef.current = null;
    }, 2400);
  };

  useEffect(() => {
    if (!jumpToMessageReq?.messageId) return;
    const id = jumpToMessageReq.messageId;
    const timer = window.setTimeout(() => jumpToMessage(id), 60);
    return () => window.clearTimeout(timer);
  }, [jumpToMessageReq]);

  useEffect(() => {
    if (replyTarget) {
      textareaRef.current?.focus({ preventScroll: true });
    }
  }, [replyTarget]);

  useEffect(() => {
    return () => {
      if (highlightTimerRef.current !== null) {
        window.clearTimeout(highlightTimerRef.current);
      }
    };
  }, []);

  const workerOptions = useMemo(() => {
    const opts: Array<{ value: string; label: string }> = [
      { value: "", label: "Auto (Leader)" },
    ];
    if (snapshot.cluster) {
      opts.push({
        value: snapshot.cluster.self_node.node_id,
        label: `${snapshot.cluster.self_node.label} (this daemon)`,
      });
      for (const peer of snapshot.cluster.peers ?? []) {
        opts.push({
          value: peer.node_id,
          label: `${peer.label}${peer.online ? "" : " (offline)"}`,
        });
      }
    }
    return opts;
  }, [snapshot.cluster]);

  const activeProfileKey =
    snapshot.health?.active_profile_id ?? snapshot.profile_catalog?.active_profile_id ?? "";

  const handleChatScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    if (pendingSendScrollRef.current) {
      stickToBottomRef.current = true;
      return;
    }
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    stickToBottomRef.current = distFromBottom <= 80;
  };

  // Synchronously position chat scroll BEFORE browser paint:
  // - Pins to bottom on initial hydration, chat/profile switches, and new arrivals while following
  // - Preserves exact scroll anchor when older history is prepended via "Load earlier messages"
  // - Never paints a frame at scrollTop = 0 before jumping to bottom
  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el) return;

    const msgs = snapshot.messages;
    const curCount = msgs.length;
    const curFirstId = curCount > 0 ? msgs[0].id : null;
    const curLastId = curCount > 0 ? msgs[curCount - 1].id : null;

    const prevDest = prevDestRef.current;
    const prevProfile = prevProfileIdRef.current;
    const prevCount = prevMsgCountRef.current;
    const prevFirstId = prevFirstMsgIdRef.current;
    const prevLastId = prevLastMsgIdRef.current;

    const destChanged = prevDest !== snapshot.active_destination;
    const profileChanged =
      prevProfile.length > 0 && activeProfileKey.length > 0 && prevProfile !== activeProfileKey;

    prevDestRef.current = snapshot.active_destination;
    if (activeProfileKey.length > 0) {
      prevProfileIdRef.current = activeProfileKey;
    }
    prevMsgCountRef.current = curCount;
    prevFirstMsgIdRef.current = curFirstId;
    prevLastMsgIdRef.current = curLastId;

    if (destChanged || profileChanged) {
      prependAnchorRef.current = null;
      stickToBottomRef.current = true;
      el.scrollTop = el.scrollHeight;
      return;
    }

    // Preserve viewport anchor when older messages are prepended above the current window
    if (
      curCount > prevCount &&
      prevCount > 0 &&
      curFirstId !== prevFirstId &&
      curLastId === prevLastId
    ) {
      const anchor = prependAnchorRef.current;
      prependAnchorRef.current = null;
      if (anchor) {
        const delta = el.scrollHeight - anchor.scrollHeight;
        if (delta > 0) {
          el.scrollTop = anchor.scrollTop + delta;
        }
        return;
      }
    }
    prependAnchorRef.current = null;

    const appendedNewTail = curCount > prevCount || curLastId !== prevLastId;
    if (pendingSendScrollRef.current && appendedNewTail) {
      pendingSendScrollRef.current = false;
      stickToBottomRef.current = true;
      el.scrollTop = el.scrollHeight;
      return;
    }

    if ((prevCount === 0 && curCount > 0) || stickToBottomRef.current) {
      stickToBottomRef.current = true;
      el.scrollTop = el.scrollHeight;
    }
  }, [snapshot.messages, snapshot.active_destination, activeProfileKey]);

  // Keep bottom pinned when viewport or message content resizes (e.g. Ops tray, pending strip, cards)
  useEffect(() => {
    const el = scrollRef.current;
    const content = streamContentRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => {
      if (stickToBottomRef.current && scrollRef.current) {
        scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
      }
    });
    ro.observe(el);
    if (content) ro.observe(content);
    return () => ro.disconnect();
  }, []);

  // Focus composer when switching chats without disturbing scroll position
  useEffect(() => {
    textareaRef.current?.focus({ preventScroll: true });
  }, [snapshot.active_destination]);

  // Auto-grow composer textarea
  useEffect(() => {
    const ta = textareaRef.current;
    if (!ta) return;
    ta.style.height = "auto";
    ta.style.height = `${Math.min(200, Math.max(44, ta.scrollHeight))}px`;
  }, [draft]);

  const submitDraft = async (overrideText?: string) => {
    const text = (overrideText ?? draft).trim();
    if (!text || sending) return;
    const activeReply = overrideText === undefined ? replyTarget : null;
    stickToBottomRef.current = true;
    pendingSendScrollRef.current = true;
    if (scrollRef.current) {
      scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
    }
    setSending(true);
    setSendError(null);
    if (overrideText === undefined) {
      setDraft("");
      onSetReplyTarget(null);
    }
    try {
      await onSendMessage(text, activeReply);
      if (scrollRef.current) {
        stickToBottomRef.current = true;
        scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
      }
    } catch (err) {
      pendingSendScrollRef.current = false;
      setSendError(String(err));
      if (activeReply) onSetReplyTarget(activeReply);
    } finally {
      pendingSendScrollRef.current = false;
      setSending(false);
      textareaRef.current?.focus({ preventScroll: true });
    }
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (snapshot.preferences.send_on_enter && e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void submitDraft();
    } else if (!snapshot.preferences.send_on_enter && e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      void submitDraft();
    }
  };

  const handleLoadOlder = async () => {
    const el = scrollRef.current;
    if (el) {
      prependAnchorRef.current = {
        scrollHeight: el.scrollHeight,
        scrollTop: el.scrollTop,
      };
    }
    setLoadingOlder(true);
    try {
      await onLoadOlder();
    } catch (err) {
      prependAnchorRef.current = null;
      throw err;
    } finally {
      setLoadingOlder(false);
    }
  };

  const activityPill = (() => {
    switch (snapshot.activity.state) {
      case "buffering":
        return {
          tone: "amber",
          text: `Buffering ${snapshot.activity.count} msg${snapshot.activity.count === 1 ? "" : "s"}`,
        };
      case "thinking":
        return {
          tone: "emerald",
          text: snapshot.activity.summary || "Thinking…",
        };
      case "composing":
        return { tone: "emerald", text: "Composing reply…" };
      default:
        if (snapshot.attention.active_run_count > 0) {
          return {
            tone: "emerald",
            text: `${snapshot.attention.active_run_count} active ${
              snapshot.attention.active_run_count === 1 ? "run" : "runs"
            }`,
          };
        }
        return null;
    }
  })();

  return (
    <main className="chat-pane">
      <header className="chat-header">
        <div className="chat-header-left">
          {sidebarCollapsed && (
            <button
              type="button"
              className="icon-btn"
              onClick={onExpandSidebar}
              title="Show sidebar (Ctrl+B)"
              aria-label="Show sidebar"
            >
              <PanelLeftIcon size={16} />
            </button>
          )}
          <h1 className="chat-title">{chatTitle}</h1>
          {snapshot.health?.llm_model && (
            <span className="chat-model-tag" title={`Provider: ${snapshot.health.llm_provider}`}>
              {snapshot.health.llm_model}
            </span>
          )}
        </div>

        <div className="chat-header-right">
          {activityPill && (
            <button
              type="button"
              className={`header-activity-pill tone-${activityPill.tone}`}
              onClick={() => onToggleDrawer("runs")}
            >
              <span className={`pulse-dot tone-${activityPill.tone}`} />
              <span>{activityPill.text}</span>
            </button>
          )}

          <GlobalPauseButton controller={globalPause} />

          <select
            className="worker-select"
            value={snapshot.selected_worker ?? ""}
            onChange={(e) => onSelectWorker(e.target.value || null)}
            title="Target execution node for new messages"
            aria-label="Target execution node"
          >
            {workerOptions.map((opt) => (
              <option key={opt.value || "auto"} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </select>

          <button
            type="button"
            className={`aside-toggle-btn ${asideOpen ? "active" : ""}`}
            onClick={onToggleAside}
            title="Open Aside Advisor right in chat (Ctrl+/) — omniscient read-only side discussion"
          >
            <span className="aside-toggle-dot" aria-hidden="true" />
            <span>Aside</span>
            {asideThreads.length > 0 && (
              <span className="aside-toggle-badge">{asideThreads.length}</span>
            )}
          </button>

          <button
            type="button"
            className="studio-launch-btn"
            onClick={() => onOpenIsoStudio()}
            title={`Launch Iso Studio in browser (${studioUrlLabel}) · Ctrl+Shift+O`}
          >
            <IsoCubeIcon size={14} />
            <span>Iso Studio</span>
            <ExternalLinkIcon size={11} className="studio-launch-ext" />
          </button>

          <button
            type="button"
            className={`drawer-toggle-btn ${drawerOpen ? "active" : ""}`}
            onClick={() => onToggleDrawer()}
            title="Toggle Runs & Projects drawer (Ctrl+.)"
          >
            <PanelRightIcon size={15} />
            {snapshot.attention.total_attention_count > 0 && (
              <span className="drawer-badge amber">
                {snapshot.attention.total_attention_count}
              </span>
            )}
          </button>
        </div>
      </header>

      {snapshot.connection_phase !== "connected" && (
        <div className={`connection-banner phase-${snapshot.connection_phase}`}>
          <div className="connection-banner-text">
            {snapshot.connection_phase === "auth_failed" ? (
              <>
                <strong>Pairing required.</strong>{" "}
                {snapshot.last_error || "This daemon requires a paired device token."}
              </>
            ) : snapshot.connection_phase === "connecting" ? (
              <span>Connecting to Anvil daemon…</span>
            ) : (
              <>
                <strong>Daemon offline.</strong>{" "}
                {snapshot.last_error || "Retrying connection automatically…"}
              </>
            )}
          </div>
          <div className="connection-banner-actions">
            {snapshot.connection_phase === "auth_failed" ? (
              <button
                type="button"
                className="btn-primary-xs"
                onClick={() => onOpenConnections("pair")}
              >
                Pair Device…
              </button>
            ) : (
              <button type="button" className="btn-ghost-xs" onClick={onReconnect}>
                Retry
              </button>
            )}
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={() => onOpenConnections("connections")}
            >
              Switch Daemon
            </button>
          </div>
        </div>
      )}

      <GlobalPauseBanner controller={globalPause} />

      {waitingHandoffs.length > 0 && (
        <div className="handoff-banner-wrap">
          <div className="chat-column">
            {waitingHandoffs.map((h) => (
              <div key={h.session_id} className="handoff-banner">
                <div className="handoff-banner-info">
                  <div className="handoff-banner-title-row">
                    <span className="needs-you-dot" />
                    <span className="handoff-banner-title">{h.title}</span>
                    {h.project_id && (
                      <button
                        type="button"
                        className="mono-chip handoff-project-chip"
                        onClick={() => onSelectProject(h.project_id!)}
                        title={`Inspect project ${h.project_id}`}
                      >
                        {h.project_id}
                      </button>
                    )}
                    <span className="mono-chip">{h.node_label}</span>
                  </div>
                  <div className="handoff-banner-reason">{h.reason}</div>
                </div>
                <div className="handoff-banner-actions">
                  <button
                    type="button"
                    className="btn-amber-sm"
                    onClick={() => onOpenHandoff(h)}
                  >
                    Open Live Browser
                  </button>
                  <button
                    type="button"
                    className="btn-ghost-sm"
                    onClick={() => void onCompleteHandoff(h.session_id)}
                  >
                    Done — Resume
                  </button>
                </div>
              </div>
            ))}
          </div>
        </div>
      )}

      <div className={`chat-body-split ${asideOpen ? "with-aside" : ""}`}>
        <div className="chat-main-column">
      <div ref={scrollRef} className="chat-scroll-area" onScroll={handleChatScroll}>
        <div ref={streamContentRef} className="chat-column">
          {snapshot.has_more_history && (
            <div className="load-older-row">
              <button
                type="button"
                className="btn-ghost-sm"
                disabled={loadingOlder}
                onClick={() => void handleLoadOlder()}
              >
                {loadingOlder ? "Loading earlier messages…" : "Load earlier messages"}
              </button>
            </div>
          )}

          {snapshot.messages.length === 0 ? (
            <div className="empty-chat-hero">
              <AnvilBrandMark size={44} />
              <h2 className="empty-chat-heading">Ready when you are.</h2>
              <p className="empty-chat-sub">
                Direct your projects, steer builders across nodes, or inspect what needs your
                attention.
              </p>
              <div className="starter-grid">
                {STARTER_PROMPTS.map((prompt) => (
                  <button
                    key={prompt}
                    type="button"
                    className="starter-card"
                    onClick={() => void submitDraft(prompt)}
                  >
                    {prompt}
                  </button>
                ))}
              </div>
            </div>
          ) : (
            <div className="message-stream">
              {snapshot.messages.map((msg) => {
                const isUser = msg.sender_kind === "user";
                return (
                  <article
                    key={msg.id}
                    id={`chat-msg-${msg.id}`}
                    className={`msg-row ${isUser ? "is-user" : "is-assistant"} delivery-${msg.delivery_state}${
                      highlightedMsgId === msg.id ? " is-highlighted" : ""
                    }`}
                  >
                    {isUser ? (
                      <div className="user-bubble-wrap">
                        {msg.reply_context && (
                          <div
                            className={`user-reply-ref ${
                              msg.reply_context.reply_to_message_id &&
                              loadedMessageIds.has(msg.reply_context.reply_to_message_id)
                                ? "is-clickable"
                                : ""
                            }`}
                            onClick={() => {
                              if (
                                msg.reply_context?.reply_to_message_id &&
                                loadedMessageIds.has(msg.reply_context.reply_to_message_id)
                              ) {
                                jumpToMessage(msg.reply_context.reply_to_message_id);
                              }
                            }}
                            title={
                              msg.reply_context.question_preview ||
                              msg.reply_context.question_title ||
                              "Answered question"
                            }
                          >
                            <span className="reply-ref-icon" aria-hidden="true">
                              ↩
                            </span>
                            {msg.reply_context.project_id && (
                              <button
                                type="button"
                                className="reply-ref-project"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  onSelectProject(msg.reply_context!.project_id!);
                                }}
                              >
                                {msg.reply_context.project_id}
                              </button>
                            )}
                            {msg.reply_context.question_title && (
                              <span className="reply-ref-title">
                                {msg.reply_context.question_title}
                              </span>
                            )}
                            {msg.reply_context.question_preview &&
                              msg.reply_context.question_preview !==
                                msg.reply_context.question_title && (
                                <span className="reply-ref-preview">
                                  {msg.reply_context.question_preview}
                                </span>
                              )}
                          </div>
                        )}
                        <div className="user-bubble">{msg.content}</div>
                        <div className="msg-meta-row user">
                          {msg.delivery_state === "sending" && <span>Sending…</span>}
                          {msg.delivery_state === "failed" && (
                            <button
                              type="button"
                              className="retry-link"
                              onClick={() => void onRetryMessage(msg.id)}
                            >
                              Failed · Retry
                            </button>
                          )}
                          {msg.delivery_state === "sent" && msg.processing_error ? (
                            <div style={{ display: "flex", flexDirection: "column", gap: 3, alignItems: "flex-end" }}>
                              <span style={{ color: "#f87171", fontSize: 12 }}>
                                Processing failed{msg.failed_stage ? ` (${msg.failed_stage})` : ""}:{" "}
                                {msg.processing_error}
                              </span>
                              {msg.actionable_hint && (
                                <span style={{ fontSize: 11, opacity: 0.8 }}>{msg.actionable_hint}</span>
                              )}
                              {msg.retryable !== false && (
                                <button
                                  type="button"
                                  className="retry-link"
                                  onClick={() => void onRetryMessage(msg.id)}
                                >
                                  Retry (no duplicate)
                                </button>
                              )}
                            </div>
                          ) : msg.delivery_state === "sent" ? (
                            <>
                              <button
                                type="button"
                                className="msg-aside-btn"
                                onClick={() =>
                                  onOpenAside({
                                    kind: "message",
                                    message_id: msg.id,
                                    project_id: msg.project_id ?? null,
                                    title: "Discuss your message",
                                    excerpt: msg.content.slice(0, 600),
                                  })
                                }
                                title="Discuss this message in a read-only Aside"
                              >
                                Aside
                              </button>
                              <span>{formatMsgTime(msg.created_at_ms)}</span>
                            </>
                          ) : null}
                        </div>
                      </div>
                    ) : (
                      <div className="assistant-block">
                        <div className="assistant-body">
                          <ChatMarkdown content={msg.content} />
                        </div>

                        {(msg.widgets ?? []).length > 0 && (
                          <div className="assistant-widgets">
                            {(msg.widgets ?? []).map((w) =>
                              w.widget === "queue_receipt" ? (
                                <QueueReceiptCard
                                  key={w.receipt_key}
                                  receipt={w}
                                  supersededByStatus={supersededStatusByKey.get(w.receipt_key)}
                                  onSelectProject={onSelectProject}
                                />
                              ) : w.widget === "goal_dispatch_notice" ? (() => {
                                const liveStatus =
                                  liveGoalDispatchStatusById.get(w.dispatch_id) ?? w.status;
                                const isPending =
                                  liveStatus === "pending_veto" ||
                                  liveStatus === "awaiting_approval";
                                const statusLabel =
                                  liveStatus === "pending_veto"
                                    ? "Pending veto"
                                    : liveStatus === "awaiting_approval"
                                    ? "Awaiting approval"
                                    : liveStatus === "vetoed"
                                    ? "Stopped / Vetoed"
                                    : liveStatus === "dispatched"
                                    ? "Dispatched"
                                    : liveStatus === "completed"
                                    ? "✓ Completed"
                                    : liveStatus === "failed"
                                    ? "Failed"
                                    : liveStatus;
                                return (
                                  <div
                                    key={w.dispatch_id}
                                    className="queue-receipt-card"
                                    style={{
                                      borderColor: isPending
                                        ? "#f59e0b"
                                        : liveStatus === "completed"
                                        ? "#22c55e"
                                        : liveStatus === "dispatched"
                                        ? "#38bdf8"
                                        : undefined,
                                    }}
                                    role="status"
                                  >
                                    <div className="queue-receipt-head">
                                      <span className="queue-receipt-project-btn">
                                        Quota Strategist · {w.goal_title}
                                      </span>
                                      <span className="receipt-pill">{statusLabel}</span>
                                    </div>
                                    <div className="queue-receipt-goal">
                                      {w.title} → {w.project_id}
                                    </div>
                                    {w.rationale && (
                                      <div className="queue-receipt-understood">{w.rationale}</div>
                                    )}
                                    <div className="queue-receipt-foot" style={{ gap: 8 }}>
                                      <span className="queue-receipt-next">
                                        {w.provider} · {w.required_harness}
                                        {w.remaining_percent_label
                                          ? ` · ${w.remaining_percent_label}`
                                          : ""}
                                        {w.reset_countdown_label
                                          ? ` · resets in ${w.reset_countdown_label}`
                                          : ""}
                                      </span>
                                      {isPending && (
                                        <span style={{ display: "inline-flex", gap: 6, marginLeft: "auto" }}>
                                          {onVetoGoalDispatch && (
                                            <button
                                              type="button"
                                              className="btn-ghost-sm"
                                              style={{ color: "#ef4444" }}
                                              onClick={() => void onVetoGoalDispatch(w.dispatch_id)}
                                            >
                                              Stop / Veto
                                            </button>
                                          )}
                                          {onRunGoalDispatchNow && (
                                            <button
                                              type="button"
                                              className="btn-primary-sm"
                                              onClick={() => void onRunGoalDispatchNow(w.dispatch_id)}
                                            >
                                              Run Now
                                            </button>
                                          )}
                                        </span>
                                      )}
                                    </div>
                                  </div>
                                );
                              })() : w.widget === "question_prompt" ? (
                                <QuestionPromptCard
                                  key={w.prompt_id}
                                  prompt={w}
                                  onAnswer={onAnswerQuestion}
                                  onDismiss={onDismissQuestion}
                                  onSelectProject={onSelectProject}
                                />
                              ) : w.widget === "artifact_gallery" ? (() => {
                                const daemonBaseUrl =
                                  snapshot.profiles.find((p) => p.id === snapshot.active_profile_id)
                                    ?.base_url ?? null;
                                return (
                                  <div
                                    key={`gallery:${w.project_id}:${w.title}`}
                                    className="queue-receipt-card"
                                    role="region"
                                    aria-label={w.title}
                                  >
                                    <div className="queue-receipt-head">
                                      <button
                                        type="button"
                                        className="queue-receipt-project-btn"
                                        onClick={() => onSelectProject(w.project_id)}
                                      >
                                        {w.project_id} · {w.title}
                                      </button>
                                      <span className="receipt-pill">
                                        {w.artifacts.length} artifact{w.artifacts.length === 1 ? "" : "s"}
                                      </span>
                                    </div>
                                    {w.summary && (
                                      <div className="queue-receipt-understood">{w.summary}</div>
                                    )}
                                    <div
                                      style={{
                                        display: "flex",
                                        flexDirection: "column",
                                        gap: 10,
                                        marginTop: 8,
                                      }}
                                    >
                                      {w.artifacts.map((item) => {
                                        const mediaUrl = resolveArtifactUrl(item.url, daemonBaseUrl);
                                        const mime = (item.mime_type || "").toLowerCase();
                                        const dur = formatArtifactDuration(item.duration_ms);
                                        return (
                                          <div
                                            key={item.artifact_id}
                                            style={{
                                              border: "1px solid var(--border-subtle, #1e293b)",
                                              borderRadius: 8,
                                              padding: 8,
                                              background: "rgba(15, 23, 42, 0.35)",
                                              display: "flex",
                                              flexDirection: "column",
                                              gap: 6,
                                            }}
                                          >
                                            {mediaUrl && mime.startsWith("video/") ? (
                                              <video
                                                controls
                                                preload="metadata"
                                                src={mediaUrl}
                                                style={{
                                                  width: "100%",
                                                  maxHeight: 280,
                                                  borderRadius: 6,
                                                  background: "#000",
                                                }}
                                              />
                                            ) : mediaUrl && mime.startsWith("image/") ? (
                                              <img
                                                src={mediaUrl}
                                                alt={item.title}
                                                style={{
                                                  width: "100%",
                                                  maxHeight: 280,
                                                  objectFit: "contain",
                                                  borderRadius: 6,
                                                  background: "#020617",
                                                }}
                                              />
                                            ) : mediaUrl && mime.startsWith("audio/") ? (
                                              <audio controls src={mediaUrl} style={{ width: "100%" }} />
                                            ) : null}
                                            <div
                                              style={{
                                                display: "flex",
                                                alignItems: "center",
                                                justifyContent: "space-between",
                                                gap: 8,
                                                flexWrap: "wrap",
                                              }}
                                            >
                                              <div style={{ minWidth: 0 }}>
                                                <div style={{ fontWeight: 600, fontSize: 12.5 }}>
                                                  {item.title}
                                                </div>
                                                {item.caption && (
                                                  <div
                                                    style={{
                                                      fontSize: 11.5,
                                                      opacity: 0.8,
                                                      marginTop: 2,
                                                    }}
                                                  >
                                                    {item.caption}
                                                  </div>
                                                )}
                                                <div
                                                  style={{
                                                    fontSize: 11,
                                                    opacity: 0.7,
                                                    marginTop: 2,
                                                  }}
                                                >
                                                  {item.artifact_kind} · {formatArtifactBytes(item.size_bytes)}
                                                  {dur ? ` · ${dur}` : ""}
                                                  {item.retention ? ` · ${item.retention}` : ""}
                                                </div>
                                              </div>
                                              {mediaUrl && (
                                                <button
                                                  type="button"
                                                  className="btn-ghost-sm"
                                                  onClick={() => void desktopApi.openExternalUrl(mediaUrl)}
                                                >
                                                  <ExternalLinkIcon size={12} /> Open
                                                </button>
                                              )}
                                            </div>
                                          </div>
                                        );
                                      })}
                                    </div>
                                  </div>
                                );
                              })() : null
                            )}
                          </div>
                        )}

                        <div className="msg-meta-row assistant">
                          {msg.project_id && (
                            <button
                              type="button"
                              className="meta-project-chip"
                              onClick={() => onSelectProject(msg.project_id!)}
                            >
                              {msg.project_id}
                            </button>
                          )}
                          {msg.lane && <span className="meta-lane">{msg.lane}</span>}
                          {msg.requires_reply && (
                            <button
                              type="button"
                              className="msg-reply-btn"
                              onClick={() => onSetReplyTarget(buildReplyContextFromMessage(msg))}
                              title="Reply directly to this question with routing metadata"
                            >
                              ↩ Reply
                            </button>
                          )}
                          <button
                            type="button"
                            className="msg-aside-btn"
                            onClick={() => {
                              const qp = (msg.widgets ?? []).find(
                                (w) => w.widget === "question_prompt"
                              );
                              onOpenAside({
                                kind: qp ? "question" : "message",
                                message_id: msg.id,
                                prompt_id:
                                  qp && qp.widget === "question_prompt" ? qp.prompt_id : null,
                                project_id:
                                  msg.project_id ??
                                  (qp && qp.widget === "question_prompt" ? qp.project_id : null) ??
                                  null,
                                title:
                                  (qp && qp.widget === "question_prompt" ? qp.title : null) ??
                                  (msg.project_id
                                    ? `${msg.project_id} update`
                                    : msg.lane
                                      ? `${msg.lane} message`
                                      : "Chat message"),
                                excerpt: msg.content.slice(0, 800),
                              });
                            }}
                            title="Discuss this message in a read-only Aside with full live + codebase visibility"
                          >
                            Aside
                          </button>
                          <span>{formatMsgTime(msg.created_at_ms)}</span>
                        </div>
                      </div>
                    )}
                  </article>
                );
              })}
            </div>
          )}
        </div>
      </div>

      <div className="composer-region">
        <div className="chat-column">
          {pendingForActiveChat.length > 0 && (
            <div className="pending-strip-stack">
              {pendingForActiveChat.map((item) => {
                if (item.question_prompt && item.question_prompt.status === "pending") {
                  return (
                    <div key={item.message_id} className="pending-question-card-wrap">
                      <QuestionPromptCard
                        prompt={item.question_prompt}
                        onAnswer={onAnswerQuestion}
                        onDismiss={onDismissQuestion}
                        onSelectProject={onSelectProject}
                      />
                    </div>
                  );
                }
                const summary = formatPendingReplySummary(item);
                const isExpanded = Boolean(expandedPendingIds[item.message_id]);
                const inLoadedTimeline = loadedMessageIds.has(item.message_id);
                const hasRichDetails =
                  Boolean(item.content?.trim()) &&
                  item.content.trim() !== summary.trim();
                return (
                  <div key={item.message_id} className="pending-banner">
                    <div className="pending-banner-main">
                      <div className="pending-banner-copy">
                        {item.project_id && (
                          <button
                            type="button"
                            className="mono-chip pending-project-chip"
                            onClick={() => onSelectProject(item.project_id!)}
                            title={`Inspect project ${item.project_id}`}
                          >
                            {item.project_id}
                          </button>
                        )}
                        <span className="pending-label">
                          {item.title ||
                            (item.project_id ? `Project Floor (${item.project_id})` : "Pending Reply")}
                          :
                        </span>{" "}
                        <span className="pending-question">{summary}</span>
                      </div>
                      <div className="pending-banner-actions">
                        {(item.choices ?? []).slice(0, 4).map((choice, idx) => (
                          <button
                            key={choice}
                            type="button"
                            className={idx === 0 ? "btn-amber-sm" : "btn-ghost-sm"}
                            onClick={() => void onReplyPending(item, choice)}
                          >
                            {choice}
                          </button>
                        ))}
                        <button
                          type="button"
                          className="btn-ghost-sm"
                          onClick={() => onSetReplyTarget(buildReplyContextFromPending(item))}
                          title="Compose a tagged reply directly to this question"
                        >
                          ↩ Reply
                        </button>
                        {inLoadedTimeline && (
                          <button
                            type="button"
                            className="btn-ghost-sm"
                            onClick={() => jumpToMessage(item.message_id)}
                            title="Scroll to the source message in chat"
                          >
                            View message
                          </button>
                        )}
                        {hasRichDetails && (
                          <button
                            type="button"
                            className="btn-ghost-sm"
                            onClick={() =>
                              setExpandedPendingIds((prev) => ({
                                ...prev,
                                [item.message_id]: !prev[item.message_id],
                              }))
                            }
                            title={isExpanded ? "Hide full details" : "Show full blocker/prompt details"}
                          >
                            {isExpanded ? "Hide details" : "Details"}
                          </button>
                        )}
                        <button
                          type="button"
                          className="btn-ghost-sm"
                          onClick={() =>
                            onOpenAside({
                              kind: item.question_prompt ? "question" : "message",
                              message_id: item.message_id,
                              prompt_id: item.question_prompt?.prompt_id ?? null,
                              project_id: item.project_id ?? null,
                              title: item.title || "Pending question",
                              excerpt: (item.content || summary).slice(0, 800),
                            })
                          }
                          title="Discuss this pending item in a read-only Aside"
                        >
                          Aside
                        </button>
                        <button
                          type="button"
                          className="btn-ghost-sm"
                          onClick={() => void onResolvePending(item.message_id)}
                          title="Dismiss this pending prompt"
                        >
                          Dismiss
                        </button>
                      </div>
                    </div>
                    {isExpanded && item.content && (
                      <div className="pending-banner-details">
                        <ChatMarkdown content={item.content} />
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}

          <OpsActivityTray
            runs={snapshot.ops_runs}
            onCancel={(id) => void onCancelOps(id)}
            onOpenRunsDrawer={() => onToggleDrawer("runs")}
          />

          {sendError && (
            <div className="composer-error">
              <span>{sendError}</span>
              <button type="button" className="btn-ghost-xs" onClick={() => setSendError(null)}>
                Dismiss
              </button>
            </div>
          )}

          <div className="composer-dock">
            {replyTarget && (
              <div className="composer-reply-bar">
                <div className="composer-reply-copy">
                  <span className="reply-ref-icon" aria-hidden="true">
                    ↩
                  </span>
                  <span className="composer-reply-label">Replying to</span>
                  {replyTarget.project_id && (
                    <span className="reply-ref-project">{replyTarget.project_id}</span>
                  )}
                  {replyTarget.question_title && (
                    <span className="reply-ref-title">{replyTarget.question_title}</span>
                  )}
                  {replyTarget.question_preview &&
                    replyTarget.question_preview !== replyTarget.question_title && (
                      <span
                        className="reply-ref-preview"
                        title={replyTarget.question_preview}
                      >
                        {replyTarget.question_preview}
                      </span>
                    )}
                </div>
                <button
                  type="button"
                  className="composer-reply-clear"
                  onClick={() => onSetReplyTarget(null)}
                  title="Clear reply target"
                  aria-label="Clear reply target"
                >
                  ×
                </button>
              </div>
            )}
            <textarea
              ref={textareaRef}
              className="composer-textarea"
              placeholder={
                replyTarget
                  ? `Reply to ${replyTarget.question_title || replyTarget.project_id || "question"}…`
                  : "Message Anvil Agents…"
              }
              value={draft}
              rows={1}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={handleKeyDown}
            />
            <div className="composer-footer">
              <div className="composer-hints">
                <span className="composer-hint">
                  {snapshot.preferences.send_on_enter
                    ? "Enter to send · Shift+Enter newline · Ctrl+/ Aside"
                    : "Ctrl+Enter to send · Ctrl+/ Aside"}
                </span>
                <button
                  type="button"
                  className={`btn-ghost-xs aside-composer-btn ${asideOpen ? "active" : ""}`}
                  onClick={onToggleAside}
                  title="Discuss in a read-only Aside without sending to main chat (Ctrl+/)"
                >
                  Aside
                </button>
                {snapshot.activity.state === "buffering" && (
                  <button
                    type="button"
                    className="btn-ghost-xs amber"
                    onClick={() => void onFlushBurst()}
                  >
                    Flush now
                  </button>
                )}
              </div>
              <button
                type="button"
                className="send-btn"
                disabled={sending || draft.trim().length === 0}
                onClick={() => void submitDraft()}
              >
                {sending ? "Sending…" : "Send"}
              </button>
            </div>
          </div>
        </div>
      </div>
        </div>

        <ChatAsidePanel
          open={asideOpen}
          destination={snapshot.active_destination}
          anchor={asideAnchor}
          threads={asideThreads}
          activeThreadId={activeAsideThreadId}
          onSelectThread={onSelectAsideThread}
          onUpdateAnchor={onUpdateAsideAnchor}
          onThreadsChanged={onAsideThreadsChanged}
          onDraftToMainChat={onDraftFromAside}
          onClose={onToggleAside}
        />
      </div>
    </main>
  );
};
