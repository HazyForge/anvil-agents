import React, { useMemo, useState } from "react";
import type {
  BrowserHandoffSessionDto,
  DesktopSnapshot,
  PendingReplyItem,
  QuestionAnswerDto,
} from "../types";
import {
  formatPendingReplySummary,
  isPendingReplyCoveredByHandoff,
} from "../utils/pendingReply";
import { XIcon } from "./AnvilIcon";
import { ChatMarkdown } from "./ChatMarkdown";
import { OpsInlineCard } from "./OpsInlineCard";
import { QuestionPromptCard } from "./QuestionPromptCard";

export type DrawerTab = "runs" | "projects" | "inbox";
type InboxFilter = "all" | "questions" | "blockers" | "handoffs" | "goals";

interface RunsProjectsDrawerProps {
  open: boolean;
  tab: DrawerTab;
  focusedProjectId: string | null;
  snapshot: DesktopSnapshot;
  onChangeTab: (tab: DrawerTab) => void;
  onClose: () => void;
  onPauseBuilder: (projectId: string, paused: boolean) => Promise<void>;
  onAbortBuilder: (projectId: string) => Promise<void>;
  onTriggerFeeder: (projectId: string) => Promise<void>;
  onSteerWork: (projectId: string, workItemId: string, note: string) => Promise<void>;
  onCancelWork: (projectId: string, workItemId: string, reason: string) => Promise<void>;
  onCancelOps: (execId: string) => Promise<void>;
  onReplyPending: (item: PendingReplyItem, choice: string) => Promise<void>;
  onResolvePending: (messageId: string) => Promise<void>;
  onJumpToChat: (destination: string, messageId?: string | null) => void;
  onReplyInComposer: (item: PendingReplyItem) => void;
  onSelectProject: (projectId: string) => void;
  onAnswerQuestion: (
    promptId: string,
    answers: QuestionAnswerDto[],
    destination?: string | null
  ) => Promise<void>;
  onDismissQuestion: (promptId: string, reason?: string | null) => Promise<void>;
  onVetoGoalDispatch?: (dispatchId: string) => Promise<void>;
  onRunGoalDispatchNow?: (dispatchId: string) => Promise<void>;
  onOpenHandoff: (session: BrowserHandoffSessionDto) => void;
  onCompleteHandoff: (sessionId: string) => Promise<void>;
  onCloseHandoff: (sessionId: string) => Promise<void>;
  onInspectDiff: (projectId: string, projectName: string) => void;
  onOpenIsoStudio: (opts?: { view?: string; projectId?: string }) => void;
}

export const RunsProjectsDrawer: React.FC<RunsProjectsDrawerProps> = ({
  open,
  tab,
  focusedProjectId,
  snapshot,
  onChangeTab,
  onClose,
  onPauseBuilder,
  onAbortBuilder,
  onTriggerFeeder,
  onSteerWork,
  onCancelWork,
  onCancelOps,
  onReplyPending,
  onResolvePending,
  onJumpToChat,
  onReplyInComposer,
  onSelectProject,
  onAnswerQuestion,
  onDismissQuestion,
  onVetoGoalDispatch,
  onRunGoalDispatchNow,
  onOpenHandoff,
  onCompleteHandoff,
  onCloseHandoff,
  onInspectDiff,
  onOpenIsoStudio,
}) => {
  const [expandedProject, setExpandedProject] = useState<string | null>(focusedProjectId);
  const [steerDrafts, setSteerDrafts] = useState<Record<string, string>>({});
  const [replyDrafts, setReplyDrafts] = useState<Record<string, string>>({});
  const [expandedInboxDetails, setExpandedInboxDetails] = useState<Record<string, boolean>>({});
  const [inboxFilter, setInboxFilter] = useState<InboxFilter>("all");
  const [busyKey, setBusyKey] = useState<string | null>(null);

  const waitingHandoffs = useMemo(
    () => snapshot.browser_handoffs.filter((h) => h.status === "waiting_for_user"),
    [snapshot.browser_handoffs]
  );

  const visiblePendingReplies = useMemo(
    () =>
      snapshot.pending_replies.filter(
        (item) => !isPendingReplyCoveredByHandoff(item, waitingHandoffs)
      ),
    [snapshot.pending_replies, waitingHandoffs]
  );

  const questionPendingReplies = useMemo(
    () =>
      visiblePendingReplies.filter(
        (item) =>
          (item.question_prompt && item.question_prompt.status === "pending") ||
          item.kind !== "blocker"
      ),
    [visiblePendingReplies]
  );

  const blockerPendingReplies = useMemo(
    () =>
      visiblePendingReplies.filter(
        (item) =>
          item.kind === "blocker" &&
          !(item.question_prompt && item.question_prompt.status === "pending")
      ),
    [visiblePendingReplies]
  );

  const pendingGoalDispatches = useMemo(
    () =>
      (snapshot.goals_overview?.dispatches ?? []).filter(
        (d) => d.status === "pending_veto" || d.status === "awaiting_approval"
      ),
    [snapshot.goals_overview]
  );

  if (!open) return null;

  const activeRunsCount = snapshot.active_runs.filter((r) => r.is_active).length;
  const inboxCount = snapshot.attention.total_attention_count;
  const pmInboxList = Object.values(snapshot.pm_inboxes);

  const selectedProjectId = expandedProject ?? focusedProjectId;

  const runAction = async (key: string, fn: () => Promise<void>) => {
    setBusyKey(key);
    try {
      await fn();
    } finally {
      setBusyKey(null);
    }
  };

  return (
    <aside className="right-drawer" aria-label="Runs and Projects drawer">
      <div className="drawer-header">
        <span className="drawer-title">Runs &amp; Projects</span>
        <button
          type="button"
          className="icon-btn"
          onClick={onClose}
          title="Close drawer (Ctrl+.)"
          aria-label="Close drawer"
        >
          <XIcon size={15} />
        </button>
      </div>

      <div className="drawer-tabs" role="tablist">
        <button
          type="button"
          role="tab"
          aria-selected={tab === "runs"}
          className={`drawer-tab ${tab === "runs" ? "active" : ""}`}
          onClick={() => onChangeTab("runs")}
        >
          <span>Runs</span>
          {activeRunsCount > 0 && <span className="tab-count emerald">{activeRunsCount}</span>}
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "projects"}
          className={`drawer-tab ${tab === "projects" ? "active" : ""}`}
          onClick={() => onChangeTab("projects")}
        >
          <span>Projects</span>
          {snapshot.projects.length > 0 && (
            <span className="tab-count">{snapshot.projects.length}</span>
          )}
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "inbox"}
          className={`drawer-tab ${tab === "inbox" ? "active" : ""}`}
          onClick={() => onChangeTab("inbox")}
        >
          <span>Inbox</span>
          {inboxCount > 0 && <span className="tab-count amber">{inboxCount}</span>}
        </button>
      </div>

      <div className="drawer-scroll">
        {tab === "runs" && (
          <div className="drawer-section-stack">
            {snapshot.active_runs.length === 0 && pmInboxList.length === 0 ? (
              <div className="drawer-empty">
                No active builder runs right now. Send a task in chat to kick off a worker.
              </div>
            ) : (
              <>
                {snapshot.active_runs.map((run) => {
                  const project = snapshot.projects.find((p) => p.project_id === run.project_id);
                  const isPaused = project?.builder_paused ?? false;
                  return (
                    <div
                      key={run.run_key}
                      className={`run-card ${run.is_active ? "is-active" : "is-finished"}`}
                    >
                      <div className="run-card-head">
                        <div className="run-card-title">
                          <span>{run.project_id}</span>
                          {run.harness && <span className="run-sep">·</span>}
                          {run.harness && <span className="run-harness">{run.harness}</span>}
                          <span className="run-sep">·</span>
                          <span className={`run-status-word ${run.is_active ? "active" : ""}`}>
                            {run.status}
                          </span>
                        </div>
                        <span
                          className={`run-indicator-dot ${run.is_active ? "active" : "idle"}`}
                        />
                      </div>

                      {run.active_tool && (
                        <div className="run-tool-line" title={run.active_tool}>
                          {run.active_tool}
                        </div>
                      )}

                      {run.summary && <p className="run-summary">{run.summary}</p>}

                      {(run.plan_items ?? []).length > 0 && (
                        <ul className="run-plan-list">
                          {(run.plan_items ?? []).slice(0, 5).map((item, idx) => (
                            <li key={idx}>{item}</li>
                          ))}
                        </ul>
                      )}

                      {run.is_active && (
                        <div className="run-actions">
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            disabled={busyKey === `pause-${run.project_id}`}
                            onClick={() =>
                              void runAction(`pause-${run.project_id}`, () =>
                                onPauseBuilder(run.project_id, !isPaused)
                              )
                            }
                          >
                            {isPaused ? "Resume" : "Pause"}
                          </button>
                          <button
                            type="button"
                            className="btn-ghost-xs danger"
                            disabled={busyKey === `abort-${run.project_id}`}
                            onClick={() =>
                              void runAction(`abort-${run.project_id}`, () =>
                                onAbortBuilder(run.project_id)
                              )
                            }
                          >
                            Abort
                          </button>
                        </div>
                      )}
                    </div>
                  );
                })}

                {pmInboxList.map((inbox) => (
                  <div key={inbox.project_id} className="pm-inbox-card">
                    <div className="pm-inbox-head">
                      <span>PM Queue · {inbox.project_id}</span>
                      <span className="mono-chip">
                        {(inbox.active ? 1 : 0) + inbox.queued.length}
                      </span>
                    </div>
                    {inbox.active && (
                      <div className="pm-inbox-item active">
                        <span className="status-dot-sm tone-running" />
                        <span>{inbox.active.label}</span>
                      </div>
                    )}
                    {inbox.queued.map((q) => (
                      <div key={q.id} className="pm-inbox-item">
                        <span className="status-dot-sm tone-queued" />
                        <span>{q.label}</span>
                      </div>
                    ))}
                  </div>
                ))}
              </>
            )}

            {snapshot.projects.length > 0 && (
              <div className="drawer-mini-projects">
                <div className="drawer-subhead">Projects</div>
                {snapshot.projects.map((p) => {
                  const online = p.host_status.status !== "host_offline";
                  const runningCount = snapshot.active_runs.filter(
                    (r) => r.project_id === p.project_id && r.is_active
                  ).length;
                  return (
                    <button
                      key={p.project_id}
                      type="button"
                      className="mini-project-row"
                      onClick={() => {
                        setExpandedProject(p.project_id);
                        onChangeTab("projects");
                      }}
                    >
                      <span className={`proj-dot ${online ? "online" : "offline"}`} />
                      <div className="mini-project-info">
                        <div className="mini-project-name">{p.name}</div>
                        <div className="mini-project-sub">
                          {p.preferred_harness}
                          {runningCount > 0
                            ? ` · ${runningCount} active`
                            : p.queued_count > 0
                              ? ` · ${p.queued_count} queued`
                              : " · idle"}
                        </div>
                      </div>
                    </button>
                  );
                })}
              </div>
            )}

            {snapshot.ops_runs.length > 0 && (
              <div className="drawer-ops-section">
                <div className="drawer-subhead">Recent Ops Runs</div>
                <div className="drawer-section-stack">
                  {[...snapshot.ops_runs]
                    .reverse()
                    .slice(0, 6)
                    .map((run) => (
                      <OpsInlineCard
                        key={run.key}
                        run={run}
                        onCancel={(id) => void onCancelOps(id)}
                      />
                    ))}
                </div>
              </div>
            )}
          </div>
        )}

        {tab === "projects" && (
          <div className="drawer-section-stack">
            {snapshot.projects.length === 0 ? (
              <div className="drawer-empty">No projects registered on this daemon yet.</div>
            ) : (
              snapshot.projects.map((p) => {
                const isExpanded = selectedProjectId === p.project_id;
                const online = p.host_status.status !== "host_offline";
                const workItems = snapshot.work_items_by_project[p.project_id] ?? [];
                return (
                  <div
                    key={p.project_id}
                    className={`project-card ${isExpanded ? "expanded" : ""}`}
                  >
                    <button
                      type="button"
                      className="project-card-head"
                      onClick={() =>
                        setExpandedProject(isExpanded ? null : p.project_id)
                      }
                    >
                      <div className="project-card-title-row">
                        <span className={`proj-dot ${online ? "online" : "offline"}`} />
                        <span className="project-card-name">{p.name}</span>
                        {p.builder_paused && <span className="mono-chip amber">paused</span>}
                      </div>
                      <div className="project-card-sub">
                        <span>{p.preferred_harness}</span>
                        <span>·</span>
                        <span>
                          {p.active_work_title
                            ? p.active_work_title
                            : p.queued_count > 0
                              ? `${p.queued_count} queued`
                              : "Idle"}
                        </span>
                      </div>
                    </button>

                    {isExpanded && (
                      <div className="project-card-body">
                        {p.summary && <p className="project-summary">{p.summary}</p>}
                        {p.workspace_path && (
                          <div className="project-path" title={p.workspace_path}>
                            {p.workspace_path}
                          </div>
                        )}

                        <div className="project-actions-row">
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            disabled={busyKey === `p-pause-${p.project_id}`}
                            onClick={() =>
                              void runAction(`p-pause-${p.project_id}`, () =>
                                onPauseBuilder(p.project_id, !p.builder_paused)
                              )
                            }
                          >
                            {p.builder_paused ? "Resume Builder" : "Pause Builder"}
                          </button>
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            disabled={busyKey === `p-feed-${p.project_id}`}
                            onClick={() =>
                              void runAction(`p-feed-${p.project_id}`, () =>
                                onTriggerFeeder(p.project_id)
                              )
                            }
                          >
                            Feed Queue
                          </button>
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            onClick={() => onInspectDiff(p.project_id, p.name)}
                          >
                            Files &amp; Diff
                          </button>
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            title={`Open ${p.name} in Iso Studio`}
                            onClick={() =>
                              onOpenIsoStudio({ view: "factory", projectId: p.project_id })
                            }
                          >
                            Studio ↗
                          </button>
                        </div>

                        {workItems.length > 0 && (
                          <div className="work-items-list">
                            <div className="drawer-subhead">Work Items ({workItems.length})</div>
                            {workItems.slice(0, 10).map((w) => {
                              const steerVal = steerDrafts[w.work_item_id] ?? "";
                              const active =
                                w.status === "in_progress" ||
                                w.status === "running" ||
                                w.status === "queued";
                              return (
                                <div key={w.work_item_id} className="work-item-row">
                                  <div className="work-item-head">
                                    <span className={`status-dot-sm tone-${w.status}`} />
                                    <span className="work-item-title">{w.title}</span>
                                    <span className="mono-chip">{w.status}</span>
                                  </div>
                                  {active && (
                                    <div className="work-item-steer">
                                      <input
                                        type="text"
                                        className="mini-input"
                                        placeholder="Steer note…"
                                        value={steerVal}
                                        onChange={(e) =>
                                          setSteerDrafts((prev) => ({
                                            ...prev,
                                            [w.work_item_id]: e.target.value,
                                          }))
                                        }
                                        onKeyDown={(e) => {
                                          if (e.key === "Enter" && steerVal.trim()) {
                                            void onSteerWork(
                                              p.project_id,
                                              w.work_item_id,
                                              steerVal.trim()
                                            ).then(() =>
                                              setSteerDrafts((prev) => ({
                                                ...prev,
                                                [w.work_item_id]: "",
                                              }))
                                            );
                                          }
                                        }}
                                      />
                                      <button
                                        type="button"
                                        className="btn-ghost-xs"
                                        disabled={!steerVal.trim()}
                                        onClick={() =>
                                          void onSteerWork(
                                            p.project_id,
                                            w.work_item_id,
                                            steerVal.trim()
                                          ).then(() =>
                                            setSteerDrafts((prev) => ({
                                              ...prev,
                                              [w.work_item_id]: "",
                                            }))
                                          )
                                        }
                                      >
                                        Steer
                                      </button>
                                      <button
                                        type="button"
                                        className="btn-ghost-xs danger"
                                        onClick={() =>
                                          void onCancelWork(
                                            p.project_id,
                                            w.work_item_id,
                                            "Cancelled from Anvil Desktop"
                                          )
                                        }
                                      >
                                        Cancel
                                      </button>
                                    </div>
                                  )}
                                </div>
                              );
                            })}
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                );
              })
            )}
          </div>
        )}

        {tab === "inbox" && (
          <div className="drawer-section-stack">
            <div className="inbox-filter-bar" role="tablist" aria-label="Filter attention items">
              {(
                [
                  {
                    id: "all" as const,
                    label: "All",
                    count:
                      visiblePendingReplies.length +
                      snapshot.browser_handoffs.filter((h) => h.status !== "closed").length +
                      pendingGoalDispatches.length,
                  },
                  {
                    id: "questions" as const,
                    label: "Questions",
                    count: questionPendingReplies.length,
                  },
                  {
                    id: "blockers" as const,
                    label: "Blockers",
                    count: blockerPendingReplies.length,
                  },
                  {
                    id: "handoffs" as const,
                    label: "Handoffs",
                    count: snapshot.browser_handoffs.filter((h) => h.status !== "closed").length,
                  },
                  ...(pendingGoalDispatches.length > 0
                    ? [
                        {
                          id: "goals" as const,
                          label: "Goals",
                          count: pendingGoalDispatches.length,
                        },
                      ]
                    : []),
                ]
              ).map((pill) => (
                <button
                  key={pill.id}
                  type="button"
                  role="tab"
                  aria-selected={inboxFilter === pill.id}
                  className={`inbox-filter-pill ${inboxFilter === pill.id ? "active" : ""}`}
                  onClick={() => setInboxFilter(pill.id)}
                >
                  <span>{pill.label}</span>
                  {pill.count > 0 && <span className="inbox-filter-count">{pill.count}</span>}
                </button>
              ))}
            </div>

            {(inboxFilter === "all" || inboxFilter === "handoffs") &&
              snapshot.browser_handoffs.length > 0 && (
                <div className="drawer-section-stack">
                  <div className="drawer-subhead">
                    Browser Handoffs ({snapshot.browser_handoffs.length})
                  </div>
                  {snapshot.browser_handoffs.map((h) => (
                    <div
                      key={h.session_id}
                      className={`inbox-card ${
                        h.status === "waiting_for_user" ? "tone-amber" : ""
                      }`}
                    >
                      <div className="inbox-card-head">
                        <span className="inbox-card-title">{h.title}</span>
                        <span className="inbox-card-badges">
                          {h.project_id && (
                            <button
                              type="button"
                              className="mono-chip"
                              onClick={() => onSelectProject(h.project_id!)}
                            >
                              {h.project_id}
                            </button>
                          )}
                          <span className="mono-chip">{h.node_label}</span>
                        </span>
                      </div>
                      <p className="inbox-card-body">{h.reason}</p>
                      <div className="inbox-card-actions">
                        {h.status === "waiting_for_user" && (
                          <>
                            <button
                              type="button"
                              className="btn-amber-sm"
                              onClick={() => onOpenHandoff(h)}
                            >
                              Open Browser
                            </button>
                            <button
                              type="button"
                              className="btn-ghost-xs"
                              onClick={() => void onCompleteHandoff(h.session_id)}
                            >
                              Done
                            </button>
                          </>
                        )}
                        {h.status !== "closed" && (
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            onClick={() => void onCloseHandoff(h.session_id)}
                          >
                            Close
                          </button>
                        )}
                      </div>
                    </div>
                  ))}
                </div>
              )}

            {(inboxFilter === "all" || inboxFilter === "goals") &&
              pendingGoalDispatches.length > 0 && (
                <div className="drawer-section-stack">
                  <div className="drawer-subhead">
                    Goal Approvals ({pendingGoalDispatches.length})
                  </div>
                  {pendingGoalDispatches.map((d) => (
                    <div key={d.id} className="inbox-card tone-amber">
                      <div className="inbox-card-head">
                        <span className="inbox-card-title">{d.title}</span>
                        <button
                          type="button"
                          className="mono-chip"
                          onClick={() => onSelectProject(d.project_id)}
                        >
                          {d.project_id}
                        </button>
                      </div>
                      <p className="inbox-card-body">
                        <strong>{d.goal_title}:</strong> {d.rationale}
                      </p>
                      <div className="inbox-card-actions">
                        {onRunGoalDispatchNow && (
                          <button
                            type="button"
                            className="btn-amber-sm"
                            onClick={() => void onRunGoalDispatchNow(d.id)}
                          >
                            Run Now
                          </button>
                        )}
                        {onVetoGoalDispatch && (
                          <button
                            type="button"
                            className="btn-ghost-xs danger"
                            onClick={() => void onVetoGoalDispatch(d.id)}
                          >
                            Stop / Veto
                          </button>
                        )}
                      </div>
                    </div>
                  ))}
                </div>
              )}

            {(() => {
              const shownPending =
                inboxFilter === "questions"
                  ? questionPendingReplies
                  : inboxFilter === "blockers"
                    ? blockerPendingReplies
                    : inboxFilter === "all"
                      ? visiblePendingReplies
                      : [];
              if (inboxFilter === "handoffs" || inboxFilter === "goals") {
                const count =
                  inboxFilter === "handoffs"
                    ? snapshot.browser_handoffs.length
                    : pendingGoalDispatches.length;
                return count === 0 ? (
                  <div className="drawer-empty">Nothing waiting in this category.</div>
                ) : null;
              }
              return (
                <>
                  <div className="drawer-subhead">
                    {inboxFilter === "questions"
                      ? `Questions (${shownPending.length})`
                      : inboxFilter === "blockers"
                        ? `Blockers (${shownPending.length})`
                        : `Questions & Pending Replies (${shownPending.length})`}
                  </div>
                  {shownPending.length === 0 ? (
                    <div className="drawer-empty">
                      All clear — nothing awaiting your answer.
                    </div>
                  ) : (
                    shownPending.map((item) => {
                      if (item.question_prompt && item.question_prompt.status === "pending") {
                        return (
                          <div key={item.message_id} className="inbox-question-wrap">
                            <div className="inbox-question-nav">
                              <span className="inbox-kind-pill">Structured Question</span>
                              <button
                                type="button"
                                className="btn-link-xs"
                                onClick={() => onJumpToChat(item.destination, item.message_id)}
                              >
                                View in chat ↗
                              </button>
                            </div>
                            <QuestionPromptCard
                              prompt={item.question_prompt}
                              onAnswer={onAnswerQuestion}
                              onDismiss={onDismissQuestion}
                              onSelectProject={onSelectProject}
                            />
                          </div>
                        );
                      }

                      const summary = formatPendingReplySummary(item, 280);
                      const isExpanded = Boolean(expandedInboxDetails[item.message_id]);
                      const hasRichDetails =
                        Boolean(item.content?.trim()) &&
                        item.content.trim() !== summary.trim();
                      const draftVal = replyDrafts[item.message_id] ?? "";

                      return (
                        <div key={item.message_id} className="inbox-card tone-amber">
                          <div className="inbox-card-head">
                            <div className="inbox-card-title-group">
                              <span className="inbox-kind-pill">
                                {item.kind === "blocker" ? "Blocker" : "Query"}
                              </span>
                              {item.project_id && (
                                <button
                                  type="button"
                                  className="mono-chip"
                                  onClick={() => onSelectProject(item.project_id!)}
                                >
                                  {item.project_id}
                                </button>
                              )}
                            </div>
                            <button
                              type="button"
                              className="btn-link-xs"
                              onClick={() => onJumpToChat(item.destination, item.message_id)}
                            >
                              View in chat ↗
                            </button>
                          </div>
                          <div className="inbox-card-title">
                            {item.title ||
                              (item.project_id
                                ? `Project Floor (${item.project_id})`
                                : "Needs Reply")}
                          </div>
                          <p className="inbox-card-body">{summary}</p>
                          {isExpanded && item.content && (
                            <div className="pending-banner-details">
                              <ChatMarkdown content={item.content} />
                            </div>
                          )}
                          {(item.choices ?? []).length > 0 && (
                            <div className="inbox-card-actions">
                              {(item.choices ?? []).map((c, idx) => (
                                <button
                                  key={c}
                                  type="button"
                                  className={idx === 0 ? "btn-amber-sm" : "btn-ghost-xs"}
                                  onClick={() => void onReplyPending(item, c)}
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
                                (item.choices ?? []).length > 0
                                  ? "Or type custom answer…"
                                  : "Type your answer…"
                              }
                              value={draftVal}
                              onChange={(e) =>
                                setReplyDrafts((prev) => ({
                                  ...prev,
                                  [item.message_id]: e.target.value,
                                }))
                              }
                              onKeyDown={(e) => {
                                const txt = draftVal.trim();
                                if (e.key === "Enter" && txt) {
                                  void onReplyPending(item, txt).then(() =>
                                    setReplyDrafts((prev) => ({
                                      ...prev,
                                      [item.message_id]: "",
                                    }))
                                  );
                                }
                              }}
                            />
                            <button
                              type="button"
                              className="btn-amber-sm"
                              disabled={!draftVal.trim()}
                              onClick={() => {
                                const txt = draftVal.trim();
                                if (!txt) return;
                                void onReplyPending(item, txt).then(() =>
                                  setReplyDrafts((prev) => ({
                                    ...prev,
                                    [item.message_id]: "",
                                  }))
                                );
                              }}
                            >
                              Send
                            </button>
                          </div>
                          <div className="inbox-card-actions">
                            <button
                              type="button"
                              className="btn-ghost-xs"
                              onClick={() => onReplyInComposer(item)}
                              title="Reply in the main chat composer with this question's routing metadata"
                            >
                              ↩ Reply in composer
                            </button>
                            {hasRichDetails && (
                              <button
                                type="button"
                                className="btn-ghost-xs"
                                onClick={() =>
                                  setExpandedInboxDetails((prev) => ({
                                    ...prev,
                                    [item.message_id]: !prev[item.message_id],
                                  }))
                                }
                              >
                                {isExpanded ? "Hide details" : "Details"}
                              </button>
                            )}
                            <button
                              type="button"
                              className="btn-ghost-xs"
                              onClick={() => void onResolvePending(item.message_id)}
                            >
                              Dismiss
                            </button>
                          </div>
                        </div>
                      );
                    })
                  )}
                </>
              );
            })()}
          </div>
        )}
      </div>
    </aside>
  );
};
