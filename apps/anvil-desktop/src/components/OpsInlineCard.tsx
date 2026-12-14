import React, { useEffect, useMemo, useRef, useState } from "react";
import type { DesktopOpsRun } from "../types";

const RECENT_OPS_RETENTION_MS = 90_000;

function formatOpsStatusText(run: DesktopOpsRun): string {
  if (run.status === "running") return "LIVE";
  if (run.status === "ok") {
    return `exit 0${run.duration_ms != null ? ` · ${run.duration_ms}ms` : ""}`;
  }
  if (run.status === "cancelled") return "cancelled";
  if (run.status === "timed_out") return "timeout";
  return `exit ${run.exit_code ?? -1}`;
}

function latestOutputLine(run: DesktopOpsRun): string | null {
  for (let i = run.chunks.length - 1; i >= 0; i -= 1) {
    const lines = run.chunks[i].data
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter((l) => l.length > 0);
    if (lines.length > 0) {
      return lines[lines.length - 1];
    }
  }
  return null;
}

/**
 * Collapsible ops terminal card used inside the right Runs drawer (`Recent Ops Runs`).
 * Defaults to collapsed so users only open the terminal output they care to inspect.
 */
export const OpsInlineCard: React.FC<{
  run: DesktopOpsRun;
  onCancel?: (execId: string) => void;
  defaultOpen?: boolean;
}> = ({ run, onCancel, defaultOpen = false }) => {
  const [open, setOpen] = useState(defaultOpen);
  const preRef = useRef<HTMLPreElement | null>(null);
  const isRunning = run.status === "running";

  useEffect(() => {
    if (open && preRef.current) {
      preRef.current.scrollTop = preRef.current.scrollHeight;
    }
  }, [open, run.chunks.length, run.status]);

  const statusText = formatOpsStatusText(run);

  return (
    <div className={`ops-card status-${run.status}`}>
      <div
        className="ops-card-head"
        onClick={() => setOpen((v) => !v)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            setOpen((v) => !v);
          }
        }}
        role="button"
        tabIndex={0}
        aria-expanded={open}
      >
        <div className="ops-card-meta">
          <span className={`status-dot-sm tone-${run.status}`} />
          <span className="ops-node-tag">{run.node_label}</span>
          <span className="ops-lang-tag">{run.language}</span>
          {run.code_preview && (
            <span className="ops-preview" title={run.code_preview}>
              {run.code_preview.split("\n")[0]}
            </span>
          )}
        </div>
        <div className="ops-card-right">
          <span className={`ops-status-pill tone-${run.status}`}>{statusText}</span>
          {isRunning && onCancel && (
            <button
              type="button"
              className="btn-ghost-xs danger"
              onClick={(e) => {
                e.stopPropagation();
                onCancel(run.exec_id);
              }}
            >
              Cancel
            </button>
          )}
          <span className="ops-chevron" aria-hidden="true">
            {open ? "▴" : "▾"}
          </span>
        </div>
      </div>

      {open && (
        <div className="ops-card-body">
          <pre ref={preRef} className="ops-pre">
            {run.chunks.length === 0 ? (
              <span className="ops-muted">
                {isRunning ? "Streaming output…" : run.error || "(no output)"}
              </span>
            ) : (
              run.chunks.map((c, idx) => (
                <span key={`${c.seq}-${idx}`} className={`ops-chunk stream-${c.stream}`}>
                  {c.data}
                </span>
              ))
            )}
          </pre>
          {run.error && <div className="ops-err-line">{run.error}</div>}
        </div>
      )}
    </div>
  );
};

/**
 * Unobtrusive single-line Ops Activity Tray docked above the chat composer.
 * Keeps incoming chat messages completely unobstructed while letting operators
 * glance at running/recent terminal commands and expand a bounded peek drawer on demand.
 */
export const OpsActivityTray: React.FC<{
  runs: DesktopOpsRun[];
  onCancel?: (execId: string) => void;
  onOpenRunsDrawer?: () => void;
}> = ({ runs, onCancel, onOpenRunsDrawer }) => {
  const [expanded, setExpanded] = useState(false);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [dismissedBeforeMs, setDismissedBeforeMs] = useState(0);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const preRef = useRef<HTMLPreElement | null>(null);

  const hasFinishedRecent = useMemo(
    () =>
      runs.some(
        (r) =>
          r.status !== "running" &&
          (r.finished_at_ms ?? r.started_at_ms) > dismissedBeforeMs &&
          nowMs - (r.finished_at_ms ?? r.started_at_ms) < RECENT_OPS_RETENTION_MS
      ),
    [runs, dismissedBeforeMs, nowMs]
  );

  // Tick periodically while finished runs are visible so stale ops runs quietly retire from chat.
  useEffect(() => {
    if (!hasFinishedRecent) return;
    const timer = window.setInterval(() => setNowMs(Date.now()), 5_000);
    return () => window.clearInterval(timer);
  }, [hasFinishedRecent]);

  const visibleRuns = useMemo(() => {
    const filtered = runs.filter((r) => {
      if (r.status === "running") return true;
      const doneAt = r.finished_at_ms ?? r.started_at_ms;
      if (doneAt <= dismissedBeforeMs) return false;
      return nowMs - doneAt < RECENT_OPS_RETENTION_MS;
    });
    return filtered.slice(-6);
  }, [runs, dismissedBeforeMs, nowMs]);

  const activeRuns = useMemo(
    () => visibleRuns.filter((r) => r.status === "running"),
    [visibleRuns]
  );

  const focusedRun = useMemo(() => {
    if (visibleRuns.length === 0) return null;
    if (selectedKey) {
      const found = visibleRuns.find((r) => r.key === selectedKey);
      if (found) return found;
    }
    return activeRuns[activeRuns.length - 1] ?? visibleRuns[visibleRuns.length - 1];
  }, [visibleRuns, activeRuns, selectedKey]);

  useEffect(() => {
    if (visibleRuns.length === 0 && expanded) {
      setExpanded(false);
    }
  }, [visibleRuns.length, expanded]);

  useEffect(() => {
    if (expanded && preRef.current) {
      preRef.current.scrollTop = preRef.current.scrollHeight;
    }
  }, [expanded, focusedRun?.key, focusedRun?.chunks.length, focusedRun?.status]);

  if (!focusedRun) return null;

  const isRunning = focusedRun.status === "running";
  const runningCount = activeRuns.length;
  const cmdFirstLine = focusedRun.code_preview?.split("\n")[0]?.trim() || "";
  const liveTicker = isRunning ? latestOutputLine(focusedRun) : null;
  const previewText = liveTicker || (cmdFirstLine ? `$ ${cmdFirstLine}` : "(terminal output)");

  return (
    <div className={`ops-tray ${expanded ? "is-expanded" : "is-collapsed"} tone-${focusedRun.status}`}>
      <div className="ops-tray-bar">
        <button
          type="button"
          className="ops-tray-toggle"
          onClick={() => setExpanded((v) => !v)}
          aria-expanded={expanded}
          title={expanded ? "Collapse terminal peek" : "Peek live terminal output"}
        >
          <span className={`status-dot-sm tone-${runningCount > 0 ? "running" : focusedRun.status}`} />
          <span className="ops-tray-label">
            {runningCount > 0
              ? `Ops · ${runningCount} running`
              : `Recent Ops${visibleRuns.length > 1 ? ` (${visibleRuns.length})` : ""}`}
          </span>
          <span className="ops-node-tag">{focusedRun.node_label}</span>
          <span className="ops-lang-tag">{focusedRun.language}</span>
          <span className="ops-tray-ticker" title={cmdFirstLine || previewText}>
            {previewText}
          </span>
          <span className={`ops-status-pill tone-${focusedRun.status}`}>
            {formatOpsStatusText(focusedRun)}
          </span>
          <span className="ops-chevron" aria-hidden="true">
            {expanded ? "▴" : "▾"}
          </span>
        </button>

        <div className="ops-tray-actions">
          {isRunning && onCancel && (
            <button
              type="button"
              className="btn-ghost-xs danger"
              onClick={() => onCancel(focusedRun.exec_id)}
              title={`Stop ${focusedRun.exec_id}`}
            >
              Stop
            </button>
          )}
          {onOpenRunsDrawer && (
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={onOpenRunsDrawer}
              title="Inspect full Ops history in Runs drawer"
            >
              History
            </button>
          )}
          {runningCount === 0 && (
            <button
              type="button"
              className="ops-tray-dismiss"
              onClick={() => {
                setExpanded(false);
                setDismissedBeforeMs(Date.now());
              }}
              title="Dismiss recent Ops bar from chat"
              aria-label="Dismiss recent Ops bar"
            >
              ×
            </button>
          )}
        </div>
      </div>

      {expanded && (
        <div className="ops-tray-peek">
          {visibleRuns.length > 1 && (
            <div className="ops-tray-tabs" role="tablist" aria-label="Recent ops runs">
              {[...visibleRuns].reverse().map((r) => {
                const active = r.key === focusedRun.key;
                return (
                  <button
                    key={r.key}
                    type="button"
                    role="tab"
                    aria-selected={active}
                    className={`ops-tray-tab ${active ? "active" : ""}`}
                    onClick={() => setSelectedKey(r.key)}
                  >
                    <span className={`status-dot-sm tone-${r.status}`} />
                    <span>{r.node_label}</span>
                    <span className="ops-tray-tab-lang">{r.language}</span>
                  </button>
                );
              })}
            </div>
          )}
          {focusedRun.code_preview && (
            <div className="ops-tray-cmd" title={focusedRun.code_preview}>
              $ {focusedRun.code_preview.split("\n")[0]}
            </div>
          )}
          <pre ref={preRef} className="ops-tray-pre">
            {focusedRun.chunks.length === 0 ? (
              <span className="ops-muted">
                {isRunning ? "Streaming output…" : focusedRun.error || "(no output)"}
              </span>
            ) : (
              focusedRun.chunks.map((c, idx) => (
                <span key={`${c.seq}-${idx}`} className={`ops-chunk stream-${c.stream}`}>
                  {c.data}
                </span>
              ))
            )}
          </pre>
          {focusedRun.error && <div className="ops-err-line">{focusedRun.error}</div>}
        </div>
      )}
    </div>
  );
};
