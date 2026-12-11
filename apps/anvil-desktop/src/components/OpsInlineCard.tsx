import React, { useEffect, useRef, useState } from "react";
import type { DesktopOpsRun } from "../types";

export const OpsInlineCard: React.FC<{
  run: DesktopOpsRun;
  onCancel?: (execId: string) => void;
  defaultOpen?: boolean;
}> = ({ run, onCancel, defaultOpen = false }) => {
  const [open, setOpen] = useState(defaultOpen || run.status === "running");
  const preRef = useRef<HTMLPreElement | null>(null);
  const isRunning = run.status === "running";

  useEffect(() => {
    if (isRunning) setOpen(true);
  }, [isRunning]);

  useEffect(() => {
    if (open && preRef.current) {
      preRef.current.scrollTop = preRef.current.scrollHeight;
    }
  }, [open, run.chunks.length, run.status]);

  const statusText = isRunning
    ? "LIVE"
    : run.status === "ok"
      ? `exit 0${run.duration_ms != null ? ` · ${run.duration_ms}ms` : ""}`
      : run.status === "cancelled"
        ? "cancelled"
        : run.status === "timed_out"
          ? "timeout"
          : `exit ${run.exit_code ?? -1}`;

  return (
    <div className={`ops-card status-${run.status}`}>
      <div className="ops-card-head" onClick={() => setOpen((v) => !v)} role="button" tabIndex={0}>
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
