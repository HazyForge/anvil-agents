import React, { useContext, useState } from "react";
import type {
  BrowserHandoffSessionDto,
  ChatAsideAnchorDto,
  DesktopSnapshot,
  PendingReplyItem,
} from "../types";
import { XIcon } from "./AnvilIcon";
import { ExecutionInboxPane } from "./ExecutionInboxPane";
import { projectPauseControl } from "../utils/globalPause";
import { OpenProductSpecContext } from "./ProductSpecModal";
import { OpsInlineCard } from "./OpsInlineCard";

export type DrawerTab = "runs" | "projects" | "inbox";

interface RunsProjectsDrawerProps {
  open: boolean;
  tab: DrawerTab;
  focusedProjectId: string | null;
  snapshot: DesktopSnapshot;
  onSnapshot: (snap: DesktopSnapshot) => void;
  onChangeTab: (tab: DrawerTab) => void;
  onClose: () => void;
  onPauseBuilder: (projectId: string, paused: boolean) => Promise<void>;
  onSetProjectMachineLock: (projectId: string, locked: boolean) => Promise<void>;
  onSetProjectFocusOrder: (projectIds: string[]) => Promise<void>;
  onAbortBuilder: (projectId: string) => Promise<void>;
  onTriggerFeeder: (projectId: string) => Promise<void>;
  onSteerWork: (projectId: string, workItemId: string, note: string) => Promise<void>;
  onCancelWork: (projectId: string, workItemId: string, reason: string) => Promise<void>;
  onCancelOps: (execId: string) => Promise<void>;
  onReplyPending: (item: PendingReplyItem, choice: string) => Promise<void>;
  onJumpToChat: (destination: string, messageId?: string | null) => void;
  onReplyInComposer: (item: PendingReplyItem) => void;
  onSelectProject: (projectId: string) => void;
  onOpenHandoff: (session: BrowserHandoffSessionDto) => void;
  onOpenQuotas: () => void;
  onOpenInboxModal: () => void;
  onInspectDiff: (projectId: string, projectName: string) => void;
  onOpenIsoStudio: (opts?: { view?: string; projectId?: string }) => void;
  onOpenAside?: (anchor: ChatAsideAnchorDto) => void;
}

export const RunsProjectsDrawer: React.FC<RunsProjectsDrawerProps> = ({
  open,
  tab,
  focusedProjectId,
  snapshot,
  onSnapshot,
  onChangeTab,
  onClose,
  onPauseBuilder,
  onSetProjectMachineLock,
  onSetProjectFocusOrder,
  onAbortBuilder,
  onTriggerFeeder,
  onSteerWork,
  onCancelWork,
  onCancelOps,
  onReplyPending,
  onJumpToChat,
  onReplyInComposer,
  onSelectProject,
  onOpenHandoff,
  onOpenQuotas,
  onOpenInboxModal,
  onInspectDiff,
  onOpenIsoStudio,
  onOpenAside,
}) => {
  const openProductSpec = useContext(OpenProductSpecContext);
  const globalPause = snapshot.health?.global_pause ?? null;
  const [expandedProject, setExpandedProject] = useState<string | null>(focusedProjectId);
  const [steerDrafts, setSteerDrafts] = useState<Record<string, string>>({});
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [dragProjectId, setDragProjectId] = useState<string | null>(null);

  if (!open) return null;

  const moveProjectInFocusOrder = async (projectId: string, delta: -1 | 1) => {
    const ids = snapshot.projects.map((p) => p.project_id);
    const idx = ids.indexOf(projectId);
    const targetIdx = idx + delta;
    if (idx < 0 || targetIdx < 0 || targetIdx >= ids.length) return;
    const next = [...ids];
    const [moved] = next.splice(idx, 1);
    next.splice(targetIdx, 0, moved);
    await runAction(`p-order-${projectId}`, () => onSetProjectFocusOrder(next));
  };

  const reorderProjectByDrop = async (sourceId: string, targetId: string) => {
    if (!sourceId || !targetId || sourceId === targetId) return;
    const ids = snapshot.projects.map((p) => p.project_id);
    const fromIdx = ids.indexOf(sourceId);
    const toIdx = ids.indexOf(targetId);
    if (fromIdx < 0 || toIdx < 0) return;
    const next = [...ids];
    const [moved] = next.splice(fromIdx, 1);
    next.splice(toIdx, 0, moved);
    await runAction(`p-order-${sourceId}`, () => onSetProjectFocusOrder(next));
  };

  const resolveHostLabel = (hostId?: string | null): string => {
    if (!hostId) return "unbound";
    if (snapshot.cluster?.self_node?.node_id === hostId) {
      return snapshot.cluster.self_node.label || hostId;
    }
    const peer = snapshot.cluster?.peers?.find((n) => n.node_id === hostId);
    if (peer?.label) return peer.label;
    return hostId;
  };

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
                  const pauseControl = projectPauseControl(
                    globalPause,
                    run.project_id,
                    project?.builder_paused ?? false
                  );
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
                            title={pauseControl.title}
                            disabled={busyKey === `pause-${run.project_id}`}
                            onClick={() =>
                              void runAction(`pause-${run.project_id}`, () =>
                                onPauseBuilder(run.project_id, pauseControl.nextPaused)
                              )
                            }
                          >
                            {pauseControl.label}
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
            {snapshot.projects.length > 1 && (
              <div
                style={{
                  fontSize: 11,
                  color: "var(--text-muted, #94a3b8)",
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  padding: "2px 2px 4px",
                }}
              >
                <span>Focus Priority Order (drag or ↑/↓ — #1 gets highest priority)</span>
              </div>
            )}
            {snapshot.projects.length === 0 ? (
              <div className="drawer-empty">No projects registered on this daemon yet.</div>
            ) : (
              snapshot.projects.map((p, idx) => {
                const isExpanded = selectedProjectId === p.project_id;
                const online = p.host_status.status !== "host_offline";
                const workItems = snapshot.work_items_by_project[p.project_id] ?? [];
                const locked = p.machine_locked !== false;
                const hostLabel = resolveHostLabel(p.workspace_host);
                const rank = p.focus_rank ?? idx + 1;
                const pauseControl = projectPauseControl(
                  globalPause,
                  p.project_id,
                  p.builder_paused
                );
                return (
                  <div
                    key={p.project_id}
                    draggable={snapshot.projects.length > 1}
                    onDragStart={() => setDragProjectId(p.project_id)}
                    onDragOver={(e) => {
                      if (dragProjectId && dragProjectId !== p.project_id) {
                        e.preventDefault();
                      }
                    }}
                    onDrop={(e) => {
                      e.preventDefault();
                      if (dragProjectId && dragProjectId !== p.project_id) {
                        void reorderProjectByDrop(dragProjectId, p.project_id);
                      }
                      setDragProjectId(null);
                    }}
                    onDragEnd={() => setDragProjectId(null)}
                    className={`project-card ${isExpanded ? "expanded" : ""}`}
                    style={{
                      opacity: dragProjectId === p.project_id ? 0.65 : 1,
                    }}
                  >
                    <div
                      className="project-card-head"
                      role="button"
                      tabIndex={0}
                      onClick={() =>
                        setExpandedProject(isExpanded ? null : p.project_id)
                      }
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          setExpandedProject(isExpanded ? null : p.project_id);
                        }
                      }}
                    >
                      <div
                        className="project-card-title-row"
                        style={{ justifyContent: "space-between", width: "100%" }}
                      >
                        <div style={{ display: "flex", alignItems: "center", gap: 6, minWidth: 0 }}>
                          <span
                            className="mono-chip"
                            style={{
                              fontSize: 10,
                              padding: "1px 5px",
                              color: rank === 1 && !p.builder_paused ? "#38bdf8" : undefined,
                              borderColor:
                                rank === 1 && !p.builder_paused
                                  ? "rgba(56,189,248,0.45)"
                                  : undefined,
                            }}
                            title={`Focus importance rank #${rank}`}
                          >
                            #{rank}
                          </span>
                          <span className={`proj-dot ${online ? "online" : "offline"}`} />
                          <span className="project-card-name">{p.name}</span>
                          {p.builder_paused && <span className="mono-chip amber">paused</span>}
                        </div>
                        {snapshot.projects.length > 1 && (
                          <div
                            style={{ display: "inline-flex", alignItems: "center", gap: 2 }}
                            onClick={(e) => e.stopPropagation()}
                          >
                            <button
                              type="button"
                              className="btn-ghost-xs"
                              style={{ padding: "1px 5px", fontSize: 10 }}
                              disabled={idx === 0 || busyKey !== null}
                              title="Raise focus priority"
                              aria-label={`Move ${p.name} up`}
                              onClick={() => void moveProjectInFocusOrder(p.project_id, -1)}
                            >
                              ↑
                            </button>
                            <button
                              type="button"
                              className="btn-ghost-xs"
                              style={{ padding: "1px 5px", fontSize: 10 }}
                              disabled={idx === snapshot.projects.length - 1 || busyKey !== null}
                              title="Lower focus priority"
                              aria-label={`Move ${p.name} down`}
                              onClick={() => void moveProjectInFocusOrder(p.project_id, 1)}
                            >
                              ↓
                            </button>
                          </div>
                        )}
                      </div>
                      <div className="project-card-sub">
                        <span
                          title={
                            locked
                              ? `Machine locked to ${hostLabel} (stays on this host unless unlocked for dual work, user-specified, or disk pressure)`
                              : `Unlocked for cross-node dual work/testing (primary: ${hostLabel})`
                          }
                        >
                          {locked ? `🔒 ${hostLabel}` : `🔓 ${hostLabel} · dual`}
                        </span>
                        <span>·</span>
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
                    </div>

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
                            disabled={busyKey === `p-lock-${p.project_id}`}
                            title={
                              locked
                                ? `Locked to ${hostLabel} (allows automatic move on disk pressure or explicit user target). Click to unlock for dual-machine work/testing.`
                                : `Unlocked for dual-machine work & testing. Click to lock back to ${hostLabel}.`
                            }
                            onClick={() =>
                              void runAction(`p-lock-${p.project_id}`, () =>
                                onSetProjectMachineLock(p.project_id, !locked)
                              )
                            }
                          >
                            {locked ? "🔒 Locked · Unlock Dual" : "🔓 Dual-Node · Lock"}
                          </button>
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            title={pauseControl.title}
                            disabled={busyKey === `p-pause-${p.project_id}`}
                            onClick={() =>
                              void runAction(`p-pause-${p.project_id}`, () =>
                                onPauseBuilder(p.project_id, pauseControl.nextPaused)
                              )
                            }
                          >
                            {globalPause?.global_paused
                              ? pauseControl.label
                              : `${pauseControl.label} Builder`}
                          </button>
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            disabled={
                              busyKey === `p-feed-${p.project_id}` ||
                              Boolean(globalPause?.global_paused)
                            }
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
                            onClick={() => openProductSpec?.(p.project_id)}
                          >
                            Product Spec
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
          <ExecutionInboxPane
            mode="drawer"
            snapshot={snapshot}
            onSnapshot={onSnapshot}
            onExpandModal={onOpenInboxModal}
            onSelectProject={onSelectProject}
            onJumpToChat={onJumpToChat}
            onReplyInComposer={onReplyInComposer}
            onReplyPending={onReplyPending}
            onOpenHandoff={onOpenHandoff}
            onOpenQuotas={onOpenQuotas}
            onInspectDiff={onInspectDiff}
            onOpenIsoStudio={onOpenIsoStudio}
            onOpenAside={onOpenAside}
          />
        )}
      </div>
    </aside>
  );
};
