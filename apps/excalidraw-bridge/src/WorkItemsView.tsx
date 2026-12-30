import React, { useCallback, useDeferredValue, useEffect, useMemo, useRef, useState } from "react";
import { bridgeApi } from "./client";
import { ChatMarkdown } from "./ChatMarkdown";
import { InlineCodeText } from "./InlineCodeText";
import { resolveFocusRestoreTarget } from "./studioA11y";
import { buildNodeLabelMap, resolveNodeDisplay } from "./studioFormatters";
import {
  pageForItemIndex,
  paginateItems,
  sortWorkItemsDefault,
  WORK_ITEMS_PAGE_SIZE,
} from "./studioPolish";
import type {
  CheckpointRecoveryAssessmentDto,
  ExecutionCheckpointDto,
  MachineCapacityDto,
  WorkItemDetailDto,
  WorkItemSummaryRow,
} from "./types";

interface WorkItemsViewProps {
  initialSelection?: { projectId: string; workItemId: string } | null;
  /** Reports the open item so the app can keep the URL deep-linkable (ANV-18). */
  onSelectionChange: (selection: { projectId: string; workItemId: string }) => void;
  clusterMachines: MachineCapacityDto[];
  nodeLabelMap?: Readonly<Record<string, string>>;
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

function isImageArtifact(pathOrUrl?: string | null): boolean {
  if (!pathOrUrl) return false;
  return /\.(png|jpe?g|webp|gif|svg|bmp)(\?.*)?$/i.test(pathOrUrl.trim());
}

function artifactSrc(pathOrUrl: string): string {
  const trimmed = pathOrUrl.trim();
  if (/^(https?:\/\/|data:image\/|\/api\/)/i.test(trimmed)) return trimmed;
  return bridgeApi.evidenceArtifactUrl(trimmed);
}

interface CheckpointResumeDraft {
  harness: string;
  machine: string;
  model: string;
  note: string;
}

export const WorkItemsView: React.FC<WorkItemsViewProps> = ({
  initialSelection,
  onSelectionChange,
  clusterMachines,
  nodeLabelMap,
  workbenchEpoch,
  onOpenFileDiff,
  onTraceMessage,
  onFocusIsoNode,
  onNotify,
}) => {
  const effectiveNodeLabelMap = useMemo(() => {
    const merged: Record<string, string> = { ...(nodeLabelMap ?? {}) };
    const fromMachines = buildNodeLabelMap(clusterMachines);
    for (const [k, v] of Object.entries(fromMachines)) {
      if (!merged[k]) merged[k] = v;
    }
    return merged;
  }, [nodeLabelMap, clusterMachines]);
  const [items, setItems] = useState<WorkItemSummaryRow[]>([]);
  const [checkpoints, setCheckpoints] = useState<ExecutionCheckpointDto[]>([]);
  const [selected, setSelected] = useState<{ projectId: string; workItemId: string } | null>(
    initialSelection ?? null
  );
  const [detail, setDetail] = useState<WorkItemDetailDto | null>(null);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [filterProject, setFilterProject] = useState<string>("all");
  const [filterStatus, setFilterStatus] = useState<string>("all");
  const [search, setSearch] = useState("");
  const deferredSearch = useDeferredValue(search);
  const [listPage, setListPage] = useState(1);
  const masterListRef = useRef<HTMLDivElement | null>(null);
  const [loading, setLoading] = useState(false);
  const [listState, setListState] = useState<"loading" | "ready" | "error">("loading");
  // The parent passes a new callback every render; reading it from a ref keeps the loaders stable.
  const onNotifyRef = useRef(onNotify);
  onNotifyRef.current = onNotify;

  // Evidence form (ANV-23 / ANV-31 canonical backend kinds)
  const [evOpen, setEvOpen] = useState(false);
  const [evKind, setEvKind] = useState("test_output");
  const [evStatus, setEvStatus] = useState("passed");
  const [evTitle, setEvTitle] = useState("");
  const [evSummary, setEvSummary] = useState("");
  const [evBefore, setEvBefore] = useState("");
  const [evAfter, setEvAfter] = useState("");
  const [evVersion, setEvVersion] = useState("");
  const [evBehavior, setEvBehavior] = useState("");
  const [evCommand, setEvCommand] = useState("");
  const [evExitCode, setEvExitCode] = useState("");
  const [lightboxImage, setLightboxImage] = useState<{ title: string; src: string } | null>(null);

  // Scope & dependencies editor (ANV-18)
  const [scopeOpen, setScopeOpen] = useState(false);
  const [scopeTitle, setScopeTitle] = useState("");
  const [scopePrompt, setScopePrompt] = useState("");
  const [scopePriority, setScopePriority] = useState("");
  const [scopeDependsOn, setScopeDependsOn] = useState("");
  const scopeToggleBtnRef = useRef<HTMLButtonElement | null>(null);
  const scopeTitleInputRef = useRef<HTMLInputElement | null>(null);
  const scopeFormRef = useRef<HTMLFormElement | null>(null);

  // Reopen form (ANV-23)
  const [reopenReason, setReopenReason] = useState("");
  const [showReopen, setShowReopen] = useState(false);

  // Checkpoint recovery state — isolated per checkpoint card (ANV-19)
  const [assessments, setAssessments] = useState<
    Record<string, CheckpointRecoveryAssessmentDto>
  >({});
  const [resumeDrafts, setResumeDrafts] = useState<Record<string, CheckpointResumeDraft>>({});
  const [busy, setBusy] = useState(false);

  const getResumeDraft = (cp: ExecutionCheckpointDto): CheckpointResumeDraft =>
    resumeDrafts[cp.checkpoint_id] ?? {
      harness: cp.harness_kind || "codex",
      machine: "",
      model: "",
      note: "",
    };

  const setResumeDraft = (
    cp: ExecutionCheckpointDto,
    patch: Partial<CheckpointResumeDraft>
  ) => {
    setResumeDrafts((prev) => ({
      ...prev,
      [cp.checkpoint_id]: {
        ...(prev[cp.checkpoint_id] ?? {
          harness: cp.harness_kind || "codex",
          machine: "",
          model: "",
          note: "",
        }),
        ...patch,
      },
    }));
  };

  useEffect(() => {
    if (initialSelection) {
      setSelected(initialSelection);
    }
  }, [initialSelection]);

  useEffect(() => {
    if (selected) onSelectionChange(selected);
  }, [selected, onSelectionChange]);

  const loadList = useCallback(async () => {
    setLoading(true);
    try {
      const [wiRes, cpRes] = await Promise.all([
        bridgeApi.listAllWorkItems(),
        bridgeApi.listExecutionCheckpoints(),
      ]);
      const nextItems = sortWorkItemsDefault(Array.isArray(wiRes?.items) ? wiRes.items : []);
      const nextCheckpoints = Array.isArray(cpRes?.checkpoints) ? cpRes.checkpoints : [];
      setItems(nextItems);
      setCheckpoints(nextCheckpoints);
      setListState("ready");
      if (nextItems.length > 0) {
        const first = nextItems[0];
        setSelected(
          (cur) => cur ?? { projectId: first.project_id, workItemId: first.work_item_id }
        );
      }
    } catch (err) {
      setListState((cur) => (cur === "ready" ? cur : "error"));
      onNotifyRef.current(
        `Failed to load work items: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setLoading(false);
    }
  }, []);

  const detailKeyRef = useRef<string | null>(null);
  const detailJobRef = useRef<{ key: string; again: boolean } | null>(null);

  const loadDetail = useCallback(
    async (sel: { projectId: string; workItemId: string }) => {
      const key = `${sel.projectId}:${sel.workItemId}`;
      // Live events ask for refreshes faster than a slow detail request can answer. Finish the one
      // in flight and then fetch once more, instead of discarding every response as outdated.
      if (detailJobRef.current?.key === key) {
        detailJobRef.current.again = true;
        return;
      }
      const job = { key, again: false };
      detailJobRef.current = job;
      setDetailError(null);
      if (detailKeyRef.current !== key) {
        detailKeyRef.current = key;
        setDetail(null);
      }
      do {
        job.again = false;
        try {
          const res = await bridgeApi.getWorkItemDetail(sel.projectId, sel.workItemId);
          if (detailJobRef.current !== job) return;
          if (!res.detail) throw new Error("the server returned no detail");
          setDetail(res.detail);
          setDetailError(null);
        } catch (err) {
          if (detailJobRef.current !== job) return;
          const message = err instanceof Error ? err.message : String(err);
          setDetailError(message);
          onNotifyRef.current(`Failed to load work item detail: ${message}`, true);
        }
      } while (job.again);
      detailJobRef.current = null;
    },
    []
  );

  useEffect(() => {
    void loadList();
  }, [workbenchEpoch]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (selected) {
      void loadDetail(selected);
    } else {
      detailJobRef.current = null;
      detailKeyRef.current = null;
      setDetail(null);
      setDetailError(null);
    }
  }, [selected, loadDetail, workbenchEpoch]);

  useEffect(
    () => () => {
      detailJobRef.current = null;
    },
    []
  );

  const projectOptions = useMemo(() => {
    const map = new Map<string, string>();
    for (const i of items) map.set(i.project_id, i.project_name);
    return Array.from(map.entries());
  }, [items]);

  const filteredItems = useMemo(() => {
    const q = deferredSearch.trim().toLowerCase();
    return sortWorkItemsDefault(
      items.filter((i) => {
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
      })
    );
  }, [items, filterProject, filterStatus, deferredSearch]);

  const filtersActive =
    filterProject !== "all" || filterStatus !== "all" || deferredSearch.trim() !== "";
  const selectedRow = selected
    ? items.find(
        (row) =>
          row.project_id === selected.projectId && row.work_item_id === selected.workItemId
      )
    : undefined;

  useEffect(() => {
    setListPage(1);
  }, [filterProject, filterStatus, deferredSearch]);

  const revealSelectionKeyRef = useRef<string | null>(null);
  useEffect(() => {
    if (!selected) return;
    const key = `${selected.projectId}:${selected.workItemId}`;
    const idx = filteredItems.findIndex(
      (row) => row.project_id === selected.projectId && row.work_item_id === selected.workItemId
    );
    if (idx < 0) return;
    const targetPage = pageForItemIndex(idx, WORK_ITEMS_PAGE_SIZE);
    if (revealSelectionKeyRef.current !== key) {
      revealSelectionKeyRef.current = key;
      setListPage(targetPage);
    }
  }, [selected, filteredItems]);

  const pagedItems = useMemo(
    () => paginateItems(filteredItems, listPage, WORK_ITEMS_PAGE_SIZE),
    [filteredItems, listPage]
  );

  useEffect(() => {
    if (!selected || !masterListRef.current) return;
    const key = `${selected.projectId}:${selected.workItemId}`;
    const row = masterListRef.current.querySelector(
      `[data-work-key="${CSS.escape(key)}"]`
    );
    if (row instanceof HTMLElement) {
      row.scrollIntoView({ block: "nearest" });
    }
  }, [selected, pagedItems.page, pagedItems.items.length]);

  const goToListPage = useCallback((nextPage: number) => {
    setListPage(nextPage);
    if (masterListRef.current) masterListRef.current.scrollTop = 0;
  }, []);

  const handleAttachEvidence = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!detail || !evTitle.trim()) return;
    setBusy(true);
    try {
      const parsedExit = evExitCode.trim() !== "" ? Number(evExitCode.trim()) : null;
      const res = await bridgeApi.recordWorkEvidence(detail.project_id, detail.work_item_id, {
        kind: evKind,
        title: evTitle.trim(),
        summary: evSummary.trim() || evTitle.trim(),
        status: evStatus || "passed",
        before_artifact: evBefore.trim() || null,
        after_artifact: evAfter.trim() || null,
        running_version: evVersion.trim() || null,
        observed_behavior: evBehavior.trim() || null,
        command: evCommand.trim() || null,
        exit_code: parsedExit !== null && Number.isFinite(parsedExit) ? parsedExit : null,
      });
      setDetail(res.detail);
      setEvTitle("");
      setEvSummary("");
      setEvBefore("");
      setEvAfter("");
      setEvVersion("");
      setEvBehavior("");
      setEvCommand("");
      setEvExitCode("");
      setEvStatus("passed");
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

  const closeScopeEditor = useCallback((restoreFocus = true) => {
    setScopeOpen(false);
    if (restoreFocus) {
      resolveFocusRestoreTarget(scopeToggleBtnRef.current, null)?.focus();
    }
  }, []);

  useEffect(() => {
    if (!scopeOpen) return;
    scopeTitleInputRef.current?.focus();
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      const form = scopeFormRef.current;
      if (form && form.contains(document.activeElement)) {
        e.preventDefault();
        e.stopPropagation();
        closeScopeEditor(true);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [scopeOpen, closeScopeEditor]);

  useEffect(() => {
    setScopeOpen(false);
  }, [selected?.projectId, selected?.workItemId]);

  const openScopeEditor = () => {
    if (!detail) return;
    if (scopeOpen) {
      closeScopeEditor(true);
      return;
    }
    setScopeTitle(detail.title);
    setScopePrompt(detail.prompt);
    setScopePriority(String(detail.priority));
    setScopeDependsOn(detail.dependencies.map((d) => d.work_item_id).join(", "));
    setScopeOpen(true);
  };

  const handleSaveScope = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!detail) return;
    setBusy(true);
    try {
      const prio = scopePriority.trim() !== "" ? Number(scopePriority.trim()) : undefined;
      const deps = scopeDependsOn
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      const res = await bridgeApi.updateWorkScope(detail.project_id, detail.work_item_id, {
        title: scopeTitle.trim() || undefined,
        prompt: scopePrompt.trim() || undefined,
        priority: prio !== undefined && Number.isFinite(prio) ? prio : undefined,
        depends_on: deps,
      });
      setDetail(res.detail);
      closeScopeEditor(true);
      onNotify("Work item scope & dependencies updated.");
      void loadList();
    } catch (err) {
      onNotify(
        `Scope update failed: ${err instanceof Error ? err.message : String(err)}`,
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

  const handleResumeCheckpoint = async (cp: ExecutionCheckpointDto) => {
    const draft = getResumeDraft(cp);
    setBusy(true);
    try {
      const res = await bridgeApi.resumeFromCheckpoint(cp.checkpoint_id, {
        target_harness: draft.harness || undefined,
        target_worker_id: draft.machine || undefined,
        target_model: draft.model.trim() || undefined,
        extra_instructions: draft.note.trim() || undefined,
      });
      setAssessments((prev) => ({ ...prev, [cp.checkpoint_id]: res.result.assessment }));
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
          <span className="wb-pill-muted">
            {listState === "ready" ? items.length : "—"} work items
          </span>
          <span className="wb-pill-blue">
            {listState === "ready" ? checkpoints.length : "—"} checkpoints
          </span>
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
              aria-label="Search work items"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="Search title, ID, or anvil:// URI…"
            />
            <div className="wb-form-row">
              <select
                className="wb-select"
                aria-label="Filter work items by project"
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
                aria-label="Filter work items by status"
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

          <div ref={masterListRef} className="wb-master-list">
            {pagedItems.items.map((row) => {
              const isSel =
                selected?.projectId === row.project_id &&
                selected?.workItemId === row.work_item_id;
              const machineDisp = row.assigned_machine
                ? resolveNodeDisplay(row.assigned_machine, effectiveNodeLabelMap)
                : null;
              return (
                <button
                  key={`${row.project_id}:${row.work_item_id}`}
                  data-work-key={`${row.project_id}:${row.work_item_id}`}
                  type="button"
                  className={`wb-master-row ${isSel ? "selected" : ""}`}
                  aria-current={isSel ? "true" : undefined}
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
                    {machineDisp ? (
                      <>
                        {" @ "}
                        <span className="wb-host-label" title={machineDisp.title}>
                          {machineDisp.display}
                        </span>
                      </>
                    ) : null}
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
                {listState === "loading"
                  ? "Loading work items…"
                  : listState === "error"
                    ? "Couldn't load the work item list."
                    : "No work items match the filter."}
              </div>
            )}
          </div>
          {pagedItems.totalPages > 1 && (
            <nav className="wb-pagination-bar" aria-label="Work items pages" data-testid="work-items-pagination">
              <span className="wb-meta-xs">
                {pagedItems.startIndex + 1}–{pagedItems.endIndex} of {pagedItems.totalCount}
              </span>
              <div className="wb-pagination-actions">
                <button
                  type="button"
                  className="btn-ghost-xs"
                  disabled={pagedItems.page <= 1}
                  onClick={() => goToListPage(pagedItems.page - 1)}
                >
                  ← Prev
                </button>
                <span className="wb-meta-xs">
                  {pagedItems.page} / {pagedItems.totalPages}
                </span>
                <button
                  type="button"
                  className="btn-ghost-xs"
                  disabled={pagedItems.page >= pagedItems.totalPages}
                  onClick={() => goToListPage(pagedItems.page + 1)}
                >
                  Next →
                </button>
              </div>
            </nav>
          )}
        </aside>

        {/* Right Detail */}
        <section className="wb-detail-pane">
          {filtersActive && listState === "ready" && filteredItems.length === 0 ? (
            <div className="wb-empty-hero" data-testid="work-detail-empty-filter">
              <h3>No matching work items</h3>
              <p className="wb-muted">
                No work items match the current search or filter criteria.
              </p>
              <button
                type="button"
                className="btn-secondary-sm"
                onClick={() => {
                  setSearch("");
                  setFilterProject("all");
                  setFilterStatus("all");
                }}
              >
                Clear filters
              </button>
            </div>
          ) : selected && !detail ? (
            <div
              className="wb-detail-pending"
              data-testid={detailError ? "work-detail-error" : "work-detail-loading"}
              role={detailError ? "alert" : "status"}
            >
              <code className="wb-uri-pill">
                {selected.projectId} / {selected.workItemId}
              </code>
              {selectedRow && <h3>{selectedRow.title}</h3>}
              {detailError ? (
                <>
                  <p>Couldn't load this work item: {detailError}</p>
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    onClick={() => void loadDetail(selected)}
                  >
                    Try again
                  </button>
                </>
              ) : (
                <p className="wb-muted">Loading work item…</p>
              )}
            </div>
          ) : !detail && listState !== "ready" ? (
            <div className="wb-detail-pending" role="status">
              <p className="wb-muted">
                {listState === "loading"
                  ? "Loading work items…"
                  : "Couldn't load work items. Use Refresh to try again."}
              </p>
            </div>
          ) : !detail && items.length === 0 ? (
            <div className="wb-empty-hero">
              <h3>No work items yet</h3>
              <p className="wb-muted">
                Work items queued across projects will appear here with their evidence, diffs, and
                checkpoints.
              </p>
            </div>
          ) : !detail ? (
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
                  <div className="wb-chip-wrap" style={{ alignItems: "center", marginBottom: 4 }}>
                    <code className="wb-uri-pill">{detail.permanent_uri}</code>
                    <button
                      type="button"
                      className="btn-ghost-xs"
                      onClick={() => {
                        void navigator.clipboard?.writeText(detail.permanent_uri);
                        onNotify(`Copied ${detail.permanent_uri}`);
                      }}
                    >
                      Copy URI
                    </button>
                  </div>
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
                    {detail.required_harness && (
                      <span className="wb-pill-muted">Req Harness: {detail.required_harness}</span>
                    )}
                    {detail.required_model && (
                      <span className="wb-pill-muted">Req Model: {detail.required_model}</span>
                    )}
                    {detail.assigned_machine && (() => {
                      const detailMachine = resolveNodeDisplay(
                        detail.assigned_machine,
                        effectiveNodeLabelMap
                      );
                      return (
                        <span
                          className="wb-pill-muted wb-host-label"
                          data-testid="work-detail-machine"
                          title={detailMachine.title}
                        >
                          Machine: {detailMachine.display}
                        </span>
                      );
                    })()}
                    {detail.assigned_thread_id && (
                      <span className="wb-pill-muted" title={detail.assigned_thread_id}>
                        Thread: {detail.assigned_thread_id.slice(0, 12)}
                      </span>
                    )}
                    {detail.reopen_count > 0 && (
                      <span className="wb-pill-warn">Reopened ×{detail.reopen_count}</span>
                    )}
                  </div>
                </div>
                <div className="wb-btn-row">
                  <button
                    ref={scopeToggleBtnRef}
                    type="button"
                    className="btn-secondary-sm"
                    aria-expanded={scopeOpen}
                    aria-controls="wb-scope-editor-form"
                    onClick={openScopeEditor}
                    disabled={busy}
                  >
                    {scopeOpen ? "Close Scope" : "Edit Scope & Deps"}
                  </button>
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

              {scopeOpen && (
                <form
                  ref={scopeFormRef}
                  id="wb-scope-editor-form"
                  role="region"
                  aria-label="Edit Scope, Priority and Dependencies"
                  className="wb-section-box wb-form-stack"
                  style={{ marginBottom: 10 }}
                  onSubmit={(e) => void handleSaveScope(e)}
                  onKeyDown={(e) => {
                    if (e.key === "Escape") {
                      e.preventDefault();
                      e.stopPropagation();
                      closeScopeEditor(true);
                    }
                  }}
                >
                  <div className="wb-section-label">Edit Scope, Priority &amp; Dependencies</div>
                  <div className="wb-form-row">
                    <input
                      ref={scopeTitleInputRef}
                      type="text"
                      className="wb-input"
                      value={scopeTitle}
                      onChange={(e) => setScopeTitle(e.target.value)}
                      placeholder="Work item title"
                    />
                    <input
                      type="number"
                      className="wb-input"
                      style={{ maxWidth: 130 }}
                      value={scopePriority}
                      onChange={(e) => setScopePriority(e.target.value)}
                      placeholder="Priority"
                    />
                  </div>
                  <textarea
                    className="wb-textarea"
                    rows={3}
                    value={scopePrompt}
                    onChange={(e) => setScopePrompt(e.target.value)}
                    placeholder="Execution prompt / scope instructions"
                  />
                  <input
                    type="text"
                    className="wb-input"
                    value={scopeDependsOn}
                    onChange={(e) => setScopeDependsOn(e.target.value)}
                    placeholder="Upstream dependency work item IDs (comma-separated, e.g. wi-1, wi-2)"
                  />
                  <div className="wb-btn-row">
                    <button type="submit" className="btn-primary-sm" disabled={busy}>
                      Save Scope Changes
                    </button>
                    <button
                      type="button"
                      className="btn-ghost-xs"
                      onClick={() => closeScopeEditor(true)}
                    >
                      Cancel
                    </button>
                  </div>
                </form>
              )}

              {/* Original Request & Creation Reason */}
              <div className="wb-card-grid-2">
                <div className="wb-section-box">
                  <div className="wb-section-label">Original User Request</div>
                  <div className="wb-md-content" data-testid="work-original-request">
                    <ChatMarkdown content={detail.original_request || detail.prompt} />
                  </div>
                  {detail.original_request &&
                    detail.prompt &&
                    detail.original_request.trim() !== detail.prompt.trim() && (
                      <details className="wb-collapsible" style={{ marginTop: 6 }}>
                        <summary>
                          <span>Execution Prompt</span>
                        </summary>
                        <pre className="wb-code-preview">{detail.prompt}</pre>
                      </details>
                    )}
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
                  <div className="wb-section-label">Why It Was Created &amp; Progress / Summary</div>
                  <div className="wb-md-content">
                    <ChatMarkdown
                      content={`**Origin (${detail.origin}):** ${detail.creation_reason || "Queued for project execution."}`}
                    />
                  </div>
                  {detail.progress_note && (
                    <div className="wb-meta-xs wb-md-content" style={{ marginTop: 6 }}>
                      <ChatMarkdown content={`**Latest Progress:** ${detail.progress_note}`} />
                    </div>
                  )}
                  {detail.completion_summary && (
                    <div
                      className={
                        detail.status === "failed"
                          ? "wb-alert-error"
                          : detail.status === "cancelled"
                            ? "wb-alert-warn"
                            : "wb-callout-ok"
                      }
                      style={{ marginTop: 8 }}
                    >
                      <div className="wb-md-content">
                        <ChatMarkdown
                          content={`**${
                            detail.status === "failed"
                              ? "Failure Summary:"
                              : detail.status === "cancelled"
                                ? "Cancellation Summary:"
                                : "Completion Summary:"
                          }** ${detail.completion_summary}`}
                        />
                      </div>
                    </div>
                  )}
                  {detail.last_reopen_reason && (
                    <div className="wb-alert-warn" style={{ marginTop: 8 }}>
                      <strong>Last Reopen Reason:</strong>{" "}
                      <InlineCodeText text={detail.last_reopen_reason} />
                    </div>
                  )}
                  {detail.placement_decision && (() => {
                    const chosenDisp = detail.placement_decision.chosen_node_label
                      ? {
                          display: detail.placement_decision.chosen_node_label,
                          title: detail.placement_decision.chosen_node_id
                            ? `${detail.placement_decision.chosen_node_label} (${detail.placement_decision.chosen_node_id})`
                            : detail.placement_decision.chosen_node_label,
                        }
                      : detail.placement_decision.chosen_node_id
                        ? resolveNodeDisplay(
                            detail.placement_decision.chosen_node_id,
                            effectiveNodeLabelMap
                          )
                        : { display: "auto", title: "auto" };
                    return (
                      <div
                        style={{
                          marginTop: 8,
                          paddingTop: 6,
                          borderTop: "1px dashed #cbd5e1",
                          fontSize: 12,
                        }}
                      >
                        <strong>
                          Machine Placement (
                          <span className="wb-host-label" title={chosenDisp.title}>
                            {chosenDisp.display}
                          </span>{" "}
                          · {detail.placement_decision.strategy}):
                        </strong>
                        <ul className="wb-reason-list" style={{ marginTop: 4 }}>
                          {detail.placement_decision.reasons.map((r, i) => (
                            <li key={i}>
                              <InlineCodeText text={r} />
                            </li>
                          ))}
                        </ul>
                      </div>
                    );
                  })()}
                </div>
              </div>

              {/* ANV-23 Evidence-Based Completion */}
              <div className="wb-section-box">
                <div className="wb-iv-head">
                  <div className="wb-section-label">
                    Verification Evidence ({detail.verification_evidence?.length ?? 0})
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
                          className="btn-secondary-sm"
                          disabled={busy || detail.review_status === "rejected"}
                          onClick={() => void handleReview(false)}
                        >
                          ✗ Request Changes
                        </button>
                      </>
                    )}
                    {(detail.status === "completed" ||
                      detail.status === "failed" ||
                      detail.status === "cancelled") && (
                      <button
                        type="button"
                        className="btn-danger-sm"
                        disabled={busy}
                        onClick={() => setShowReopen((v) => !v)}
                      >
                        ↺ Reopen Work
                      </button>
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
                        aria-label="Evidence kind"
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
                      <select
                        className="wb-select"
                        style={{ maxWidth: 130 }}
                        value={evStatus}
                        onChange={(e) => setEvStatus(e.target.value)}
                        aria-label="Evidence status"
                      >
                        <option value="passed">passed</option>
                        <option value="failed">failed</option>
                        <option value="info">info</option>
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
                    <div className="wb-form-row">
                      <input
                        type="text"
                        className="wb-input"
                        value={evCommand}
                        onChange={(e) => setEvCommand(e.target.value)}
                        placeholder="Verification command run (optional)"
                      />
                      <input
                        type="number"
                        className="wb-input"
                        style={{ maxWidth: 120 }}
                        value={evExitCode}
                        onChange={(e) => setEvExitCode(e.target.value)}
                        placeholder="Exit code"
                      />
                    </div>
                    <button type="submit" className="btn-primary-sm" disabled={busy}>
                      Save Verification Evidence
                    </button>
                  </form>
                )}

                {(detail.verification_evidence?.length ?? 0) === 0 ? (
                  <div className="wb-empty-xs" style={{ marginTop: 8 }}>
                    No supporting evidence attached yet.
                  </div>
                ) : (
                  <div className="wb-list-compact" style={{ marginTop: 8 }}>
                    {(detail.verification_evidence ?? []).map((ev, idx) => (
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
                                {isImageArtifact(ev.before_artifact) ? (
                                  <button
                                    type="button"
                                    className="wb-artifact-img-btn"
                                    onClick={() =>
                                      setLightboxImage({
                                        title: `${ev.title} — Before`,
                                        src: artifactSrc(ev.before_artifact!),
                                      })
                                    }
                                  >
                                    <img
                                      src={artifactSrc(ev.before_artifact)}
                                      alt={`${ev.title} before`}
                                      style={{
                                        width: "100%",
                                        maxHeight: 220,
                                        objectFit: "contain",
                                        borderRadius: 8,
                                        border: "1px solid #cbd5e1",
                                        background: "#f8fafc",
                                      }}
                                    />
                                  </button>
                                ) : null}
                                <code style={{ display: "block", marginTop: 4 }}>
                                  {ev.before_artifact}
                                </code>
                              </div>
                            )}
                            {ev.after_artifact && (
                              <div>
                                <span className="wb-section-label">After</span>
                                {isImageArtifact(ev.after_artifact) ? (
                                  <button
                                    type="button"
                                    className="wb-artifact-img-btn"
                                    onClick={() =>
                                      setLightboxImage({
                                        title: `${ev.title} — After`,
                                        src: artifactSrc(ev.after_artifact!),
                                      })
                                    }
                                  >
                                    <img
                                      src={artifactSrc(ev.after_artifact)}
                                      alt={`${ev.title} after`}
                                      style={{
                                        width: "100%",
                                        maxHeight: 220,
                                        objectFit: "contain",
                                        borderRadius: 8,
                                        border: "1px solid #cbd5e1",
                                        background: "#f8fafc",
                                      }}
                                    />
                                  </button>
                                ) : null}
                                <code style={{ display: "block", marginTop: 4 }}>
                                  {ev.after_artifact}
                                </code>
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
                    Files Modified ({detail.files_modified?.length ?? 0})
                  </div>
                  {(detail.files_modified?.length ?? 0) === 0 ? (
                    <div className="wb-empty-xs">No modified files recorded.</div>
                  ) : (
                    <div className="wb-list-compact">
                      {(detail.files_modified ?? []).map((f) => (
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
                  Execution Checkpoints &amp; Recovery ({detail.checkpoints?.length ?? 0})
                </div>
                {(detail.checkpoints?.length ?? 0) === 0 ? (
                  <div className="wb-empty-xs">
                    No checkpoints captured for this project yet. Click <em>Save Checkpoint</em>{" "}
                    above or let Anvil auto-checkpoint on disconnect/crash/quota exhaustion.
                  </div>
                ) : (
                  <div className="wb-list-compact">
                    {(detail.checkpoints ?? []).map((cp) => {
                      const assess = assessments[cp.checkpoint_id];
                      const draft = getResumeDraft(cp);
                      const cpHost = resolveNodeDisplay(cp.worker_id, effectiveNodeLabelMap);
                      const resumedHost = cp.resumed_by_worker_id
                        ? resolveNodeDisplay(cp.resumed_by_worker_id, effectiveNodeLabelMap)
                        : null;
                      return (
                        <div key={cp.checkpoint_id} className="wb-checkpoint-card">
                          <div className="wb-iv-head">
                            <strong>
                              {cp.harness_kind} · {cp.model} (
                              <span className="wb-host-label" title={cpHost.title}>
                                {cpHost.display}
                              </span>
                              )
                            </strong>
                            <span className="wb-pill-muted">
                              {cp.trigger_reason} · {cp.status}
                            </span>
                          </div>
                          <div className="wb-meta-xs">
                            Captured {fmtDateTime(cp.created_at)} · Ref{" "}
                            <code>{cp.git_checkpoint_ref || cp.git_head || "workspace"}</code> ·{" "}
                            {cp.dirty_files.length} dirty file(s)
                            {cp.resumed_by_harness ? (
                              <>
                                {" · Resumed by "}
                                {cp.resumed_by_harness}@
                                <span
                                  className="wb-host-label"
                                  title={resumedHost?.title ?? "auto"}
                                >
                                  {resumedHost?.display ?? "auto"}
                                </span>
                              </>
                            ) : (
                              ""
                            )}
                          </div>
                          <p style={{ margin: "6px 0" }}>
                            <strong>Objective:</strong> {cp.objective}
                          </p>
                          {cp.progress_summary && (
                            <div className="wb-meta-xs" style={{ marginBottom: 4 }}>
                              <strong>Progress:</strong> {cp.progress_summary}
                            </div>
                          )}
                          {cp.completed_actions.length > 0 && (
                            <div className="wb-meta-xs" style={{ color: "#166534" }}>
                              Completed before checkpoint: {cp.completed_actions.join(" • ")}
                            </div>
                          )}
                          {cp.outstanding_actions.length > 0 && (
                            <div className="wb-meta-xs">
                              Outstanding: {cp.outstanding_actions.join(" • ")}
                            </div>
                          )}

                          {assess && (
                            <div className="wb-assess-box">
                              {assess.workspace_available === false ? (
                                <div className="wb-alert-warn" style={{ marginBottom: 6 }}>
                                  <strong>Workspace unavailable:</strong>{" "}
                                  {assess.workspace_unavailable_reason ||
                                    "Owning host is offline or repository path is unreachable."}
                                </div>
                              ) : (
                                <div>
                                  <strong>Workspace drift:</strong>{" "}
                                  {assess.workspace_drifted ? "Yes (changed since capture)" : "Clean"}
                                  {assess.current_git_head
                                    ? ` · HEAD ${assess.current_git_head.slice(0, 10)}`
                                    : ""}
                                </div>
                              )}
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
                              {assess.recommended_resume_prompt && (
                                <details className="wb-collapsible" style={{ marginTop: 6 }}>
                                  <summary>
                                    <span>Recommended Resume Prompt</span>
                                  </summary>
                                  <pre className="wb-code-preview">
                                    {assess.recommended_resume_prompt}
                                  </pre>
                                </details>
                              )}
                            </div>
                          )}

                          <div className="wb-resume-bar">
                            <select
                              className="wb-select"
                              value={draft.harness}
                              onChange={(e) => setResumeDraft(cp, { harness: e.target.value })}
                              aria-label="Target harness"
                            >
                              <option value="pi">pi</option>
                              <option value="codex">codex</option>
                              <option value="claude">claude</option>
                              <option value="agy">agy</option>
                              <option value="master">master (paired driver)</option>
                            </select>
                            <select
                              className="wb-select"
                              value={draft.machine}
                              onChange={(e) => setResumeDraft(cp, { machine: e.target.value })}
                              aria-label="Target machine"
                            >
                              <option value="">Same / Auto machine</option>
                              {clusterMachines.map((m) => (
                                <option key={m.node_id} value={m.node_id}>
                                  {m.node_label} ({m.online ? m.estimated_availability : "offline"})
                                </option>
                              ))}
                            </select>
                            <input
                              type="text"
                              className="wb-input"
                              aria-label="Model override (optional)"
                              value={draft.model}
                              onChange={(e) => setResumeDraft(cp, { model: e.target.value })}
                              placeholder="Model override (optional)"
                            />
                            <input
                              type="text"
                              className="wb-input"
                              aria-label="Extra recovery instructions (optional)"
                              value={draft.note}
                              onChange={(e) => setResumeDraft(cp, { note: e.target.value })}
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
                              onClick={() => void handleResumeCheckpoint(cp)}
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

              {/* ANV-18 Execution Spans History */}
              <div className="wb-section-box">
                <div className="wb-section-label">
                  Execution Spans History ({detail.execution_spans?.length ?? 0})
                </div>
                {(detail.execution_spans?.length ?? 0) === 0 ? (
                  <div className="wb-empty-xs">No execution spans linked to this work item yet.</div>
                ) : (
                  <div className="wb-list-compact">
                    {(detail.execution_spans ?? []).map((sp) => (
                      <details key={sp.span_id} className="wb-collapsible">
                        <summary>
                          <span>
                            <strong>{sp.building_label || sp.kind}</strong> · {sp.model || "—"}
                          </span>
                          <span className="wb-mono-xs">
                            {sp.status} · {sp.duration_ms}ms · {sp.tool_calls?.length ?? 0} tools ·{" "}
                            {sp.input_tokens}/{sp.output_tokens} tok
                          </span>
                        </summary>
                        <div style={{ display: "grid", gap: 6, marginTop: 6 }}>
                          {sp.reasoning_summary && (
                            <div className="wb-callout-reasoning">{sp.reasoning_summary}</div>
                          )}
                          {sp.failure_detail && (
                            <div className="wb-alert-error">{sp.failure_detail}</div>
                          )}
                          {sp.output_text && (
                            <pre className="wb-code-preview">{sp.output_text}</pre>
                          )}
                        </div>
                      </details>
                    ))}
                  </div>
                )}
              </div>

              {/* Steering & Lifecycle Timeline */}
              <div className="wb-card-grid-2">
                <div className="wb-section-box">
                  <div className="wb-section-label">
                    Conversation &amp; Steering History ({detail.steering_history?.length ?? 0})
                  </div>
                  {(detail.steering_history?.length ?? 0) === 0 ? (
                    <div className="wb-empty-xs">No steering directives recorded.</div>
                  ) : (
                    <div className="wb-list-compact">
                      {(detail.steering_history ?? []).map((s) => (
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
                    Navigable Lifecycle History ({detail.lifecycle_history?.length ?? 0})
                  </div>
                  {(detail.lifecycle_history?.length ?? 0) === 0 ? (
                    <div className="wb-empty-xs">No lifecycle events recorded.</div>
                  ) : (
                    <div className="wb-list-compact">
                      {(detail.lifecycle_history ?? []).map((le) => (
                        <div
                          key={`${le.seq}-${le.timestamp}`}
                          className="wb-mini-row"
                          style={{ flexDirection: "column", alignItems: "stretch", gap: 3 }}
                        >
                          <div className="wb-iv-head">
                            <div className="wb-chip-wrap">
                              <span className="wb-pill-muted">{le.kind}</span>
                              <span>{le.summary}</span>
                            </div>
                            <span className="wb-meta-xs">
                              {le.actor} · {fmtDateTime(le.timestamp)}
                            </span>
                          </div>
                          {le.detail && (
                            <div className="wb-meta-xs" style={{ paddingLeft: 4 }}>
                              {le.detail}
                            </div>
                          )}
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

      {lightboxImage && (
        <div
          className="modal-backdrop"
          onClick={() => setLightboxImage(null)}
          style={{
            position: "fixed",
            inset: 0,
            background: "rgba(15, 23, 42, 0.78)",
            zIndex: 120,
            display: "flex",
            alignItems: "center",
            justifyContent: "center",
            padding: 24,
          }}
        >
          <div
            onClick={(e) => e.stopPropagation()}
            style={{
              background: "#fff",
              borderRadius: 12,
              padding: 16,
              maxWidth: "92vw",
              maxHeight: "90vh",
              display: "flex",
              flexDirection: "column",
              gap: 10,
            }}
          >
            <div className="wb-iv-head">
              <strong>{lightboxImage.title}</strong>
              <button
                type="button"
                className="btn-ghost-xs"
                onClick={() => setLightboxImage(null)}
              >
                ✕ Close
              </button>
            </div>
            <img
              src={lightboxImage.src}
              alt={lightboxImage.title}
              style={{ maxWidth: "86vw", maxHeight: "78vh", objectFit: "contain", borderRadius: 8 }}
            />
          </div>
        </div>
      )}
    </div>
  );
};
