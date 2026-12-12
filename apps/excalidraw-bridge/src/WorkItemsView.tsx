import React, { useCallback, useEffect, useMemo, useState } from "react";
import { bridgeApi } from "./client";
import type {
  CheckpointRecoveryAssessmentDto,
  ExecutionCheckpointDto,
  MachineCapacityDto,
  WorkItemDetailDto,
  WorkItemSummaryRow,
} from "./types";

interface WorkItemsViewProps {
  initialSelection?: { projectId: string; workItemId: string } | null;
  clusterMachines: MachineCapacityDto[];
  workbenchEpoch: number;
  onOpenFileDiff: (projectId: string, path: string) => void;
  onTraceMessage: (messageId: string) => void;
  onFocusIsoNode: (nodeId: string) => void;
  onNotify: (msg: string, isError?: boolean) => void;
}

function fmtDateTime(iso?: string | null): string {
  if (!iso) return "—";
  try {
    return new Date(iso).toLocaleString([], {
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
  } catch {
    return iso;
  }
}

export const WorkItemsView: React.FC<WorkItemsViewProps> = ({
  initialSelection,
  clusterMachines,
  workbenchEpoch,
  onOpenFileDiff,
  onTraceMessage,
  onFocusIsoNode,
  onNotify,
}) => {
  const [items, setItems] = useState<WorkItemSummaryRow[]>([]);
  const [checkpoints, setCheckpoints] = useState<ExecutionCheckpointDto[]>([]);
  const [selected, setSelected] = useState<{ projectId: string; workItemId: string } | null>(
    initialSelection ?? null
  );
  const [detail, setDetail] = useState<WorkItemDetailDto | null>(null);
  const [filterProject, setFilterProject] = useState<string>("all");
  const [filterStatus, setFilterStatus] = useState<string>("all");
  const [search, setSearch] = useState("");
  const [loading, setLoading] = useState(false);

  // Evidence form (ANV-23 / ANV-31 canonical backend kinds)
  const [evOpen, setEvOpen] = useState(false);
  const [evKind, setEvKind] = useState("test_output");
  const [evTitle, setEvTitle] = useState("");
  const [evSummary, setEvSummary] = useState("");
  const [evBefore, setEvBefore] = useState("");
  const [evAfter, setEvAfter] = useState("");
  const [evVersion, setEvVersion] = useState("");
  const [evBehavior, setEvBehavior] = useState("");
  const [evCommand, setEvCommand] = useState("");

  // Reopen form (ANV-23)
  const [reopenReason, setReopenReason] = useState("");
  const [showReopen, setShowReopen] = useState(false);

  // Checkpoint recovery state (ANV-19)
  const [assessments, setAssessments] = useState<
    Record<string, CheckpointRecoveryAssessmentDto>
  >({});
  const [resumeTargetHarness, setResumeTargetHarness] = useState<string>("codex");
  const [resumeTargetMachine, setResumeTargetMachine] = useState<string>("");
  const [resumeTargetModel, setResumeTargetModel] = useState<string>("");
  const [resumeNote, setResumeNote] = useState<string>("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (initialSelection) {
      setSelected(initialSelection);
    }
  }, [initialSelection]);

  const loadList = useCallback(async () => {
    setLoading(true);
    try {
      const [wiRes, cpRes] = await Promise.all([
        bridgeApi.listAllWorkItems(),
        bridgeApi.listExecutionCheckpoints(),
      ]);
      setItems(wiRes.items);
      setCheckpoints(cpRes.checkpoints);
      if (!selected && wiRes.items.length > 0) {
        setSelected({
          projectId: wiRes.items[0].project_id,
          workItemId: wiRes.items[0].work_item_id,
        });
      }
    } catch (err) {
      onNotify(
        `Failed to load work items: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setLoading(false);
    }
  }, [onNotify, selected]);

  const loadDetail = useCallback(
    async (sel: { projectId: string; workItemId: string }) => {
      try {
        const res = await bridgeApi.getWorkItemDetail(sel.projectId, sel.workItemId);
        setDetail(res.detail);
      } catch (err) {
        onNotify(
          `Failed to load work item detail: ${err instanceof Error ? err.message : String(err)}`,
          true
        );
      }
    },
    [onNotify]
  );

  useEffect(() => {
    void loadList();
  }, [workbenchEpoch]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (selected) {
      void loadDetail(selected);
    } else {
      setDetail(null);
    }
  }, [selected, loadDetail, workbenchEpoch]);

  const projectOptions = useMemo(() => {
    const map = new Map<string, string>();
    for (const i of items) map.set(i.project_id, i.project_name);
    return Array.from(map.entries());
  }, [items]);

  const filteredItems = useMemo(() => {
    const q = search.trim().toLowerCase();
    return items.filter((i) => {
      if (filterProject !== "all" && i.project_id !== filterProject) return false;
      if (filterStatus !== "all" && i.status !== filterStatus) return false;
      if (
        q &&
        !i.title.toLowerCase().includes(q) &&
        !i.work_item_id.toLowerCase().includes(q) &&
        !i.permanent_uri.toLowerCase().includes(q)
      ) {
        return false;
      }
      return true;
    });
  }, [items, filterProject, filterStatus, search]);

  const handleAttachEvidence = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!detail || !evTitle.trim()) return;
    setBusy(true);
    try {
      const res = await bridgeApi.recordWorkEvidence(detail.project_id, detail.work_item_id, {
        kind: evKind,
        title: evTitle.trim(),
        summary: evSummary.trim() || evTitle.trim(),
        status: "passed",
        before_artifact: evBefore.trim() || null,
        after_artifact: evAfter.trim() || null,
        running_version: evVersion.trim() || null,
        observed_behavior: evBehavior.trim() || null,
        command: evCommand.trim() || null,
      });
      setDetail(res.detail);
      setEvTitle("");
      setEvSummary("");
      setEvBefore("");
      setEvAfter("");
      setEvVersion("");
      setEvBehavior("");
      setEvCommand("");
      setEvOpen(false);
      onNotify("Verification evidence recorded.");
      void loadList();
    } catch (err) {
      onNotify(
        `Record evidence failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setBusy(false);
    }
  };

  const handleReview = async (accepted: boolean) => {
    if (!detail) return;
    setBusy(true);
    try {
      const res = await bridgeApi.acknowledgeWorkReview(
        detail.project_id,
        detail.work_item_id,
        accepted,
        accepted ? "Evidence verified and accepted" : "Rejected in review"
      );
      setDetail(res.detail);
      onNotify(accepted ? "Work item approved." : "Work item flagged.");
      void loadList();
    } catch (err) {
      onNotify(
        `Review update failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setBusy(false);
    }
  };

  const handleReopen = async () => {
    if (!detail || !reopenReason.trim()) return;
    setBusy(true);
    try {
      const res = await bridgeApi.reopenWorkItem(
        detail.project_id,
        detail.work_item_id,
        reopenReason.trim()
      );
      setDetail(res.detail);
      setReopenReason("");
      setShowReopen(false);
      onNotify("Work item reopened and queued for execution.");
      void loadList();
    } catch (err) {
      onNotify(
        `Reopen failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setBusy(false);
    }
  };

  const handleCaptureCheckpoint = async () => {
    if (!detail) return;
    setBusy(true);
    try {
      await bridgeApi.captureExecutionCheckpoint(
        detail.project_id,
        detail.assigned_thread_id ?? undefined,
        "Manual operator checkpoint"
      );
      onNotify("Execution checkpoint captured (objective + workspace snapshot).");
      void loadDetail({ projectId: detail.project_id, workItemId: detail.work_item_id });
      void loadList();
    } catch (err) {
      onNotify(
        `Capture checkpoint failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setBusy(false);
    }
  };

  const handleAssessCheckpoint = async (cpId: string) => {
    setBusy(true);
    try {
      const res = await bridgeApi.assessCheckpointRecovery(cpId);
      setAssessments((prev) => ({ ...prev, [cpId]: res.assessment }));
    } catch (err) {
      onNotify(
        `Assess failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setBusy(false);
    }
  };

  const handleResumeCheckpoint = async (cpId: string) => {
    setBusy(true);
    try {
      const res = await bridgeApi.resumeFromCheckpoint(cpId, {
        target_harness: resumeTargetHarness || undefined,
        target_worker_id: resumeTargetMachine || undefined,
        target_model: resumeTargetModel.trim() || undefined,
        extra_instructions: resumeNote.trim() || undefined,
      });
      setAssessments((prev) => ({ ...prev, [cpId]: res.result.assessment }));
      onNotify(res.result.message);
      void loadList();
      if (selected) void loadDetail(selected);
    } catch (err) {
      onNotify(
        `Resume failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="wb-fullscreen-view">
      <header className="wb-view-header">
        <div>
          <h2>Work Items, Evidence &amp; Checkpoints</h2>
          <p className="wb-muted">
            Every work item has a permanent URI, complete lifecycle, evidence-based review,
            and cross-agent recovery checkpoints.
          </p>
        </div>
        <div className="wb-header-stats">
          <span className="wb-pill-muted">{items.length} work items</span>
          <span className="wb-pill-blue">{checkpoints.length} checkpoints</span>
          <button
            type="button"
            className="btn-secondary-sm"
            onClick={() => void loadList()}
            disabled={loading}
          >
            ↻ Refresh
          </button>
        </div>
      </header>

      <div className="wb-master-detail">
        {/* Left List */}
        <aside className="wb-master-pane">
          <div className="wb-filter-stack">
            <input
              type="text"
              className="wb-input"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="Search title, ID, or anvil:// URI…"
            />
            <div className="wb-form-row">
              <select
                className="wb-select"
                value={filterProject}
                onChange={(e) => setFilterProject(e.target.value)}
              >
                <option value="all">All projects</option>
                {projectOptions.map(([id, name]) => (
                  <option key={id} value={id}>
                    {name}
                  </option>
                ))}
              </select>
              <select
                className="wb-select"
                value={filterStatus}
                onChange={(e) => setFilterStatus(e.target.value)}
              >
                <option value="all">All statuses</option>
                <option value="active">active</option>
                <option value="queued">queued</option>
                <option value="completed">completed</option>
                <option value="failed">failed</option>
                <option value="cancelled">cancelled</option>
              </select>
            </div>
          </div>

          <div className="wb-master-list">
            {filteredItems.map((row) => {
              const isSel =
                selected?.projectId === row.project_id &&
                selected?.workItemId === row.work_item_id;
              return (
                <button
                  key={`${row.project_id}:${row.work_item_id}`}
                  type="button"
                  className={`wb-master-row ${isSel ? "selected" : ""}`}
                  onClick={() =>
                    setSelected({
                      projectId: row.project_id,
                      workItemId: row.work_item_id,
                    })
                  }
                >
                  <div className="wb-iv-head">
                    <strong>{row.title}</strong>
                    <span className={`wb-pill-muted status-${row.status}`}>{row.status}</span>
                  </div>
                  <div className="wb-meta-xs">
                    {row.project_name} · {row.work_item_id} · {row.agent_name}
                    {row.assigned_machine ? ` @ ${row.assigned_machine}` : ""}
                  </div>
                  <div className="wb-chip-wrap" style={{ marginTop: 4 }}>
                    {row.review_status === "pending_review" && (
                      <span className="wb-pill-warn">Needs Inspection</span>
                    )}
                    {row.review_status === "approved" && (
                      <span className="wb-pill-ok">Approved ✓</span>
                    )}
                    {row.evidence_count > 0 && (
                      <span className="wb-pill-muted">{row.evidence_count} evidence</span>
                    )}
                    {row.files_modified_count > 0 && (
                      <span className="wb-pill-muted">{row.files_modified_count} files</span>
                    )}
                  </div>
                </button>
              );
            })}
            {filteredItems.length === 0 && (
              <div className="wb-empty-xs" style={{ padding: 16 }}>
                No work items match the filter.
              </div>
            )}
          </div>
        </aside>

        {/* Right Detail */}
        <section className="wb-detail-pane">
          {!detail ? (
            <div className="wb-empty-hero">
              <h3>Select a work item</h3>
              <p className="wb-muted">
                Inspect its permanent identity, creation reason, dependencies, files modified,
                verification evidence, and checkpoints.
              </p>
            </div>
          ) : (
            <div className="wb-detail-scroll">
              <div className="wb-detail-head">
                <div>
                  <code className="wb-uri-pill">{detail.permanent_uri}</code>
                  <h3>{detail.title}</h3>
                  <div className="wb-chip-wrap">
                    <span className={`wb-pill-muted status-${detail.status}`}>
                      {detail.status}
                    </span>
                    <span className="wb-pill-blue">
                      Review: {detail.review_status.replace(/_/g, " ")}
                    </span>
                    <span className="wb-pill-muted">Priority {detail.priority}</span>
                    <span className="wb-pill-muted">Agent: {detail.assigned_agent}</span>
                    {detail.assigned_machine && (
                      <span className="wb-pill-muted">Machine: {detail.assigned_machine}</span>
                    )}
                    {detail.reopen_count > 0 && (
                      <span className="wb-pill-warn">Reopened ×{detail.reopen_count}</span>
                    )}
                  </div>
                </div>
                <div className="wb-btn-row">
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    onClick={() => void handleCaptureCheckpoint()}
                    disabled={busy}
                  >
                    Save Checkpoint
                  </button>
                  <button
                    type="button"
                    className="btn-ghost-xs"
                    onClick={() => onFocusIsoNode(`project:${detail.project_id}`)}
                  >
                    Show in Factory
                  </button>
                </div>
              </div>

              {/* Original Request & Creation Reason */}
              <div className="wb-card-grid-2">
                <div className="wb-section-box">
                  <div className="wb-section-label">Original User Request</div>
                  <p>{detail.original_request || detail.prompt}</p>
                  {detail.source_messages.length > 0 && (
                    <div className="wb-chip-wrap" style={{ marginTop: 6 }}>
                      {detail.source_messages.map((m) => (
                        <button
                          key={m.message_id}
                          type="button"
                          className="btn-link-chip"
                          onClick={() => onTraceMessage(m.message_id)}
                        >
                          Trace Msg #{m.history_seq} →
                        </button>
                      ))}
                    </div>
                  )}
                </div>
                <div className="wb-section-box">
                  <div className="wb-section-label">Why It Was Created &amp; Completion Summary</div>
                  <p>
                    <strong>Origin ({detail.origin}):</strong>{" "}
                    {detail.creation_reason || "Queued for project execution."}
                  </p>
                  {detail.completion_summary && (
                    <div className="wb-callout-ok" style={{ marginTop: 8 }}>
                      <strong>Completion Summary:</strong> {detail.completion_summary}
                    </div>
                  )}
                  {detail.last_reopen_reason && (
                    <div className="wb-alert-warn" style={{ marginTop: 8 }}>
                      <strong>Last Reopen Reason:</strong> {detail.last_reopen_reason}
                    </div>
                  )}
                </div>
              </div>

              {/* ANV-23 Evidence-Based Completion */}
              <div className="wb-section-box">
                <div className="wb-iv-head">
                  <div className="wb-section-label">
                    Verification Evidence ({detail.verification_evidence.length})
                    {detail.delivery_kind && (
                      <span
                        className="wb-pill-muted"
                        style={{ marginLeft: 8, fontWeight: 600 }}
                      >
                        {detail.delivery_kind === "qa_only" ? "QA-only" : "Coding delivery"}
                      </span>
                    )}
                    {detail.delivery_kind !== "qa_only" && (
                      <span
                        className="wb-pill-muted"
                        style={{
                          marginLeft: 6,
                          background: detail.has_implementation_evidence ? "#dcfce7" : "#fef3c7",
                          color: detail.has_implementation_evidence ? "#166534" : "#92400e",
                        }}
                      >
                        {detail.has_implementation_evidence
                          ? "Implementation verified"
                          : "Implementation evidence pending"}
                      </span>
                    )}
                  </div>
                  <div className="wb-btn-row">
                    <button
                      type="button"
                      className="btn-secondary-sm"
                      onClick={() => setEvOpen((v) => !v)}
                    >
                      {evOpen ? "Cancel" : "+ Attach Evidence"}
                    </button>
                    {detail.status === "completed" && (
                      <>
                        <button
                          type="button"
                          className="btn-primary-sm"
                          disabled={busy || detail.review_status === "approved"}
                          onClick={() => void handleReview(true)}
                        >
                          ✓ Approve Completion
                        </button>
                        <button
                          type="button"
                          className="btn-danger-sm"
                          disabled={busy}
                          onClick={() => setShowReopen((v) => !v)}
                        >
                          ↺ Reopen Work
                        </button>
                      </>
                    )}
                  </div>
                </div>

                {showReopen && (
                  <div className="wb-inline-reply-box" style={{ marginTop: 8 }}>
                    <input
                      type="text"
                      className="wb-input"
                      value={reopenReason}
                      onChange={(e) => setReopenReason(e.target.value)}
                      placeholder="Explain why the evidence does not satisfy the original request..."
                    />
                    <button
                      type="button"
                      className="btn-danger-sm"
                      disabled={busy || !reopenReason.trim()}
                      onClick={() => void handleReopen()}
                    >
                      Confirm Reopen
                    </button>
                  </div>
                )}

                {evOpen && (
                  <form className="wb-form-stack" style={{ marginTop: 8 }} onSubmit={(e) => void handleAttachEvidence(e)}>
                    <div className="wb-form-row">
                      <select
                        className="wb-select"
                        value={evKind}
                        onChange={(e) => setEvKind(e.target.value)}
                      >
                        <option value="test_output">Test Suite Output</option>
                        <option value="command_check">Command Check</option>
                        <option value="git_diff">Code Diff Verification</option>
                        <option value="screenshot_pair">UI Before/After Screenshots</option>
                        <option value="deployment_check">Deployment Version &amp; Behavior</option>
                        <option value="human_trier">QA Observation (Human Trier)</option>
                        <option value="note">Note</option>
                      </select>
                      <input
                        type="text"
                        className="wb-input"
                        value={evTitle}
                        onChange={(e) => setEvTitle(e.target.value)}
                        placeholder="Evidence title"
                        required
                      />
                    </div>
                    <textarea
                      className="wb-textarea"
                      rows={2}
                      value={evSummary}
                      onChange={(e) => setEvSummary(e.target.value)}
                      placeholder="What was verified and observed..."
                    />
                    <div className="wb-form-row">
                      <input
                        type="text"
                        className="wb-input"
                        value={evBefore}
                        onChange={(e) => setEvBefore(e.target.value)}
                        placeholder="Before artifact path / URL (optional)"
                      />
                      <input
                        type="text"
                        className="wb-input"
                        value={evAfter}
                        onChange={(e) => setEvAfter(e.target.value)}
                        placeholder="After artifact path / URL (optional)"
                      />
                    </div>
                    <div className="wb-form-row">
                      <input
                        type="text"
                        className="wb-input"
                        value={evVersion}
                        onChange={(e) => setEvVersion(e.target.value)}
                        placeholder="Running version / commit (optional)"
                      />
                      <input
                        type="text"
                        className="wb-input"
                        value={evBehavior}
                        onChange={(e) => setEvBehavior(e.target.value)}
                        placeholder="Observed live behavior (optional)"
                      />
                    </div>
                    <input
                      type="text"
                      className="wb-input"
                      value={evCommand}
                      onChange={(e) => setEvCommand(e.target.value)}
                      placeholder="Verification command run (optional)"
                    />
                    <button type="submit" className="btn-primary-sm" disabled={busy}>
                      Save Verification Evidence
                    </button>
                  </form>
                )}

                {detail.verification_evidence.length === 0 ? (
                  <div className="wb-empty-xs" style={{ marginTop: 8 }}>
                    No supporting evidence attached yet.
                  </div>
                ) : (
                  <div className="wb-list-compact" style={{ marginTop: 8 }}>
                    {detail.verification_evidence.map((ev, idx) => (
                      <div key={ev.id ?? idx} className="wb-evidence-card">
                        <div className="wb-iv-head">
                          <strong>{ev.title}</strong>
                          <span className={`wb-pill-muted status-${ev.status}`}>
                            {ev.kind} · {ev.status}
                          </span>
                        </div>
                        <p>{ev.summary}</p>
                        {(ev.before_artifact || ev.after_artifact) && (
                          <div className="wb-before-after">
                            {ev.before_artifact && (
                              <div>
                                <span className="wb-section-label">Before</span>
                                <code>{ev.before_artifact}</code>
                              </div>
                            )}
                            {ev.after_artifact && (
                              <div>
                                <span className="wb-section-label">After</span>
                                <code>{ev.after_artifact}</code>
                              </div>
                            )}
                          </div>
                        )}
                        {ev.running_version && (
                          <div className="wb-meta-xs">
                            Version: <strong>{ev.running_version}</strong>
                          </div>
                        )}
                        {ev.observed_behavior && (
                          <div className="wb-meta-xs">
                            Observed: {ev.observed_behavior}
                          </div>
                        )}
                        {ev.command && (
                          <div className="wb-meta-xs">
                            Command: <code>{ev.command}</code>
                            {ev.exit_code !== null && ev.exit_code !== undefined
                              ? ` (exit ${ev.exit_code})`
                              : ""}
                          </div>
                        )}
                      </div>
                    ))}
                  </div>
                )}
              </div>

              {/* Dependencies & Files Modified */}
              <div className="wb-card-grid-2">
                <div className="wb-section-box">
                  <div className="wb-section-label">
                    Dependencies ({detail.dependencies.length})
                  </div>
                  {detail.dependencies.length === 0 ? (
                    <div className="wb-empty-xs">No upstream dependencies.</div>
                  ) : (
                    <div className="wb-list-compact">
                      {detail.dependencies.map((d) => (
                        <button
                          key={d.work_item_id}
                          type="button"
                          className="wb-clickable-row"
                          onClick={() =>
                            setSelected({
                              projectId: detail.project_id,
                              workItemId: d.work_item_id,
                            })
                          }
                        >
                          <div className="wb-iv-head">
                            <strong>{d.title}</strong>
                            <span className={d.satisfied ? "wb-pill-ok" : "wb-pill-warn"}>
                              {d.status}
                            </span>
                          </div>
                        </button>
                      ))}
                    </div>
                  )}
                </div>

                <div className="wb-section-box">
                  <div className="wb-section-label">
                    Files Modified ({detail.files_modified.length})
                  </div>
                  {detail.files_modified.length === 0 ? (
                    <div className="wb-empty-xs">No modified files recorded.</div>
                  ) : (
                    <div className="wb-list-compact">
                      {detail.files_modified.map((f) => (
                        <button
                          key={f}
                          type="button"
                          className="wb-clickable-row"
                          onClick={() => onOpenFileDiff(detail.project_id, f)}
                        >
                          <code>{f}</code>
                        </button>
                      ))}
                    </div>
                  )}
                </div>
              </div>

              {/* ANV-19 Checkpoints & Cross-Agent Recovery */}
              <div className="wb-section-box">
                <div className="wb-section-label">
                  Execution Checkpoints &amp; Recovery ({detail.checkpoints.length})
                </div>
                {detail.checkpoints.length === 0 ? (
                  <div className="wb-empty-xs">
                    No checkpoints captured for this project yet. Click <em>Save Checkpoint</em>{" "}
                    above or let Anvil auto-checkpoint on disconnect/crash/quota exhaustion.
                  </div>
                ) : (
                  <div className="wb-list-compact">
                    {detail.checkpoints.map((cp) => {
                      const assess = assessments[cp.checkpoint_id];
                      return (
                        <div key={cp.checkpoint_id} className="wb-checkpoint-card">
                          <div className="wb-iv-head">
                            <strong>
                              {cp.harness_kind} · {cp.model} ({cp.worker_id})
                            </strong>
                            <span className="wb-pill-muted">
                              {cp.trigger_reason} · {cp.status}
                            </span>
                          </div>
                          <div className="wb-meta-xs">
                            Captured {fmtDateTime(cp.created_at)} · Ref{" "}
                            <code>{cp.git_checkpoint_ref || cp.git_head || "workspace"}</code> ·{" "}
                            {cp.dirty_files.length} dirty file(s)
                          </div>
                          <p style={{ margin: "6px 0" }}>
                            <strong>Objective:</strong> {cp.objective}
                          </p>
                          {cp.outstanding_actions.length > 0 && (
                            <div className="wb-meta-xs">
                              Outstanding: {cp.outstanding_actions.join(" • ")}
                            </div>
                          )}

                          {assess && (
                            <div className="wb-assess-box">
                              <div>
                                <strong>Workspace drift:</strong>{" "}
                                {assess.workspace_drifted ? "Yes (changed since capture)" : "Clean"}
                              </div>
                              <div>
                                <strong>Already succeeded:</strong>{" "}
                                {assess.already_succeeded_actions.length > 0
                                  ? assess.already_succeeded_actions.join(" • ")
                                  : "None detected"}
                              </div>
                              <div>
                                <strong>Still outstanding:</strong>{" "}
                                {assess.still_outstanding_actions.length > 0
                                  ? assess.still_outstanding_actions.join(" • ")
                                  : "All actions appear satisfied"}
                              </div>
                            </div>
                          )}

                          <div className="wb-resume-bar">
                            <select
                              className="wb-select"
                              value={resumeTargetHarness}
                              onChange={(e) => setResumeTargetHarness(e.target.value)}
                              aria-label="Target harness"
                            >
                              <option value="pi">pi</option>
                              <option value="codex">codex</option>
                              <option value="claude">claude</option>
                              <option value="agy">agy</option>
                            </select>
                            <select
                              className="wb-select"
                              value={resumeTargetMachine}
                              onChange={(e) => setResumeTargetMachine(e.target.value)}
                              aria-label="Target machine"
                            >
                              <option value="">Same / Auto machine</option>
                              {clusterMachines.map((m) => (
                                <option key={m.node_id} value={m.node_id}>
                                  {m.node_label}
                                </option>
                              ))}
                            </select>
                            <input
                              type="text"
                              className="wb-input"
                              value={resumeTargetModel}
                              onChange={(e) => setResumeTargetModel(e.target.value)}
                              placeholder="Model override (optional)"
                            />
                            <input
                              type="text"
                              className="wb-input"
                              value={resumeNote}
                              onChange={(e) => setResumeNote(e.target.value)}
                              placeholder="Extra recovery instructions (optional)"
                            />
                            <button
                              type="button"
                              className="btn-secondary-sm"
                              disabled={busy}
                              onClick={() => void handleAssessCheckpoint(cp.checkpoint_id)}
                            >
                              Check Progress
                            </button>
                            <button
                              type="button"
                              className="btn-primary-sm"
                              disabled={busy}
                              onClick={() => void handleResumeCheckpoint(cp.checkpoint_id)}
                            >
                              Resume Here
                            </button>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>

              {/* Steering & Lifecycle Timeline */}
              <div className="wb-card-grid-2">
                <div className="wb-section-box">
                  <div className="wb-section-label">
                    Conversation &amp; Steering History ({detail.steering_history.length})
                  </div>
                  {detail.steering_history.length === 0 ? (
                    <div className="wb-empty-xs">No steering directives recorded.</div>
                  ) : (
                    <div className="wb-list-compact">
                      {detail.steering_history.map((s) => (
                        <div key={s.id} className="wb-mini-row">
                          <span>{s.directive}</span>
                          <span className="wb-meta-xs">{fmtDateTime(s.created_at)}</span>
                        </div>
                      ))}
                    </div>
                  )}
                </div>

                <div className="wb-section-box">
                  <div className="wb-section-label">
                    Navigable Lifecycle History ({detail.lifecycle_history.length})
                  </div>
                  {detail.lifecycle_history.length === 0 ? (
                    <div className="wb-empty-xs">No lifecycle events recorded.</div>
                  ) : (
                    <div className="wb-list-compact">
                      {detail.lifecycle_history.map((le) => (
                        <div key={`${le.seq}-${le.timestamp}`} className="wb-mini-row">
                          <span className="wb-pill-muted">{le.kind}</span>
                          <span>{le.summary}</span>
                          <span className="wb-meta-xs">
                            {le.actor} · {fmtDateTime(le.timestamp)}
                          </span>
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              </div>
            </div>
          )}
        </section>
      </div>
    </div>
  );
};
