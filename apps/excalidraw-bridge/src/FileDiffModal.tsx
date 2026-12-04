import React, { useMemo, useState } from "react";
import type { FileVisualDiff } from "./types";

interface FileDiffModalProps {
  projectId: string;
  path: string;
  diff: FileVisualDiff | null;
  loading: boolean;
  error: string | null;
  sourceNote?: string;
  onOpenInEditor?: () => void;
  onRefresh?: () => void;
  onClose: () => void;
  initialViewMode?: "unified" | "split";
}

interface ParsedDiffRow {
  kind: "hunk" | "meta" | "add" | "del" | "ctx";
  oldLine: number | null;
  newLine: number | null;
  text: string;
}

interface SplitDiffRow {
  kind: "hunk" | "pair";
  header?: string;
  leftLine: number | null;
  leftText: string;
  leftKind: "del" | "ctx" | "empty";
  rightLine: number | null;
  rightText: string;
  rightKind: "add" | "ctx" | "empty";
}

function parseUnifiedDiff(unified: string): ParsedDiffRow[] {
  const rows: ParsedDiffRow[] = [];
  let oldNum = 0;
  let newNum = 0;
  for (const rawLine of unified.split(/\r?\n/)) {
    if (
      rawLine.startsWith("diff --git") ||
      rawLine.startsWith("index ") ||
      rawLine.startsWith("--- ") ||
      rawLine.startsWith("+++ ") ||
      rawLine.startsWith("new file mode") ||
      rawLine.startsWith("deleted file mode")
    ) {
      rows.push({ kind: "meta", oldLine: null, newLine: null, text: rawLine });
      continue;
    }
    if (rawLine.startsWith("@@")) {
      const m = /@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(rawLine);
      if (m) {
        oldNum = parseInt(m[1], 10);
        newNum = parseInt(m[2], 10);
      }
      rows.push({ kind: "hunk", oldLine: null, newLine: null, text: rawLine });
      continue;
    }
    if (rawLine.startsWith("+")) {
      rows.push({ kind: "add", oldLine: null, newLine: newNum, text: rawLine.slice(1) });
      newNum += 1;
    } else if (rawLine.startsWith("-")) {
      rows.push({ kind: "del", oldLine: oldNum, newLine: null, text: rawLine.slice(1) });
      oldNum += 1;
    } else if (rawLine.startsWith(" ")) {
      rows.push({ kind: "ctx", oldLine: oldNum, newLine: newNum, text: rawLine.slice(1) });
      oldNum += 1;
      newNum += 1;
    } else if (rawLine.length > 0) {
      rows.push({ kind: "meta", oldLine: null, newLine: null, text: rawLine });
    }
  }
  return rows;
}

function toSplitRows(rows: ParsedDiffRow[]): SplitDiffRow[] {
  const out: SplitDiffRow[] = [];
  let i = 0;
  while (i < rows.length) {
    const r = rows[i];
    if (r.kind === "meta") {
      i += 1;
      continue;
    }
    if (r.kind === "hunk") {
      out.push({
        kind: "hunk",
        header: r.text,
        leftLine: null,
        leftText: "",
        leftKind: "empty",
        rightLine: null,
        rightText: "",
        rightKind: "empty",
      });
      i += 1;
      continue;
    }
    if (r.kind === "ctx") {
      out.push({
        kind: "pair",
        leftLine: r.oldLine,
        leftText: r.text,
        leftKind: "ctx",
        rightLine: r.newLine,
        rightText: r.text,
        rightKind: "ctx",
      });
      i += 1;
      continue;
    }
    // Pair contiguous del + add blocks side-by-side cleanly!
    const dels: ParsedDiffRow[] = [];
    const adds: ParsedDiffRow[] = [];
    while (i < rows.length && rows[i].kind === "del") {
      dels.push(rows[i]);
      i += 1;
    }
    while (i < rows.length && rows[i].kind === "add") {
      adds.push(rows[i]);
      i += 1;
    }
    const maxLen = Math.max(dels.length, adds.length);
    for (let k = 0; k < maxLen; k++) {
      const d = dels[k];
      const a = adds[k];
      out.push({
        kind: "pair",
        leftLine: d?.oldLine ?? null,
        leftText: d?.text ?? "",
        leftKind: d ? "del" : "empty",
        rightLine: a?.newLine ?? null,
        rightText: a?.text ?? "",
        rightKind: a ? "add" : "empty",
      });
    }
  }
  return out;
}

export const FileDiffModal: React.FC<FileDiffModalProps> = ({
  projectId,
  path,
  diff,
  loading,
  error,
  sourceNote,
  onOpenInEditor,
  onRefresh,
  onClose,
  initialViewMode = "split",
}) => {
  const [viewMode, setViewMode] = useState<"unified" | "split">(initialViewMode);

  const parsedRows = useMemo(
    () => (diff?.unified_diff ? parseUnifiedDiff(diff.unified_diff) : []),
    [diff?.unified_diff]
  );
  const splitRows = useMemo(() => toSplitRows(parsedRows), [parsedRows]);

  const statusColor =
    diff?.status === "added"
      ? "#15803d"
      : diff?.status === "deleted"
        ? "#dc2626"
        : diff?.status === "modified"
          ? "#ea580c"
          : "#475569";

  const hasDiffLines = parsedRows.some(
    (r) => r.kind === "add" || r.kind === "del" || r.kind === "hunk"
  );

  return (
    <div
      className="diff-modal-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="diff-modal-card" role="dialog" aria-label={`Visual Diff for ${path}`}>
        <div className="diff-modal-header">
          <div className="diff-modal-title-group">
            <span className="diff-status-pill" style={{ background: statusColor }}>
              {(diff?.status ?? "FILE").toUpperCase()}
            </span>
            <strong className="diff-file-path">
              {projectId}/{path}
            </strong>
            {diff && (diff.added_lines > 0 || diff.removed_lines > 0) && (
              <span className="diff-line-stats">
                <span className="diff-stat-add">+{diff.added_lines}</span>
                <span className="diff-stat-del">−{diff.removed_lines}</span>
              </span>
            )}
            {sourceNote && <span className="diff-source-note">{sourceNote}</span>}
          </div>

          <div className="diff-modal-actions">
            <div className="diff-mode-toggle">
              <button
                className={`mini-btn ${viewMode === "split" ? "active" : ""}`}
                onClick={() => setViewMode("split")}
              >
                Split
              </button>
              <button
                className={`mini-btn ${viewMode === "unified" ? "active" : ""}`}
                onClick={() => setViewMode("unified")}
              >
                Unified
              </button>
            </div>
            {onOpenInEditor && (
              <button
                className="mini-btn"
                onClick={onOpenInEditor}
                title={`Open ${path} in your local editor`}
              >
                Open in Editor
              </button>
            )}
            {onRefresh && (
              <button className="mini-btn" onClick={onRefresh} disabled={loading}>
                {loading ? "Loading…" : "Refresh"}
              </button>
            )}
            <button className="mini-btn" onClick={onClose} title="Close visual diff">
              ✕
            </button>
          </div>
        </div>

        <div className="diff-modal-body">
          {loading && !diff ? (
            <div className="diff-empty-state">Loading visual diff…</div>
          ) : error ? (
            <div className="error-banner" style={{ margin: 12 }}>
              {error}
            </div>
          ) : !diff ? (
            <div className="diff-empty-state">No diff available for this file.</div>
          ) : diff.is_binary ? (
            <div className="diff-empty-state">{diff.unified_diff || "Binary file"}</div>
          ) : !hasDiffLines ? (
            <div className="diff-clean-preview">
              <div className="diff-clean-banner">
                No uncommitted git changes on <code>{path}</code> — showing current file contents:
              </div>
              <pre className="diff-clean-code">
                {(diff.new_content || "(empty file)").split(/\r?\n/).map((line, idx) => (
                  <div className="diff-clean-line" key={idx}>
                    <span className="diff-ln">{idx + 1}</span>
                    <span className="diff-code-text">{line}</span>
                  </div>
                ))}
              </pre>
            </div>
          ) : viewMode === "unified" ? (
            <div className="diff-unified-table">
              {parsedRows.map((row, idx) => (
                <div className={`diff-row diff-row-${row.kind}`} key={idx}>
                  <span className="diff-ln">{row.oldLine ?? ""}</span>
                  <span className="diff-ln">{row.newLine ?? ""}</span>
                  <span className="diff-sign">
                    {row.kind === "add" ? "+" : row.kind === "del" ? "−" : " "}
                  </span>
                  <span className="diff-code-text">{row.text}</span>
                </div>
              ))}
            </div>
          ) : (
            <div className="diff-split-table">
              {splitRows.map((row, idx) =>
                row.kind === "hunk" ? (
                  <div className="diff-split-hunk" key={idx}>
                    {row.header}
                  </div>
                ) : (
                  <div className="diff-split-row" key={idx}>
                    <div className={`diff-split-cell diff-cell-${row.leftKind}`}>
                      <span className="diff-ln">{row.leftLine ?? ""}</span>
                      <span className="diff-sign">{row.leftKind === "del" ? "−" : " "}</span>
                      <span className="diff-code-text">{row.leftText}</span>
                    </div>
                    <div className={`diff-split-cell diff-cell-${row.rightKind}`}>
                      <span className="diff-ln">{row.rightLine ?? ""}</span>
                      <span className="diff-sign">{row.rightKind === "add" ? "+" : " "}</span>
                      <span className="diff-code-text">{row.rightText}</span>
                    </div>
                  </div>
                )
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
