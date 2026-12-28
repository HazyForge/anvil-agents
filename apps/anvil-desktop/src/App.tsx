import React, { useCallback, useEffect, useState } from "react";
import { desktopApi } from "./ipc";
import type {
  BrowserHandoffSessionDto,
  ChatAsideAnchorDto,
  ChatAsideThreadDto,
  DesktopSnapshot,
  PendingReplyItem,
  ReplyContextDto,
} from "./types";
import { buildReplyContextFromPending } from "./utils/pendingReply";
import { Sidebar } from "./components/Sidebar";
import { ChatPane } from "./components/ChatPane";
import { RunsProjectsDrawer, type DrawerTab } from "./components/RunsProjectsDrawer";
import { ConnectionsModal, type ConnectionsModalTab } from "./components/ConnectionsModal";
import { BrowserHandoffModal } from "./components/BrowserHandoffModal";
import { QuotasModal } from "./components/QuotasModal";
import { GoalsModal } from "./components/GoalsModal";
import { PromptsContextModal } from "./components/PromptsContextModal";
import { SearchPalette } from "./components/SearchPalette";
import { FileDiffModal } from "./components/FileDiffModal";
import { ExecutionInboxPane } from "./components/ExecutionInboxPane";
import {
  OpenProductSpecContext,
  ProductSpecModal,
  pendingSpecEntryIds,
} from "./components/ProductSpecModal";
import { XIcon } from "./components/AnvilIcon";

const EMPTY_SNAPSHOT: DesktopSnapshot = {
  connection_phase: "connecting",
  active_profile_id: "local-wsl",
  profiles: [],
  preferences: {
    close_to_tray: true,
    theme: "dark",
    send_on_enter: true,
    notifications: {
      enabled: true,
      pending_replies: true,
      browser_handoffs: true,
      finished_runs: true,
      only_when_unfocused: true,
    },
  },
  active_destination: "local_chat",
  chats: [],
  unread_by_destination: {},
  messages: [],
  has_more_history: false,
  activity: { state: "idle" },
  pending_replies: [],
  browser_handoffs: [],
  projects: [],
  work_items_by_project: {},
  active_runs: [],
  pm_inboxes: {},
  ops_runs: [],
  attention: {
    pending_reply_count: 0,
    waiting_handoff_count: 0,
    active_run_count: 0,
    unread_chat_count: 0,
    total_attention_count: 0,
    tray_mood: "offline",
    status_line: "Connecting…",
  },
};

export const App: React.FC = () => {
  const [snapshot, setSnapshot] = useState<DesktopSnapshot>(EMPTY_SNAPSHOT);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [drawerOpen, setDrawerOpen] = useState(true);
  const [drawerTab, setDrawerTab] = useState<DrawerTab>("runs");
  const [focusedProjectId, setFocusedProjectId] = useState<string | null>(null);
  const [connectionsOpen, setConnectionsOpen] = useState(false);
  const [connectionsTab, setConnectionsTab] = useState<ConnectionsModalTab>("connections");
  const [quotasOpen, setQuotasOpen] = useState(false);
  const [goalsOpen, setGoalsOpen] = useState(false);
  const [promptsOpen, setPromptsOpen] = useState(false);
  // `null` = closed; an empty string opens on the first project.
  const [productSpecProjectId, setProductSpecProjectId] = useState<string | null>(null);
  const openProductSpec = useCallback(
    (projectId?: string) => setProductSpecProjectId(projectId ?? ""),
    []
  );
  const closeProductSpec = useCallback(() => setProductSpecProjectId(null), []);
  const [inboxModalOpen, setInboxModalOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);
  const [activeHandoff, setActiveHandoff] = useState<BrowserHandoffSessionDto | null>(null);
  const [diffProject, setDiffProject] = useState<{ id: string; name: string } | null>(null);
  const [replyTarget, setReplyTarget] = useState<ReplyContextDto | null>(null);
  const [asideOpen, setAsideOpen] = useState(false);
  const [asideAnchor, setAsideAnchor] = useState<ChatAsideAnchorDto | null>(null);
  const [asideThreads, setAsideThreads] = useState<ChatAsideThreadDto[]>([]);
  const [activeAsideThreadId, setActiveAsideThreadId] = useState<string | null>(null);
  const [asideDraftSeed, setAsideDraftSeed] = useState<{ text: string; nonce: number } | null>(
    null
  );
  const [jumpToMessageReq, setJumpToMessageReq] = useState<{
    messageId: string;
    nonce: number;
  } | null>(null);

  const openConnections = useCallback((tab: ConnectionsModalTab = "connections") => {
    setConnectionsTab(tab);
    setConnectionsOpen(true);
  }, []);

  const handleNewChat = useCallback(async () => {
    try {
      await desktopApi.createChat();
    } catch (e) {
      console.error("createChat failed:", e);
    }
  }, []);

  const handleOpenIsoStudio = useCallback(
    async (opts?: { view?: string; projectId?: string }) => {
      try {
        await desktopApi.openIsoStudio(opts);
      } catch (e) {
        console.error("openIsoStudio failed:", e);
      }
    },
    []
  );

  const handleOpenAside = useCallback(
    (anchor?: ChatAsideAnchorDto | null) => {
      const nextAnchor: ChatAsideAnchorDto = anchor ?? { kind: "chat" };
      setAsideAnchor(nextAnchor);
      const matched = asideThreads.find((t) => {
        if (nextAnchor.prompt_id && t.anchor?.prompt_id === nextAnchor.prompt_id) return true;
        if (nextAnchor.entry_id && t.anchor?.entry_id === nextAnchor.entry_id) return true;
        if (nextAnchor.message_id && t.anchor?.message_id === nextAnchor.message_id) return true;
        return false;
      });
      if (matched) {
        setActiveAsideThreadId(matched.thread_id);
      } else if (nextAnchor.kind !== "chat") {
        setActiveAsideThreadId(null);
      } else if (!activeAsideThreadId && asideThreads.length > 0) {
        setActiveAsideThreadId(asideThreads[0].thread_id);
      }
      setInboxModalOpen(false);
      setAsideOpen(true);
    },
    [activeAsideThreadId, asideThreads]
  );

  useEffect(() => {
    if (snapshot.connection_phase !== "connected") return;
    let cancelled = false;
    void desktopApi
      .listChatAsides(snapshot.active_destination, 40)
      .then((list) => {
        if (!cancelled) {
          setAsideThreads(list);
          setActiveAsideThreadId((cur) =>
            cur && list.some((t) => t.thread_id === cur) ? cur : list[0]?.thread_id ?? null
          );
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [snapshot.active_destination, snapshot.connection_phase]);

  useEffect(() => {
    let unlistenSnap: (() => void) | undefined;
    let unlistenNav: (() => void) | undefined;

    void desktopApi
      .getSnapshot()
      .then((snap) => setSnapshot(snap))
      .catch((err) => console.error("getSnapshot failed:", err));

    void desktopApi
      .onSnapshot((snap) => {
        setSnapshot(snap);
      })
      .then((fn) => {
        unlistenSnap = fn;
      });

    void desktopApi
      .onNavigate(({ view }) => {
        if (view === "inbox") {
          setDrawerTab("inbox");
          setDrawerOpen(true);
          setInboxModalOpen(true);
          void desktopApi.refreshExecutionInbox().then(setSnapshot).catch(() => {});
        } else if (view === "new_chat") {
          void handleNewChat();
        } else if (view === "connections") {
          openConnections("connections");
        }
      })
      .then((fn) => {
        unlistenNav = fn;
      });

    return () => {
      unlistenSnap?.();
      unlistenNav?.();
    };
  }, [handleNewChat, openConnections]);

  // Apply light/dark theme attribute to root
  useEffect(() => {
    document.documentElement.dataset.theme = snapshot.preferences.theme || "dark";
  }, [snapshot.preferences.theme]);

  // Global keyboard shortcuts
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && inboxModalOpen && productSpecProjectId === null) {
        setInboxModalOpen(false);
        return;
      }
      const mod = e.ctrlKey || e.metaKey;
      if (!mod) return;
      const key = e.key.toLowerCase();
      if (key === "k") {
        e.preventDefault();
        setSearchOpen((v) => !v);
      } else if (key === "i") {
        e.preventDefault();
        setInboxModalOpen((v) => {
          const next = !v;
          if (next) {
            void desktopApi.refreshExecutionInbox().then(setSnapshot).catch(() => {});
          }
          return next;
        });
      } else if (key === "n") {
        e.preventDefault();
        void handleNewChat();
      } else if (key === "/") {
        e.preventDefault();
        setAsideOpen((v) => !v);
      } else if (key === ".") {
        e.preventDefault();
        setDrawerOpen((v) => !v);
      } else if (key === "b") {
        e.preventDefault();
        setSidebarCollapsed((v) => !v);
      } else if (key === ",") {
        e.preventDefault();
        openConnections("connections");
      } else if (e.shiftKey && key === "o") {
        e.preventDefault();
        void handleOpenIsoStudio();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [handleNewChat, handleOpenIsoStudio, inboxModalOpen, openConnections, productSpecProjectId]);

  const handleSelectProject = (projectId: string) => {
    setFocusedProjectId(projectId);
    setDrawerTab("projects");
    setDrawerOpen(true);
  };

  const handleToggleDrawer = (tab?: DrawerTab) => {
    if (tab) {
      if (drawerOpen && drawerTab === tab) {
        setDrawerOpen(false);
      } else {
        setDrawerTab(tab);
        setDrawerOpen(true);
      }
    } else {
      setDrawerOpen((v) => !v);
    }
  };

  const handleReplyPending = async (item: PendingReplyItem, choice: string) => {
    if (item.destination !== snapshot.active_destination) {
      await desktopApi.selectChat(item.destination);
    }
    if (
      item.question_prompt &&
      item.question_prompt.status === "pending" &&
      (item.question_prompt.questions?.length ?? 0) === 1
    ) {
      const q = item.question_prompt.questions![0];
      const matchesOpt = (q.options ?? []).some((o) => o.label === choice);
      const next = await desktopApi.answerQuestion(
        item.question_prompt.prompt_id,
        [
          {
            question_id: q.id,
            selected: matchesOpt ? [choice] : [],
            other_text: matchesOpt ? null : choice,
          },
        ],
        item.destination
      );
      setSnapshot(next);
      return;
    }
    const replyCtx = buildReplyContextFromPending(item);
    const next = await desktopApi.sendMessage(choice, item.destination, null, replyCtx);
    setSnapshot(next);
    try {
      const resolvedSnap = await desktopApi.resolvePendingReply(item.message_id);
      setSnapshot(resolvedSnap);
    } catch {
      // Daemon already auto-resolves pending_reply when reply_to_message_id is supplied.
      await desktopApi.refreshExecutionInbox().then(setSnapshot).catch(() => {});
    }
  };

  const handleJumpToMessage = async (destination: string, messageId?: string | null) => {
    if (destination && destination !== snapshot.active_destination) {
      const next = await desktopApi.selectChat(destination);
      setSnapshot(next);
    }
    if (messageId) {
      setJumpToMessageReq({ messageId, nonce: Date.now() });
    }
  };

  const handleReplyInComposer = async (item: PendingReplyItem) => {
    if (item.destination !== snapshot.active_destination) {
      const next = await desktopApi.selectChat(item.destination);
      setSnapshot(next);
    }
    setReplyTarget(buildReplyContextFromPending(item));
  };

  const pendingSpecIds = pendingSpecEntryIds(snapshot.execution_inbox);

  return (
    <OpenProductSpecContext.Provider value={openProductSpec}>
    <div className="desktop-shell">
      <Sidebar
        snapshot={snapshot}
        collapsed={sidebarCollapsed}
        onToggleCollapse={() => setSidebarCollapsed(true)}
        onSelectChat={(dest) => {
          setReplyTarget(null);
          void desktopApi.selectChat(dest);
        }}
        onNewChat={() => void handleNewChat()}
        onOpenSearch={() => setSearchOpen(true)}
        onOpenConnections={openConnections}
        onOpenInbox={() => {
          setDrawerTab("inbox");
          setDrawerOpen(true);
          setInboxModalOpen(true);
          void desktopApi.refreshExecutionInbox().then(setSnapshot).catch(() => {});
        }}
        onOpenQuotas={() => {
          setQuotasOpen(true);
          void desktopApi.refreshTelemetry(false);
        }}
        onOpenGoals={() => {
          setGoalsOpen(true);
          void desktopApi.refreshGoalsOverview(7).then(setSnapshot);
        }}
        onOpenPrompts={() => setPromptsOpen(true)}
        onOpenProductSpec={() => openProductSpec(focusedProjectId ?? undefined)}
        pendingSpecChanges={pendingSpecIds.length}
        onOpenIsoStudio={() => void handleOpenIsoStudio()}
        onSelectProject={handleSelectProject}
        onSwitchRuntimeProfile={(id) => void desktopApi.switchRuntimeProfile(id)}
      />

      <ChatPane
        snapshot={snapshot}
        sidebarCollapsed={sidebarCollapsed}
        drawerOpen={drawerOpen}
        replyTarget={replyTarget}
        asideOpen={asideOpen}
        asideAnchor={asideAnchor}
        asideThreads={asideThreads}
        activeAsideThreadId={activeAsideThreadId}
        asideDraftSeed={asideDraftSeed}
        jumpToMessageReq={jumpToMessageReq}
        onSetReplyTarget={setReplyTarget}
        onToggleAside={() => setAsideOpen((v) => !v)}
        onOpenAside={handleOpenAside}
        onSelectAsideThread={setActiveAsideThreadId}
        onUpdateAsideAnchor={setAsideAnchor}
        onAsideThreadsChanged={(next, activeId) => {
          setAsideThreads(next);
          if (activeId !== undefined) setActiveAsideThreadId(activeId);
        }}
        onDraftFromAside={(text) =>
          setAsideDraftSeed({ text, nonce: Date.now() })
        }
        onExpandSidebar={() => setSidebarCollapsed(false)}
        onToggleDrawer={handleToggleDrawer}
        onSendMessage={async (content, replyCtx) => {
          const next = await desktopApi.sendMessage(content, null, null, replyCtx ?? null);
          setSnapshot(next);
          if (replyCtx?.reply_to_message_id) {
            setReplyTarget(null);
          }
        }}
        onRetryMessage={async (id) => {
          const next = await desktopApi.retryMessage(id);
          setSnapshot(next);
        }}
        onFlushBurst={() => desktopApi.flushBurst()}
        onLoadOlder={async () => {
          const next = await desktopApi.loadOlderHistory();
          setSnapshot(next);
        }}
        onSelectWorker={(w) => void desktopApi.setSelectedWorker(w).then(setSnapshot)}
        onResolvePending={async (id) => {
          const next = await desktopApi.resolvePendingReply(id);
          setSnapshot(next);
        }}
        onReplyPending={handleReplyPending}
        onOpenHandoff={(session) => setActiveHandoff(session)}
        onCompleteHandoff={async (sessionId) => {
          const next = await desktopApi.completeHandoff(sessionId);
          setSnapshot(next);
        }}
        onCancelOps={(execId) => desktopApi.cancelOpsCode(execId)}
        onOpenConnections={openConnections}
        onOpenIsoStudio={(opts) => void handleOpenIsoStudio(opts)}
        onReconnect={() => void desktopApi.reconnectNow()}
        onSelectProject={handleSelectProject}
        onVetoGoalDispatch={async (id) => {
          await desktopApi.vetoGoalDispatch(id, "Stopped from Desktop chat");
          const next = await desktopApi.refreshGoalsOverview(7);
          setSnapshot(next);
        }}
        onRunGoalDispatchNow={async (id) => {
          await desktopApi.executeGoalDispatchNow(id);
          const next = await desktopApi.refreshGoalsOverview(7);
          setSnapshot(next);
        }}
        onAnswerQuestion={async (promptId, answers, destination) => {
          const next = await desktopApi.answerQuestion(promptId, answers, destination);
          setSnapshot(next);
        }}
        onDismissQuestion={async (promptId, reason) => {
          const next = await desktopApi.dismissQuestion(promptId, reason);
          setSnapshot(next);
        }}
      />

      <RunsProjectsDrawer
        open={drawerOpen}
        tab={drawerTab}
        focusedProjectId={focusedProjectId}
        snapshot={snapshot}
        onSnapshot={setSnapshot}
        onChangeTab={(nextTab) => {
          setDrawerTab(nextTab);
          if (nextTab === "inbox") {
            void desktopApi.refreshExecutionInbox().then(setSnapshot).catch(() => {});
          }
        }}
        onClose={() => setDrawerOpen(false)}
        onPauseBuilder={async (pid, paused) => {
          const next = await desktopApi.setBuilderPaused(pid, paused);
          setSnapshot(next);
        }}
        onSetProjectMachineLock={async (pid, locked) => {
          const next = await desktopApi.setProjectMachineLock(pid, locked);
          setSnapshot(next);
        }}
        onSetProjectFocusOrder={async (projectIds) => {
          const next = await desktopApi.setProjectFocusOrder(projectIds);
          setSnapshot(next);
        }}
        onAbortBuilder={(pid) => desktopApi.abortBuilder(pid)}
        onTriggerFeeder={(pid) => desktopApi.triggerFeeder(pid)}
        onSteerWork={(pid, wid, note) => desktopApi.steerWork(pid, wid, note)}
        onCancelWork={(pid, wid, reason) => desktopApi.cancelWork(pid, wid, reason)}
        onCancelOps={(execId) => desktopApi.cancelOpsCode(execId)}
        onReplyPending={handleReplyPending}
        onJumpToChat={(dest, msgId) => void handleJumpToMessage(dest, msgId)}
        onReplyInComposer={(item) => void handleReplyInComposer(item)}
        onSelectProject={handleSelectProject}
        onOpenHandoff={(session) => setActiveHandoff(session)}
        onOpenQuotas={() => {
          setQuotasOpen(true);
          void desktopApi.refreshTelemetry(false);
        }}
        onOpenInboxModal={() => {
          setInboxModalOpen(true);
          void desktopApi.refreshExecutionInbox().then(setSnapshot).catch(() => {});
        }}
        onInspectDiff={(id, name) => setDiffProject({ id, name })}
        onOpenIsoStudio={(opts) => void handleOpenIsoStudio(opts)}
        onOpenAside={handleOpenAside}
      />

      <ConnectionsModal
        open={connectionsOpen}
        initialTab={connectionsTab}
        snapshot={snapshot}
        onClose={() => setConnectionsOpen(false)}
        onSnapshot={setSnapshot}
      />

      <BrowserHandoffModal
        session={
          activeHandoff
            ? snapshot.browser_handoffs.find(
                (h) => h.session_id === activeHandoff.session_id
              ) ?? activeHandoff
            : null
        }
        onClose={() => setActiveHandoff(null)}
        onSessionUpdated={(updated) => {
          setActiveHandoff(updated);
          setSnapshot((prev) => ({
            ...prev,
            browser_handoffs: [
              updated,
              ...prev.browser_handoffs.filter((h) => h.session_id !== updated.session_id),
            ],
          }));
        }}
        onComplete={async (id) => {
          const next = await desktopApi.completeHandoff(id);
          setSnapshot(next);
        }}
        onDismissSession={async (id) => {
          const next = await desktopApi.closeHandoff(id);
          setSnapshot(next);
        }}
      />

      <QuotasModal
        open={quotasOpen}
        quotas={snapshot.quotas}
        resources={snapshot.resources}
        onRefresh={async () => {
          const next = await desktopApi.refreshTelemetry(true);
          setSnapshot(next);
        }}
        onStartHarnessLogin={async (req) => {
          const session = await desktopApi.startHarnessLogin(req);
          setActiveHandoff(session);
        }}
        onClose={() => setQuotasOpen(false)}
      />

      <PromptsContextModal
        open={promptsOpen}
        projects={snapshot.projects}
        onClose={() => setPromptsOpen(false)}
      />

      <GoalsModal
        open={goalsOpen}
        overview={snapshot.goals_overview}
        projects={snapshot.projects}
        onSetProjectFocusOrder={async (projectIds) => {
          const next = await desktopApi.setProjectFocusOrder(projectIds);
          setSnapshot(next);
        }}
        onRefresh={async () => {
          const next = await desktopApi.refreshGoalsOverview(7);
          setSnapshot(next);
        }}
        onUpsertGoal={async (goal) => {
          const next = await desktopApi.upsertGlobalGoal(goal);
          setSnapshot(next);
        }}
        onDeleteGoal={async (goalId) => {
          const next = await desktopApi.deleteGlobalGoal(goalId);
          setSnapshot(next);
        }}
        onUpdateConfig={async (cfg) => {
          const next = await desktopApi.updateGoalDirectorConfig(cfg);
          setSnapshot(next);
        }}
        onSweepNow={async (force) => {
          await desktopApi.triggerGoalDirectorSweep("desktop_manual_sweep", force);
          const next = await desktopApi.refreshGoalsOverview(7);
          setSnapshot(next);
        }}
        onStartQuotaDrain={async (request) => {
          const next = await desktopApi.ingestQuotaResetNotice(request);
          setSnapshot(next);
        }}
        onCancelQuotaDrain={async (drainId) => {
          const next = await desktopApi.cancelQuotaDrain(
            drainId,
            "Stopped from Desktop Goals modal"
          );
          setSnapshot(next);
        }}
        onDeleteQuotaDrain={async (drainId) => {
          const next = await desktopApi.deleteQuotaDrain(drainId);
          setSnapshot(next);
        }}
        onVetoDispatch={async (dispatchId) => {
          await desktopApi.vetoGoalDispatch(dispatchId, "Stopped from Desktop Goals modal");
          const next = await desktopApi.refreshGoalsOverview(7);
          setSnapshot(next);
        }}
        onRunDispatchNow={async (dispatchId) => {
          await desktopApi.executeGoalDispatchNow(dispatchId);
          const next = await desktopApi.refreshGoalsOverview(7);
          setSnapshot(next);
        }}
        onClose={() => setGoalsOpen(false)}
      />

      <SearchPalette
        open={searchOpen}
        snapshot={snapshot}
        onClose={() => setSearchOpen(false)}
        onSelectChat={(dest) => {
          setReplyTarget(null);
          void desktopApi.selectChat(dest);
        }}
        onSelectProject={handleSelectProject}
        onNewChat={() => void handleNewChat()}
        onOpenConnections={() => openConnections("connections")}
      />

      <FileDiffModal project={diffProject} onClose={() => setDiffProject(null)} />

      {inboxModalOpen && (
        <div className="modal-backdrop" onClick={() => setInboxModalOpen(false)}>
          <div
            className="modal-card modal-lg inbox-modal-card"
            onClick={(e) => e.stopPropagation()}
            role="dialog"
            aria-label="Execution Inbox Triage"
          >
            <div className="modal-head">
              <div>
                <h2 className="modal-title">
                  Execution Inbox
                  {snapshot.attention.total_attention_count > 0
                    ? ` (${snapshot.attention.total_attention_count})`
                    : ""}
                </h2>
                <p className="modal-subtitle">
                  Everything across your cluster requiring an answer, decision, unblock, or review. Press [ / ] to skip · Ctrl+I to toggle.
                </p>
              </div>
              <div className="modal-head-actions">
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() => void handleOpenIsoStudio({ view: "inbox" })}
                >
                  Open in Studio ↗
                </button>
                <button
                  type="button"
                  className="icon-btn"
                  onClick={() => setInboxModalOpen(false)}
                  aria-label="Close Execution Inbox"
                >
                  <XIcon size={16} />
                </button>
              </div>
            </div>
            <div className="modal-body inbox-modal-body">
              <ExecutionInboxPane
                mode="modal"
                snapshot={snapshot}
                onSnapshot={setSnapshot}
                onCloseModal={() => setInboxModalOpen(false)}
                onSelectProject={handleSelectProject}
                onJumpToChat={(dest, msgId) => void handleJumpToMessage(dest, msgId)}
                onReplyInComposer={(item) => void handleReplyInComposer(item)}
                onReplyPending={handleReplyPending}
                onOpenHandoff={(session) => setActiveHandoff(session)}
                onOpenQuotas={() => {
                  setQuotasOpen(true);
                  void desktopApi.refreshTelemetry(false);
                }}
                onInspectDiff={(id, name) => setDiffProject({ id, name })}
                onOpenIsoStudio={(opts) => void handleOpenIsoStudio(opts)}
                onOpenAside={handleOpenAside}
              />
            </div>
          </div>
        </div>
      )}

      <ProductSpecModal
        projectId={productSpecProjectId}
        projects={snapshot.projects}
        refreshKey={`${snapshot.active_profile_id}:${pendingSpecIds.join(",")}`}
        onSelectProject={openProductSpec}
        onClose={closeProductSpec}
      />
    </div>
    </OpenProductSpecContext.Provider>
  );
};
