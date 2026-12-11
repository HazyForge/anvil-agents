import React, { useEffect, useState } from "react";
import { desktopApi } from "../ipc";
import type { PeerFileVisualDiff, PeerFsTreeEntry } from "../types";
import { RefreshIcon, XIcon } from "./AnvilIcon";

interface FileDiffModalProps {
  project: { id: string; name: string } | null;
  onClose: () => void;
}

export const FileDiffModal: React.FC<FileDiffModalProps> = ({ project, onClose }) => {
  const [entries, setEntries] = useState<PeerFsTreeEntry[]>([]);
  const [rootPath, setRootPath] = useState("");
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [diff, setDiff] = useState<PeerFileVisualDiff | null>(null);
  const [loadingTree, setLoadingTree] = useState(false);
  const [loadingDiff, setLoadingDiff] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadTree = async (projectId: string) => {
    setLoadingTree(true);
    setError(null);
    setDiff(null);
    setSelectedPath(null);
    try {
      const res = await desktopApi.inspectWorkspaceTree(projectId);
      if (!res.ok) {
        setError(res.error || "Failed to inspect project workspace.");
        setEntries([]);
        return;
      }
      setRootPath(res.resolved_path || res.active_workspace_path);
      const files = (res.entries || []).filter((e) => !e.is_dir);
      // Prioritize modified/untracked files at top
      files.sort((a, b) => {
        const aDirty = a.status !== "clean" && a.status !== "" ? 1 : 0;
        const bDirty = b.status !== "clean" && b.status !== "" ? 1 : 0;
        return bDirty - aDirty || a.path.localeCompare(b.path);
      });
      setEntries(files);
      const firstDirty = files.find((f) => f.status !== "clean" && f.status !== "") ?? files[0];
      if (firstDirty) {
        void loadDiff(projectId, firstDirty.path);
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setLoadingTree(false);
    }
  };

  const loadDiff = async (projectId: string, path: string) => {
    setSelectedPath(path);
    setLoadingDiff(true);
    setError(null);
    try {
      const res = await desktopApi.inspectWorkspaceFileDiff(projectId, path);
      if (!res.ok || !res.diff) {
        setDiff(null);
        if (res.error) setError(res.error);
      } else {
        setDiff(res.diff);
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setLoadingDiff(false);
    }
  };

  useEffect(() => {
    if (project) {
      void loadTree(project.id);
    }
  }, [project]);

  if (!project) return null;

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card modal-xl"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-label={`Workspace Files & Diff — ${project.name}`}
      >
        <div className="modal-head">
          <div>
            <h2 className="modal-title">{project.name} · Workspace Files</h2>
            <p className="modal-subtitle mono-text">{rootPath || "Read-only cluster inspection"}</p>
          </div>
          <div className="modal-head-actions">
            <button
              type="button"
              className="btn-ghost-sm"
              disabled={loadingTree}
              onClick={() => void loadTree(project.id)}
            >
              <RefreshIcon size={13} /> Refresh
            </button>
            <button type="button" className="icon-btn" onClick={onClose} aria-label="Close">
              <XIcon size={16} />
            </button>
          </div>
        </div>

        {error && <div className="modal-alert error">{error}</div>}

        <div className="diff-modal-grid">
          <div className="diff-file-list">
            {loadingTree ? (
              <div className="drawer-empty">Scanning workspace…</div>
            ) : entries.length === 0 ? (
              <div className="drawer-empty">No files returned.</div>
            ) : (
              entries.slice(0, 200).map((f) => {
                const dirty = f.status && f.status !== "clean";
                return (
                  <button
                    key={f.path}
                    type="button"
                    className={`diff-file-row ${selectedPath === f.path ? "active" : ""}`}
                    onClick={() => void loadDiff(project.id, f.path)}
                  >
                    <span className="diff-file-path" title={f.path}>
                      {f.path}
                    </span>
                    {dirty && <span className="mono-chip amber">{f.status}</span>}
                  </button>
                );
              })
            )}
          </div>

          <div className="diff-viewer">
            {loadingDiff ? (
              <div className="drawer-empty">Loading diff…</div>
            ) : !diff ? (
              <div className="drawer-empty">Select a file on the left to inspect its diff.</div>
            ) : diff.is_binary ? (
              <div className="drawer-empty">Binary file ({diff.path})</div>
            ) : (
              <div className="diff-content-wrap">
                <div className="diff-viewer-head">
                  <span className="mono-text">{diff.path}</span>
                  <div className="diff-stats">
                    <span className="diff-add">+{diff.added_lines}</span>
                    <span className="diff-del">-{diff.removed_lines}</span>
                  </div>
                </div>
                <pre className="diff-pre">
                  {(diff.unified_diff || diff.new_content || "(empty file)")
                    .split("\n")
                    .map((line, i) => {
                      const cls = line.startsWith("+")
                        ? "diff-line add"
                        : line.startsWith("-")
                          ? "diff-line del"
                          : line.startsWith("@@")
                            ? "diff-line hunk"
                            : "diff-line";
                      return (
                        <div key={i} className={cls}>
                          {line || " "}
                        </div>
                      );
                    })}
                </pre>
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
