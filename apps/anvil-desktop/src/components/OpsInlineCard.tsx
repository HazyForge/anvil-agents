import React, { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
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

function resolveDesktopOpsCommand(run: DesktopOpsRun) {
  const fullCode =
    run.code && run.code.trim().length > 0 ? run.code : run.code_preview || "";
  const firstMeaningful =
    fullCode
      .split(/\r?\n/)
      .map((l) => l.trim())
      .find((l) => l.length > 0 && !l.startsWith("#!")) || "";
  const singleLine = run.code_preview?.trim() || firstMeaningful;
  const lineCount = fullCode ? fullCode.split(/\r?\n/).length : 0;
  const charCount = fullCode.length;
  const isMultiline = lineCount > 1;
  const isLegacyTruncated = !run.code && Boolean(run.code_preview?.endsWith("…"));
  const isLong = isMultiline || charCount > 72 || isLegacyTruncated;
  return {
    fullCode,
    singleLine,
    lineCount,
    charCount,
    isMultiline,
    isLong,
    isLegacyTruncated,
  };
}

function formatRunOutputText(run: DesktopOpsRun): string {
  const body = run.chunks.map((c) => c.data).join("");
  if (run.error) {
    return body ? `${body}\n[error] ${run.error}` : `[error] ${run.error}`;
  }
  return body;
}

function formatTimestampShort(ms?: number | null): string {
  if (!ms) return "—";
  try {
    return new Date(ms).toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
  } catch {
    return String(ms);
  }
}

async function copyTextToClipboard(text: string): Promise<boolean> {
  if (!text) return false;
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fall through to legacy textarea copy.
  }
  try {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    ta.style.pointerEvents = "none";
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(ta);
    return ok;
  } catch {
    return false;
  }
}

const DesktopOpsInspectorModal: React.FC<{
  run: DesktopOpsRun | null;
  onClose: () => void;
  onCancel?: (execId: string) => void;
}> = ({ run, onClose, onCancel }) => {
  const [wrapLines, setWrapLines] = useState(true);
  const [copiedCmd, setCopiedCmd] = useState(false);
  const [copiedOut, setCopiedOut] = useState(false);
  const outPreRef = useRef<HTMLPreElement | null>(null);

  useEffect(() => {
    if (!run) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [run, onClose]);

  useEffect(() => {
    setCopiedCmd(false);
    setCopiedOut(false);
  }, [run?.key]);

  useEffect(() => {
    if (run?.status === "running" && outPreRef.current) {
      outPreRef.current.scrollTop = outPreRef.current.scrollHeight;
    }
  }, [run?.key, run?.chunks.length, run?.status]);

  if (!run) return null;

  const cmd = resolveDesktopOpsCommand(run);
  const isRunning = run.status === "running";
  const outputText = formatRunOutputText(run);

  const modal = (
    <div
      className="modal-backdrop ops-inspector-backdrop"
      onClick={onClose}
      role="dialog"
      aria-modal="true"
      aria-label={`Inspect Ops command ${run.exec_id}`}
    >
      <div
        className="modal-card modal-lg ops-inspector-modal"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="ops-inspector-head">
          <div className="ops-card-meta">
            <span className={`status-dot-sm tone-${run.status}`} />
            <span className="ops-node-tag">{run.node_label}</span>
            <span className="ops-lang-tag">{run.language}</span>
            <span className={`ops-status-pill tone-${run.status}`}>
              {formatOpsStatusText(run)}
            </span>
          </div>
          <div className="ops-inspector-head-actions">
            {isRunning && onCancel && (
              <button
                type="button"
                className="btn-ghost-xs danger"
                onClick={() => onCancel(run.exec_id)}
              >
                Stop
              </button>
            )}
            <button
              type="button"
              className="ops-tray-dismiss"
              onClick={onClose}
              title="Close (Esc)"
              aria-label="Close ops inspector"
            >
              ×
            </button>
          </div>
        </div>

        <div className="ops-inspector-meta">
          <span>
            <strong>exec_id:</strong> <code>{run.exec_id}</code>
          </span>
          <span>
            <strong>caller:</strong> <code>{run.caller}</code>
          </span>
          <span>
            <strong>started:</strong> {formatTimestampShort(run.started_at_ms)}
          </span>
          {run.finished_at_ms && (
            <span>
              <strong>finished:</strong> {formatTimestampShort(run.finished_at_ms)}
            </span>
          )}
          {run.cwd && (
            <span className="ops-inspector-cwd">
              <strong>cwd:</strong> <code>{run.cwd}</code>
            </span>
          )}
        </div>

        <div className="ops-inspector-section">
          <div className="ops-inspector-sec-head">
            <div className="ops-inspector-sec-title">
              <span>Command / Script</span>
              <span className="ops-cmd-size-pill">
                {cmd.lineCount} {cmd.lineCount === 1 ? "line" : "lines"} · {cmd.charCount} chars
              </span>
            </div>
            <div className="ops-inspector-sec-actions">
              <button
                type="button"
                className={`btn-ghost-xs ${wrapLines ? "is-active" : ""}`}
                onClick={() => setWrapLines((v) => !v)}
              >
                Wrap: {wrapLines ? "On" : "Off"}
              </button>
              <button
                type="button"
                className="btn-ghost-xs"
                disabled={!cmd.fullCode}
                onClick={async () => {
                  const ok = await copyTextToClipboard(cmd.fullCode);
                  if (ok) {
                    setCopiedCmd(true);
                    window.setTimeout(() => setCopiedCmd(false), 1500);
                  }
                }}
              >
                {copiedCmd ? "Copied ✓" : "Copy Command"}
              </button>
            </div>
          </div>
          <pre className={`ops-inspector-pre ops-inspector-code ${wrapLines ? "wrap" : "nowrap"}`}>
            {cmd.fullCode || "(command not recorded)"}
          </pre>
          {cmd.isLegacyTruncated && (
            <div className="ops-cmd-note">
              Historical run recorded before full-command capture; showing the stored 140-char preview.
            </div>
          )}
        </div>

        <div className="ops-inspector-section">
          <div className="ops-inspector-sec-head">
            <div className="ops-inspector-sec-title">
              <span>Output</span>
              {run.truncated && <span className="ops-cmd-size-pill">truncated</span>}
            </div>
            <div className="ops-inspector-sec-actions">
              <button
                type="button"
                className="btn-ghost-xs"
                disabled={!outputText}
                onClick={async () => {
                  const ok = await copyTextToClipboard(outputText);
                  if (ok) {
                    setCopiedOut(true);
                    window.setTimeout(() => setCopiedOut(false), 1500);
                  }
                }}
              >
                {copiedOut ? "Copied ✓" : "Copy Output"}
              </button>
            </div>
          </div>
          <pre
            ref={outPreRef}
            className={`ops-inspector-pre ops-inspector-out ${wrapLines ? "wrap" : "nowrap"}`}
          >
            {run.chunks.length === 0 ? (
              <span className="ops-muted">
                {isRunning ? "Streaming output…" : run.error ? "" : "(no output)"}
              </span>
            ) : (
              run.chunks.map((c, idx) => (
                <span key={`${c.seq}-${idx}`} className={`ops-chunk stream-${c.stream}`}>
                  {c.data}
                </span>
              ))
            )}
            {run.error && <span className="ops-chunk stream-stderr">{`\n[error] ${run.error}`}</span>}
          </pre>
        </div>
      </div>
    </div>
  );

  return typeof document !== "undefined" ? createPortal(modal, document.body) : modal;
};

const DesktopOpsCommandBar: React.FC<{
  run: DesktopOpsRun;
  onInspect: () => void;
  defaultExpanded?: boolean;
}> = ({ run, onInspect, defaultExpanded = false }) => {
  const [expanded, setExpanded] = useState(defaultExpanded);
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);
  const cmd = useMemo(() => resolveDesktopOpsCommand(run), [run]);

  useEffect(() => {
    setExpanded(defaultExpanded);
    setCopied(false);
  }, [run.key, defaultExpanded]);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    };
  }, []);

  if (!cmd.fullCode) return null;

  const sizeBadge = cmd.isMultiline
    ? `${cmd.lineCount}L`
    : cmd.charCount > 72
      ? `${cmd.charCount}ch`
      : null;

  return (
    <div className={`ops-cmd-bar-wrap ${expanded ? "is-expanded" : ""}`}>
      <div className="ops-cmd-bar-row">
        <button
          type="button"
          className="ops-cmd-bar-toggle"
          onClick={() => setExpanded((v) => !v)}
          aria-expanded={expanded}
          title={expanded ? "Collapse command" : "Click to expand full command"}
        >
          <span className="ops-cmd-prompt" aria-hidden="true">
            $
          </span>
          {expanded ? (
            <span className="ops-cmd-summary">
              Full command{sizeBadge ? ` · ${sizeBadge}` : ""}
              {run.cwd ? ` · ${run.cwd}` : ""}
            </span>
          ) : (
            <span className="ops-cmd-line">{cmd.singleLine}</span>
          )}
        </button>

        <div className="ops-cmd-bar-actions">
          {!expanded && sizeBadge && <span className="ops-cmd-size-pill">{sizeBadge}</span>}
          <button
            type="button"
            className="btn-ghost-xs"
            onClick={() => setExpanded((v) => !v)}
            title={expanded ? "Collapse command" : "Expand full command inline"}
          >
            {expanded ? "Hide ▴" : cmd.isLong ? "Expand ▾" : "▾"}
          </button>
          <button
            type="button"
            className="btn-ghost-xs"
            onClick={async (e) => {
              e.stopPropagation();
              const ok = await copyTextToClipboard(cmd.fullCode);
              if (!ok) return;
              setCopied(true);
              if (timerRef.current !== null) window.clearTimeout(timerRef.current);
              timerRef.current = window.setTimeout(() => {
                setCopied(false);
                timerRef.current = null;
              }, 1500);
            }}
            title="Copy full command"
          >
            {copied ? "Copied ✓" : "Copy"}
          </button>
          <button
            type="button"
            className="btn-ghost-xs"
            onClick={(e) => {
              e.stopPropagation();
              onInspect();
            }}
            title="Open full command & output inspector"
          >
            Inspect
          </button>
        </div>
      </div>

      {expanded && (
        <div className="ops-cmd-expanded">
          <pre className="ops-cmd-full">{cmd.fullCode}</pre>
          {cmd.isLegacyTruncated && (
            <div className="ops-cmd-note">
              Historical run recorded before full-command capture; showing the stored 140-char preview.
            </div>
          )}
        </div>
      )}
    </div>
  );
};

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
  const [inspectOpen, setInspectOpen] = useState(false);
  const preRef = useRef<HTMLPreElement | null>(null);
  const isRunning = run.status === "running";
  const cmd = useMemo(() => resolveDesktopOpsCommand(run), [run]);

  useEffect(() => {
    if (open && preRef.current) {
      preRef.current.scrollTop = preRef.current.scrollHeight;
    }
  }, [open, run.chunks.length, run.status]);

  const statusText = formatOpsStatusText(run);

  return (
    <>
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
            {cmd.singleLine && (
              <span className="ops-preview" title={cmd.fullCode}>
                {cmd.singleLine}
              </span>
            )}
          </div>
          <div className="ops-card-right">
            <span className={`ops-status-pill tone-${run.status}`}>{statusText}</span>
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={(e) => {
                e.stopPropagation();
                setInspectOpen(true);
              }}
              title="Inspect full command & output"
            >
              Inspect
            </button>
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
            <DesktopOpsCommandBar
              run={run}
              onInspect={() => setInspectOpen(true)}
              defaultExpanded={cmd.isLong}
            />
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

      <DesktopOpsInspectorModal
        run={inspectOpen ? run : null}
        onClose={() => setInspectOpen(false)}
        onCancel={onCancel}
      />
    </>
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
  const [inspectedKey, setInspectedKey] = useState<string | null>(null);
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

  const inspectedRun = useMemo(
    () => (inspectedKey ? runs.find((r) => r.key === inspectedKey) ?? null : null),
    [runs, inspectedKey]
  );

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

  if (!focusedRun && !inspectedRun) return null;

  const isRunning = focusedRun?.status === "running";
  const runningCount = activeRuns.length;
  const cmdFirstLine = focusedRun ? resolveDesktopOpsCommand(focusedRun).singleLine : "";
  const liveTicker = focusedRun && isRunning ? latestOutputLine(focusedRun) : null;
  const previewText = liveTicker || (cmdFirstLine ? `$ ${cmdFirstLine}` : "(terminal output)");

  return (
    <>
      {focusedRun && (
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
              <DesktopOpsCommandBar
                run={focusedRun}
                onInspect={() => setInspectedKey(focusedRun.key)}
              />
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
      )}

      <DesktopOpsInspectorModal
        run={inspectedRun}
        onClose={() => setInspectedKey(null)}
        onCancel={onCancel}
      />
    </>
  );
};
