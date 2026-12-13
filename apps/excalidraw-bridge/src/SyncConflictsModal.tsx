import React, { useState } from "react";
import { bridgeApi } from "./client";
import type {
  WorkspaceSyncConflictDto,
  WorkspaceSyncConflictFileDto,
  WorkspaceSyncResolution,
} from "./types";

export function formatConflictKindLabel(kind: string): string {
  switch (kind) {
    case "destination_modified":
      return "Modified";
    case "destination_untracked":
      return "Untracked";
    case "destination_deleted":
      return "Deleted";
    case "destination_staged":
      return "Staged";
    case "destination_unmerged":
      return "Unmerged";
    case "both_modified":
      return "Both Modified";
    case "commit_diverged":
      return "Committed";
    case "branch_diverged":
      return "Branch Diverged";
    case "tag_diverged":
      return "Tag Diverged";
    default:
      return kind ? kind.replace(/_/g, " ") : "Diverged";
  }
}

export function formatConflictFileDetail(f: WorkspaceSyncConflictFileDto): string {
  const parts: string[] = [];
  if (f.source_status) {
    parts.push(`source: ${f.source_status.replace(/_/g, " ")}`);
  }
  if (f.target_status) {
    parts.push(`target: ${f.target_status.replace(/_/g, " ")}`);
  }
  return parts.join(" · ");
}

interface SyncConflictsModalProps {
  open: boolean;
  connected: boolean;
  readOnly?: boolean;
  conflicts: WorkspaceSyncConflictDto[];
  onResolved: () => void;
  onNotify: (msg: string) => void;
  onClose: () => void;
}

export const SyncConflictsModal: React.FC<SyncConflictsModalProps> = ({
  open,
  connected,
  readOnly = false,
  conflicts,
  onResolved,
  onNotify,
  onClose,
}) => {
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  React.useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  if (!open) return null;

  const handleResolve = async (
    conflict: WorkspaceSyncConflictDto,
    resolution: WorkspaceSyncResolution
  ) => {
    if (readOnly) return;
    const targetDisplay = conflict.target_label || conflict.target_worker;
    if (
      resolution === "overwrite_target_with_source" &&
      !window.confirm(
        `Force overwrite ${targetDisplay}:${conflict.target_path}? Destination-only edits, staged changes, and untracked files will be discarded without a backup.`
      )
    ) {
      return;
    }
    setBusyId(conflict.conflict_id);
    setError(null);
    try {
      const resp = await bridgeApi.resolveWorkspaceSyncConflict(
        conflict.conflict_id,
        resolution
      );
      const serverMsg =
        resp?.result && typeof resp.result.message === "string"
          ? resp.result.message
          : null;
      onNotify(
        serverMsg ||
          `Resolved sync conflict on ${conflict.project_id} (${resolution.replace(/_/g, " ")})`
      );
      onResolved();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div
      className="modal-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
      style={{
        position: "fixed",
        inset: 0,
        background: "rgba(15, 23, 42, 0.55)",
        zIndex: 90,
        display: "flex",
        alignItems: "center",
        justifyContent: "center",
        padding: 16,
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Workspace Sync Conflicts"
        style={{
          background: "#fff",
          borderRadius: 12,
          border: "1px solid #cbd5e1",
          boxShadow: "0 20px 50px rgba(15, 23, 42, 0.28)",
          width: "min(860px, 96vw)",
          maxHeight: "88vh",
          display: "flex",
          flexDirection: "column",
          overflow: "hidden",
        }}
      >
        <div
          style={{
            padding: "14px 18px",
            borderBottom: "1px solid #e2e8f0",
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
          }}
        >
          <div>
            <h3 style={{ margin: 0, fontSize: 16 }}>
              Workspace Sync Conflicts ({conflicts.length})
            </h3>
            <div style={{ fontSize: 12, color: "#64748b", marginTop: 2 }}>
              Synchronization paused before mutating destination files so independent changes on both machines are preserved.
            </div>
          </div>
          <button className="pill-btn" onClick={onClose}>
            Close
          </button>
        </div>

        <div style={{ padding: 18, overflowY: "auto", display: "flex", flexDirection: "column", gap: 14 }}>
          {readOnly && (
            <div
              style={{
                padding: "8px 12px",
                borderRadius: 8,
                background: "#fef3c7",
                border: "1px solid #f59e0b",
                color: "#92400e",
                fontSize: 12,
              }}
            >
              Replay mode is read-only — exit recorded replay to resolve workspace sync conflicts.
            </div>
          )}

          {error && (
            <div
              style={{
                padding: "8px 12px",
                borderRadius: 8,
                background: "#fef2f2",
                border: "1px solid #fecaca",
                color: "#b91c1c",
                fontSize: 12,
              }}
            >
              {error}
            </div>
          )}

          {conflicts.length === 0 ? (
            <div style={{ fontSize: 13, color: "#64748b", padding: 16, textAlign: "center" }}>
              No pending workspace sync conflicts.
            </div>
          ) : (
            conflicts.map((c) => {
              const busy = busyId === c.conflict_id;
              return (
                <div
                  key={c.conflict_id}
                  style={{
                    border: "1px solid #fed7aa",
                    background: "#fffbeb",
                    borderRadius: 10,
                    padding: 14,
                    display: "flex",
                    flexDirection: "column",
                    gap: 10,
                  }}
                >
                  <div style={{ display: "flex", justifyContent: "space-between", gap: 10, flexWrap: "wrap" }}>
                    <div>
                      <strong style={{ fontSize: 14, color: "#9a3412" }}>{c.project_id}</strong>{" "}
                      <span style={{ fontSize: 12, color: "#78350f" }}>
                        {c.source_label || c.source_worker} → {c.target_label || c.target_worker} ({c.target_path})
                      </span>
                    </div>
                    <span style={{ fontSize: 11, color: "#92400e" }}>
                      {c.destination_commits_ahead > 0
                        ? `${c.destination_commits_ahead} destination commit(s) ahead · `
                        : ""}
                      {c.files.length} item(s) affected
                    </span>
                  </div>

                  <div style={{ fontSize: 12, color: "#7c2d12" }}>{c.reason}</div>

                  {c.files.length > 0 && (
                    <div
                      style={{
                        background: "#fff",
                        border: "1px solid #fde68a",
                        borderRadius: 6,
                        padding: "8px 10px",
                        maxHeight: 160,
                        overflowY: "auto",
                        fontFamily: "monospace",
                        fontSize: 11,
                      }}
                    >
                      {c.files.map((f, idx) => {
                        const detail = formatConflictFileDetail(f);
                        return (
                          <div
                            key={`${f.path}-${idx}`}
                            style={{ display: "flex", justifyContent: "space-between", gap: 10, padding: "2px 0" }}
                          >
                            <span>
                              <strong>[{formatConflictKindLabel(f.conflict_kind)}]</strong> {f.path}
                            </span>
                            <span style={{ color: "#64748b" }}>
                              {detail || f.conflict_kind}
                            </span>
                          </div>
                        );
                      })}
                    </div>
                  )}

                  <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                    <button
                      className="btn"
                      disabled={readOnly || !connected || busy}
                      onClick={() => void handleResolve(c, "keep_destination")}
                    >
                      Keep Destination
                    </button>
                    <button
                      className="btn primary"
                      disabled={readOnly || !connected || busy}
                      onClick={() => void handleResolve(c, "backup_target_and_apply_source")}
                    >
                      Backup Target &amp; Apply Source
                    </button>
                    <button
                      className="btn"
                      disabled={readOnly || !connected || busy}
                      onClick={() => void handleResolve(c, "sync_destination_to_source")}
                    >
                      Sync Destination → Source
                    </button>
                    <button
                      className="btn"
                      disabled={readOnly || !connected || busy}
                      onClick={() => void handleResolve(c, "overwrite_target_with_source")}
                      style={{ color: "#b91c1c", borderColor: "#fca5a5" }}
                    >
                      Overwrite Target
                    </button>
                  </div>
                </div>
              );
            })
          )}
        </div>
      </div>
    </div>
  );
};
