import React, { useState } from "react";
import { bridgeApi } from "./client";
import { resolveNodeDisplay } from "./studioFormatters";
import { formatWorktreeCount } from "./studioPolish";
import type { RuntimeSnapshotDto, TimeTravelStateSnapshot } from "./types";

interface TimeTravelViewProps {
  snapshot: TimeTravelStateSnapshot | null;
  cursor: number;
  totalEvents: number;
  hydrating?: boolean;
  nodeLabelMap?: Readonly<Record<string, string>>;
  isRecordingReplay?: boolean;
  recordingName?: string | null;
  resolvedDaemonSeq?: number | null;
  savedSnapshots?: RuntimeSnapshotDto[];
  /** Whether the cursor follows new events, is still playing toward the latest one, or is paused. */
  followState: "following" | "behind" | "paused";
  onSeekCursor: (cursor: number) => void;
  onJumpToLive: () => void;
  onRefreshProfiles?: () => void;
  onNotify: (msg: string, isError?: boolean) => void;
  recordingsNode?: React.ReactNode;
  onDetach?: () => void;
  isDetached?: boolean;
}

type TimeTravelTab =
  | "projects"
  | "agents"
  | "kb"
  | "workspace"
  | "tasks"
  | "instructions"
  | "responses"
  | "recordings";

export const TimeTravelView: React.FC<TimeTravelViewProps> = ({
  snapshot,
  cursor,
  totalEvents,
  hydrating = false,
  nodeLabelMap = {},
  isRecordingReplay = false,
  recordingName = null,
  resolvedDaemonSeq = null,
  savedSnapshots = [],
  followState,
  onSeekCursor,
  onJumpToLive,
  onRefreshProfiles,
  onNotify,
  recordingsNode,
  onDetach,
  isDetached = false,
}) => {
  const [tab, setTab] = useState<TimeTravelTab>("projects");
  const [branchName, setBranchName] = useState("");
  const [branchDesc, setBranchDesc] = useState("");
  const [selectedSnapshotId, setSelectedSnapshotId] = useState("");
  const [branchSwitch, setBranchSwitch] = useState(true);
  const [branching, setBranching] = useState(false);

  const effectiveSeq = resolvedDaemonSeq != null && resolvedDaemonSeq > 0 ? resolvedDaemonSeq : cursor;

  const handleBranch = async (e: React.FormEvent) => {
    e.preventDefault();
    if (isRecordingReplay && !selectedSnapshotId) {
      onNotify(
        "Branching from an offline saved recording cursor is disabled. Exit replay to branch the live timeline, or pick a saved profile snapshot.",
        true
      );
      return;
    }
    const name =
      branchName.trim() ||
      (selectedSnapshotId
        ? `branch-${selectedSnapshotId.slice(0, 12)}`
        : `branch-at-seq-${effectiveSeq}`);
    setBranching(true);
    try {
      const res = await bridgeApi.branchFromHistory({
        name,
        source_snapshot_id: selectedSnapshotId || undefined,
        up_to_seq: selectedSnapshotId ? undefined : effectiveSeq > 0 ? effectiveSeq : undefined,
        description:
          branchDesc.trim() ||
          (selectedSnapshotId
            ? `Isolated alternative execution branched from saved snapshot ${selectedSnapshotId}`
            : `Isolated alternative execution branched at daemon seq ${effectiveSeq} (event ${cursor}/${totalEvents})`),
        switch_immediately: branchSwitch,
      });
      setBranchName("");
      setBranchDesc("");
      onNotify(res.branch.summary);
      onRefreshProfiles?.();
    } catch (err) {
      onNotify(
        `Historical branch failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setBranching(false);
    }
  };

  return (
    <div className="wb-fullscreen-view">
      <header className="wb-view-header">
        <div>
          <h2>Time-Travel Inspection &amp; Branching</h2>
          <p className="wb-muted">
            Scrub to any point in history to inspect projects, agents, KB documents, workspace
            changes, outstanding tasks, active instructions, and model responses — or branch
            into an isolated alternative execution.
          </p>
        </div>
        <div className="wb-header-stats">
          <span className="wb-pill-blue">
            {hydrating ? "Hydrating live timeline…" : `Event ${cursor} / ${totalEvents}`}
          </span>
          {!hydrating && !isRecordingReplay && (
            <span
              className={followState === "following" ? "wb-pill-ok" : "wb-pill-warn"}
              data-testid="time-travel-follow"
            >
              {followState === "following"
                ? "Following live"
                : followState === "behind"
                  ? "Catching up"
                  : "Paused"}
            </span>
          )}
          {onDetach && !isDetached && (
            <button type="button" className="btn-ghost-xs" onClick={onDetach}>
              ⧉ Detach
            </button>
          )}
        </div>
      </header>

      <div className="wb-scrubber-bar">
        <button
          type="button"
          className="btn-ghost-xs"
          onClick={() => onSeekCursor(Math.max(0, cursor - 1))}
          disabled={cursor <= 0}
        >
          ◀ Prev
        </button>
        <input
          type="range"
          min={0}
          max={Math.max(0, totalEvents)}
          value={Math.min(cursor, totalEvents)}
          onChange={(e) => onSeekCursor(Number(e.target.value))}
          style={{ flex: 1 }}
          aria-label="Time-travel event cursor"
        />
        <button
          type="button"
          className="btn-ghost-xs"
          onClick={() => onSeekCursor(Math.min(totalEvents, cursor + 1))}
          disabled={cursor >= totalEvents}
        >
          Next ▶
        </button>
        <button
          type="button"
          className="btn-secondary-sm"
          onClick={onJumpToLive}
          disabled={isRecordingReplay ? cursor >= totalEvents : followState === "following"}
          title={
            followState === "following"
              ? "Already following new events as they arrive"
              : "Go to the latest event and follow new ones as they arrive"
          }
        >
          Jump to Live
        </button>
      </div>

      {/* Historical Branch Form */}
      <form className="wb-branch-bar" onSubmit={(e) => void handleBranch(e)}>
        <strong className="wb-branch-bar-label">
          {hydrating
            ? "Loading live cursor…"
            : selectedSnapshotId
              ? "Branch from snapshot:"
              : isRecordingReplay
                ? `Offline recording${recordingName ? ` (${recordingName})` : ""}:`
                : `Branch at ${resolvedDaemonSeq ? `seq #${resolvedDaemonSeq}` : `cursor #${cursor}`}:`}
        </strong>
        {savedSnapshots.length > 0 && (
          <select
            className="wb-select wb-branch-source-select"
            value={selectedSnapshotId}
            onChange={(e) => setSelectedSnapshotId(e.target.value)}
            aria-label="Branch source"
          >
            <option value="">
              {hydrating
                ? "Loading live cursor…"
                : isRecordingReplay
                  ? "Pick saved snapshot..."
                  : `Live cursor #${effectiveSeq}`}
            </option>
            {savedSnapshots.map((sn) => (
              <option key={sn.id} value={sn.id}>
                {sn.name || sn.id} ({sn.summary?.event_count ?? 0} ev)
              </option>
            ))}
          </select>
        )}
        <input
          type="text"
          className="wb-input wb-branch-name-input"
          aria-label="Branch name"
          value={branchName}
          onChange={(e) => setBranchName(e.target.value)}
          placeholder={hydrating ? "branch-name" : `branch-at-${effectiveSeq}`}
          disabled={hydrating || (isRecordingReplay && !selectedSnapshotId)}
        />
        <input
          type="text"
          className="wb-input wb-branch-desc-input"
          aria-label="Branch description"
          value={branchDesc}
          onChange={(e) => setBranchDesc(e.target.value)}
          placeholder={
            isRecordingReplay && !selectedSnapshotId
              ? "Exit recording replay or pick a snapshot to branch live state"
              : "What alternative path will you test? (optional)"
          }
          disabled={hydrating || (isRecordingReplay && !selectedSnapshotId)}
        />
        <label className="wb-check-inline">
          <input
            type="checkbox"
            checked={branchSwitch}
            onChange={(e) => setBranchSwitch(e.target.checked)}
            disabled={hydrating || (isRecordingReplay && !selectedSnapshotId)}
          />
          Switch immediately
        </label>
        <button
          type="submit"
          className="btn-primary-sm"
          disabled={hydrating || branching || (isRecordingReplay && !selectedSnapshotId)}
          title={
            hydrating
              ? "Waiting for live timeline snapshot to finish hydrating"
              : isRecordingReplay && !selectedSnapshotId
                ? "Offline saved recordings cannot rewind the live daemon log directly. Exit replay or choose a saved profile snapshot."
                : "Clone state at this historical point into an isolated profile & git worktree"
          }
        >
          {branching ? "Branching…" : "⑂ Branch Execution"}
        </button>
      </form>

      <div className="wb-filter-bar">
        <button
          type="button"
          className={`wb-filter-pill ${tab === "projects" ? "active" : ""}`}
          onClick={() => setTab("projects")}
        >
          Projects{" "}
          <span className="wb-pill-count">{hydrating ? "—" : (snapshot?.projects.length ?? 0)}</span>
        </button>
        <button
          type="button"
          className={`wb-filter-pill ${tab === "agents" ? "active" : ""}`}
          onClick={() => setTab("agents")}
        >
          Agents{" "}
          <span className="wb-pill-count">{hydrating ? "—" : (snapshot?.agents.length ?? 0)}</span>
        </button>
        <button
          type="button"
          className={`wb-filter-pill ${tab === "kb" ? "active" : ""}`}
          onClick={() => setTab("kb")}
        >
          KB Contents{" "}
          <span className="wb-pill-count">
            {hydrating ? "—" : (snapshot?.kb_documents.length ?? 0)}
          </span>
        </button>
        <button
          type="button"
          className={`wb-filter-pill ${tab === "workspace" ? "active" : ""}`}
          onClick={() => setTab("workspace")}
        >
          Workspace Changes{" "}
          <span className="wb-pill-count">
            {hydrating ? "—" : (snapshot?.workspace_changes.length ?? 0)}
          </span>
        </button>
        <button
          type="button"
          className={`wb-filter-pill ${tab === "tasks" ? "active" : ""}`}
          onClick={() => setTab("tasks")}
        >
          Outstanding Tasks{" "}
          <span className="wb-pill-count">
            {hydrating ? "—" : (snapshot?.outstanding_tasks.length ?? 0)}
          </span>
        </button>
        <button
          type="button"
          className={`wb-filter-pill ${tab === "instructions" ? "active" : ""}`}
          onClick={() => setTab("instructions")}
        >
          Active Instructions{" "}
          <span className="wb-pill-count">
            {hydrating ? "—" : (snapshot?.active_instructions.length ?? 0)}
          </span>
        </button>
        <button
          type="button"
          className={`wb-filter-pill ${tab === "responses" ? "active" : ""}`}
          onClick={() => setTab("responses")}
        >
          Model Responses{" "}
          <span className="wb-pill-count">
            {hydrating ? "—" : (snapshot?.model_responses.length ?? 0)}
          </span>
        </button>
        {recordingsNode && (
          <button
            type="button"
            className={`wb-filter-pill ${tab === "recordings" ? "active" : ""}`}
            onClick={() => setTab("recordings")}
          >
            Saved Recordings
          </button>
        )}
      </div>

      <div className="wb-view-scroll">
        {tab === "recordings" ? (
          recordingsNode
        ) : hydrating ? (
          <div className="wb-empty-card" role="status" data-testid="time-travel-hydrating">
            Hydrating live timeline &amp; state snapshot…
          </div>
        ) : !snapshot ? (
          <div className="wb-empty-card">
            Time-travel snapshot not ready yet. Scrub the timeline or load a saved recording.
          </div>
        ) : tab === "projects" ? (
          <div className="wb-inbox-grid">
            {snapshot.projects.length === 0 ? (
              <div className="wb-empty-xs">No projects existed at event #{cursor}.</div>
            ) : (
              snapshot.projects.map((p) => {
                const host = resolveNodeDisplay(p.worker_id, nodeLabelMap);
                return (
                  <div key={p.project_id} className="wb-section-box" data-testid={`tt-project-${p.project_id}`}>
                    <div className="wb-iv-head">
                      <strong>{p.name}</strong>
                      <span className="wb-pill-muted">rev {p.stack_revision}</span>
                    </div>
                    <div className="wb-meta-xs">
                      {p.project_id} · host{" "}
                      <span className="wb-host-label" title={host.title}>
                        {host.display}
                      </span>
                      {p.builder_paused ? " · PAUSED" : ""}
                    </div>
                    {p.summary && <p style={{ marginTop: 6 }}>{p.summary}</p>}
                    <div className="wb-chip-wrap" style={{ marginTop: 6 }}>
                      <span className="wb-pill-blue">{p.active_count} active</span>
                      <span className="wb-pill-muted">{p.queued_count} queued</span>
                      <span className="wb-pill-ok">{p.completed_count} done</span>
                      <span className="wb-pill-muted">
                        {formatWorktreeCount(p.worktrees_count)}
                      </span>
                    </div>
                  </div>
                );
              })
            )}
          </div>
        ) : tab === "agents" ? (
          <div className="wb-inbox-grid">
            {snapshot.agents.length === 0 ? (
              <div className="wb-empty-xs">No agents existed at event #{cursor}.</div>
            ) : (
              snapshot.agents.map((a, idx) => {
                const node = resolveNodeDisplay(a.worker_id, nodeLabelMap);
                return (
                  <div key={`${a.project_id}:${a.harness}:${idx}`} className="wb-section-box">
                    <div className="wb-iv-head">
                      <strong>
                        {a.project_id} · {a.harness}
                      </strong>
                      <span className="wb-pill-blue">{a.status}</span>
                    </div>
                    <div className="wb-meta-xs">
                      {a.model} · node{" "}
                      <span className="wb-host-label" title={node.title}>
                        {node.display}
                      </span>{" "}
                      · {a.input_tokens} in / {a.output_tokens} out
                    </div>
                    {a.active_tool && (
                      <div className="wb-meta-xs">Active tool: {a.active_tool}</div>
                    )}
                    {a.reasoning_summary && (
                      <div className="wb-callout-reasoning" style={{ marginTop: 6 }}>
                        {a.reasoning_summary}
                      </div>
                    )}
                    {a.rolling_summary && <p style={{ marginTop: 6 }}>{a.rolling_summary}</p>}
                  </div>
                );
              })
            )}
          </div>
        ) : tab === "kb" ? (
          <div className="wb-list-compact">
            {snapshot.kb_documents.length === 0 ? (
              <div className="wb-empty-xs">No KB documents at event #{cursor}.</div>
            ) : (
              snapshot.kb_documents.map((doc) => (
                <details
                  key={`${doc.project_id}:${doc.slug}`}
                  className="wb-collapsible"
                  open={snapshot.kb_documents.length <= 4}
                >
                  <summary>
                    <span>
                      <strong>{doc.project_id}</strong> / {doc.title} ({doc.slug}.md)
                    </span>
                  </summary>
                  <pre className="wb-code-block">{doc.content || "(content not captured)"}</pre>
                </details>
              ))
            )}
          </div>
        ) : tab === "workspace" ? (
          <div className="wb-list-compact">
            {snapshot.workspace_changes.length === 0 ? (
              <div className="wb-empty-xs">No workspace file changes at event #{cursor}.</div>
            ) : (
              snapshot.workspace_changes.map((wc, idx) => (
                <details key={`${wc.project_id}:${wc.path}:${idx}`} className="wb-collapsible">
                  <summary>
                    <span>
                      <code>{wc.path}</code> ({wc.project_id} · {wc.status})
                    </span>
                    <span className="wb-mono-xs">
                      +{wc.added_lines} / -{wc.removed_lines}
                    </span>
                  </summary>
                  <pre className="wb-code-block">
                    {wc.unified_diff || "(no unified diff captured at this event)"}
                  </pre>
                </details>
              ))
            )}
          </div>
        ) : tab === "tasks" ? (
          <div className="wb-list-compact">
            {snapshot.outstanding_tasks.length === 0 ? (
              <div className="wb-empty-xs">No outstanding tasks at event #{cursor}.</div>
            ) : (
              snapshot.outstanding_tasks.map((t) => (
                <div key={`${t.project_id}:${t.work_id}`} className="wb-section-box">
                  <div className="wb-iv-head">
                    <strong>
                      {t.title} ({t.work_id})
                    </strong>
                    <span className={`wb-pill-muted status-${t.status}`}>{t.status}</span>
                  </div>
                  <div className="wb-meta-xs">
                    {t.project_id} · priority {t.priority} · agent {t.agent_name}
                  </div>
                  {t.summary && <p style={{ marginTop: 4 }}>{t.summary}</p>}
                </div>
              ))
            )}
          </div>
        ) : tab === "instructions" ? (
          <div className="wb-list-compact">
            {snapshot.active_instructions.length === 0 ? (
              <div className="wb-empty-xs">No active composable instructions at event #{cursor}.</div>
            ) : (
              snapshot.active_instructions.map((ins) => (
                <div key={ins.id} className="wb-section-box">
                  <div className="wb-iv-head">
                    <strong>{ins.name}</strong>
                    <span className="wb-pill-muted">
                      {ins.kind} · {ins.scope}
                    </span>
                  </div>
                  <pre className="wb-code-preview">{ins.directive_preview}</pre>
                </div>
              ))
            )}
          </div>
        ) : (
          <div className="wb-list-compact">
            {snapshot.model_responses.length === 0 ? (
              <div className="wb-empty-xs">No model responses recorded up to event #{cursor}.</div>
            ) : (
              snapshot.model_responses.map((mr, idx) => (
                <div key={idx} className="wb-section-box">
                  <div className="wb-iv-head">
                    <strong>
                      {mr.lane} · {mr.model}
                    </strong>
                    <span className="wb-mono-xs">
                      tick #{mr.tick} · {mr.input_tokens} in / {mr.output_tokens} out
                    </span>
                  </div>
                  {mr.project_id && <div className="wb-meta-xs">Project: {mr.project_id}</div>}
                  <pre className="wb-code-preview">{mr.preview}</pre>
                </div>
              ))
            )}
          </div>
        )}
      </div>
    </div>
  );
};
