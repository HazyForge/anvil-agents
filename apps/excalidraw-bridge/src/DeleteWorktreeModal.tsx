import React, { useEffect, useState } from "react";
import type { WorktreeHoverMeta } from "./types";

interface DeleteWorktreeModalProps {
  worktree: WorktreeHoverMeta;
  connected: boolean;
  onConfirmDelete: (force: boolean) => Promise<void>;
  onClose: () => void;
}

export const DeleteWorktreeModal: React.FC<DeleteWorktreeModalProps> = ({
  worktree,
  connected,
  onConfirmDelete,
  onClose,
}) => {
  const [force, setForce] = useState<boolean>(worktree.isPrunable);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !submitting) {
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onClose, submitting]);

  const branchLabel = worktree.branch ?? (worktree.isDetached ? "detached HEAD" : worktree.label);

  const handleConfirm = async () => {
    if (!connected || submitting || worktree.isMain) return;
    setSubmitting(true);
    setError(null);
    try {
      await onConfirmDelete(force);
      onClose();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setError(msg);
      if (
        !force &&
        (msg.toLowerCase().includes("--force") ||
          msg.toLowerCase().includes("modified or untracked") ||
          msg.toLowerCase().includes("locked"))
      ) {
        setForce(true);
      }
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div
      className="diff-modal-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !submitting) onClose();
      }}
    >
      <div
        className="diff-modal-card wt-delete-modal-card"
        role="dialog"
        aria-modal="true"
        aria-label={worktree.isPrunable ? "Confirm Prune Worktree" : "Confirm Delete Worktree"}
      >
        <div className="diff-modal-header">
          <div className="diff-modal-title-group">
            <span className="diff-status-pill" style={{ background: "#dc2626" }}>
              {worktree.isPrunable ? "GIT WORKTREE · PRUNE" : "GIT WORKTREE · DELETE"}
            </span>
            <strong className="diff-file-path">
              {worktree.isPrunable ? "Prune Missing Worktree?" : "Delete Git Worktree?"}
            </strong>
          </div>
          <button
            className="mini-btn"
            onClick={onClose}
            disabled={submitting}
            title="Close (Esc)"
          >
            ✕
          </button>
        </div>

        <div className="wt-delete-modal-body">
          <div className="wt-delete-summary">
            <div className="wt-delete-row">
              <span>Project</span>
              <strong>{worktree.projectId}</strong>
            </div>
            <div className="wt-delete-row">
              <span>Branch</span>
              <strong>{branchLabel}</strong>
            </div>
            {worktree.headCommit && (
              <div className="wt-delete-row">
                <span>HEAD</span>
                <strong>{worktree.headCommit}</strong>
              </div>
            )}
            <div className="wt-delete-row">
              <span>Path</span>
              <strong className="wt-delete-path">{worktree.path}</strong>
            </div>
          </div>

          {worktree.isActiveWorkspace && (
            <div className="wt-delete-warning">
              <strong>Currently checked out:</strong> Deleting this worktree will switch{" "}
              <code>{worktree.projectId}</code>&apos;s active <code>git ws</code> back to the
              primary (main) worktree first.
            </div>
          )}

          {worktree.dirtyCount > 0 && !worktree.isPrunable && (
            <div className="wt-delete-warning danger">
              <strong>
                {worktree.dirtyCount} uncommitted/untracked file
                {worktree.dirtyCount === 1 ? "" : "s"} detected.
              </strong>{" "}
              Git requires <code>--force</code> to delete a dirty worktree and will permanently
              discard local edits inside this checkout directory.
            </div>
          )}

          {worktree.isLocked && !worktree.isPrunable && (
            <div className="wt-delete-warning danger">
              <strong>Worktree is locked.</strong> Force delete is required to remove a locked git
              worktree.
            </div>
          )}

          {!worktree.isPrunable && (
            <label className="wt-delete-force-toggle">
              <input
                type="checkbox"
                checked={force}
                onChange={(e) => setForce(e.target.checked)}
                disabled={submitting}
              />
              <span>
                Force remove (<code>git worktree remove --force</code>
                {worktree.isLocked ? " --force" : ""})
              </span>
            </label>
          )}

          {!connected && (
            <div className="wt-delete-warning danger">
              <code>anvil-viz-server (:4177)</code> is offline — cannot remove worktrees in offline
              replay mode.
            </div>
          )}

          {error && <div className="wt-delete-error">{error}</div>}

          <div className="wt-delete-footer">
            <button
              type="button"
              className="mini-btn"
              onClick={onClose}
              disabled={submitting}
            >
              Cancel
            </button>
            <button
              type="button"
              className="iso-tooltip-btn danger solid"
              onClick={() => void handleConfirm()}
              disabled={!connected || submitting || worktree.isMain}
            >
              {submitting
                ? worktree.isPrunable
                  ? "Pruning…"
                  : "Deleting…"
                : worktree.isPrunable
                  ? "Confirm Prune"
                  : force
                    ? "Force Delete Worktree"
                    : "Confirm Delete Worktree"}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
