import React, { useCallback, useEffect, useState } from "react";
import { bridgeApi } from "./client";
import type { LocalDirBrowseListing } from "./types";

interface AdoptRepoModalProps {
  connected: boolean;
  onAdoptViaBelt: (opts: { path: string; alias?: string; initialTask?: string }) => Promise<void>;
  onClose: () => void;
}

export const AdoptRepoModal: React.FC<AdoptRepoModalProps> = ({
  connected,
  onAdoptViaBelt,
  onClose,
}) => {
  const [listing, setListing] = useState<LocalDirBrowseListing | null>(null);
  const [pathInput, setPathInput] = useState("");
  const [aliasInput, setAliasInput] = useState("");
  const [taskInput, setTaskInput] = useState("");
  const [loading, setLoading] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadDir = useCallback(async (targetPath?: string) => {
    setLoading(true);
    setError(null);
    try {
      const res = await bridgeApi.browseLocalFs(targetPath);
      setListing(res.listing);
      setPathInput(res.listing.current_path);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (connected) {
      void loadDir();
    }
  }, [connected, loadDir]);

  const submitAdopt = async (targetPath: string) => {
    const clean = targetPath.trim();
    if (!clean) return;
    setSubmitting(true);
    setError(null);
    try {
      await onAdoptViaBelt({
        path: clean,
        alias: aliasInput.trim() || undefined,
        initialTask: taskInput.trim() || undefined,
      });
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSubmitting(false);
    }
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  return (
    <div
      className="diff-modal-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="diff-modal-card adopt-modal-card"
        role="dialog"
        aria-label="Adopt Existing Local Folder / Git Repo via Burst Belt"
      >
        <div className="diff-modal-header">
          <div className="diff-modal-title-group">
            <span className="diff-status-pill" style={{ background: "#0f766e" }}>
              BURST BELT · ADOPT REPO
            </span>
            <strong className="diff-file-path">Adopt Existing Local Folder / Git Repo</strong>
          </div>
          <button className="mini-btn" onClick={onClose} title="Close">
            ✕
          </button>
        </div>

        <div className="adopt-modal-body">
          <div className="adopt-hint">
            Adopting sends a real Burst Belt request that verifies the folder &amp; git repo
            read-only (never modifies files or runs <code>git init</code>), registers the project
            floor, binds <code>git ws</code>, and mounts its live 3D Isometric Filesystem Tree.
          </div>

          <form
            className="adopt-path-row"
            onSubmit={(e) => {
              e.preventDefault();
              void loadDir(pathInput);
            }}
          >
            <button
              type="button"
              className="mini-btn"
              disabled={!listing?.parent_path || loading}
              onClick={() => listing?.parent_path && void loadDir(listing.parent_path)}
              title="Go to parent directory"
            >
              ↑ Up
            </button>
            <input
              type="text"
              className="adopt-input"
              value={pathInput}
              onChange={(e) => setPathInput(e.target.value)}
              placeholder="/home/user/path/to/repo or ~/CodingFiles/..."
              aria-label="Local folder path"
            />
            <button type="submit" className="mini-btn" disabled={!connected || loading}>
              {loading ? "…" : "Browse"}
            </button>
            <button
              type="button"
              className="btn primary"
              disabled={!connected || submitting || !pathInput.trim()}
              onClick={() => void submitAdopt(pathInput)}
              title="Send this folder path through the Burst Belt to adopt as a tracked project"
            >
              {submitting ? "Sending…" : "Adopt via Burst Belt →"}
            </button>
          </form>

          {listing && (
            <div className="adopt-current-bar">
              <span className="adopt-current-path">{listing.current_path}</span>
              <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
                {listing.current_is_git_repo ? (
                  <span className="adopt-git-pill">
                    git ✓ {listing.current_branch ? `· ${listing.current_branch}` : ""}
                  </span>
                ) : (
                  <span className="badge">folder</span>
                )}
                {listing.current_stack_hint && (
                  <span className="badge">{listing.current_stack_hint}</span>
                )}
              </div>
            </div>
          )}

          <div className="adopt-options-grid">
            <label className="adopt-field">
              <span>Project name / alias (optional — defaults to folder name)</span>
              <input
                type="text"
                className="adopt-input"
                value={aliasInput}
                onChange={(e) => setAliasInput(e.target.value)}
                placeholder="Leave blank to use folder basename"
              />
            </label>
            <label className="adopt-field">
              <span>Optional initial task (leave blank to adopt read-only without building)</span>
              <input
                type="text"
                className="adopt-input"
                value={taskInput}
                onChange={(e) => setTaskInput(e.target.value)}
                placeholder="e.g. Inspect Cargo.toml and summarize architecture"
              />
            </label>
          </div>

          {error && <div className="error-banner">{error}</div>}

          <div className="adopt-dir-list">
            {!connected ? (
              <div className="diff-empty-state">
                anvil-viz-server (:4177) is offline — start it to browse local folders.
              </div>
            ) : loading && !listing ? (
              <div className="diff-empty-state">Scanning local directories…</div>
            ) : !listing || listing.entries.length === 0 ? (
              <div className="diff-empty-state">
                No subdirectories here. Click <strong>Adopt via Burst Belt →</strong> above to adopt
                this folder directly.
              </div>
            ) : (
              listing.entries.map((entry) => (
                <div className="adopt-dir-row" key={entry.path}>
                  <button
                    type="button"
                    className="adopt-dir-open"
                    onClick={() => void loadDir(entry.path)}
                    title={`Browse into ${entry.path}`}
                  >
                    <span className="adopt-dir-icon">{entry.is_git_repo ? "📦" : "📁"}</span>
                    <span className="adopt-dir-name">{entry.name}</span>
                    {entry.is_git_repo && (
                      <span className="adopt-git-pill">
                        git ✓{entry.branch ? ` · ${entry.branch}` : ""}
                      </span>
                    )}
                    {entry.stack_hint && <span className="badge">{entry.stack_hint}</span>}
                  </button>
                  <button
                    type="button"
                    className="mini-btn green"
                    disabled={submitting}
                    onClick={() => void submitAdopt(entry.path)}
                    title={`Adopt ${entry.path} via the Burst Belt`}
                  >
                    Adopt →
                  </button>
                </div>
              ))
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
