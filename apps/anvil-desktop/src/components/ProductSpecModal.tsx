import React, { createContext, useEffect } from "react";
import { ProductSpecWorkspace, type ProductSpecApi } from "@anvil/ui";
import { desktopApi } from "../ipc";
import type { ExecutionInboxDto, ProjectOverviewDto } from "../types";
import { XIcon } from "./AnvilIcon";
import { ChatMarkdown } from "./ChatMarkdown";

/** Tauri IPC transport for the shared Product Spec widgets. */
export const desktopProductSpecApi: ProductSpecApi = {
  get: desktopApi.getProjectProductSpec,
  save: desktopApi.updateProjectProductSpec,
  stage: desktopApi.stageProjectProductSpecChanges,
  resolve: desktopApi.resolveProjectProductSpecChange,
};

export const renderSpecMarkdown = (content: string): React.ReactNode => (
  <ChatMarkdown content={content} />
);

/** Opens the Product Spec window from any nested card or project row. */
export const OpenProductSpecContext = createContext<((projectId?: string) => void) | null>(null);

export function pendingSpecEntryIds(inbox: ExecutionInboxDto | null | undefined): string[] {
  return (inbox?.entries ?? [])
    .filter((e) => Boolean((e.metadata as Record<string, unknown> | undefined)?.product_spec_change))
    .map((e) => e.id)
    .sort();
}

interface ProductSpecModalProps {
  /** `null` keeps the window closed. */
  projectId: string | null;
  projects: ProjectOverviewDto[];
  refreshKey: string;
  onSelectProject: (projectId: string) => void;
  onClose: () => void;
}

export const ProductSpecModal: React.FC<ProductSpecModalProps> = ({
  projectId,
  projects,
  refreshKey,
  onSelectProject,
  onClose,
}) => {
  const open = projectId !== null;

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  if (!open) return null;
  const activeId = projectId || projects[0]?.project_id || "";

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card modal-xl"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
        aria-label="Product Spec"
      >
        <div className="modal-head">
          <h2 className="modal-title">Product Spec</h2>
          <div className="modal-head-actions">
            <select
              className="mini-select"
              aria-label="Project"
              value={activeId}
              onChange={(e) => onSelectProject(e.target.value)}
            >
              {activeId && !projects.some((p) => p.project_id === activeId) && (
                <option value={activeId}>{activeId}</option>
              )}
              {projects.map((p) => (
                <option key={p.project_id} value={p.project_id}>
                  {p.name}
                </option>
              ))}
            </select>
            <button type="button" className="icon-btn" onClick={onClose} aria-label="Close Product Spec">
              <XIcon size={16} />
            </button>
          </div>
        </div>
        <div className="modal-body">
          {activeId ? (
            <ProductSpecWorkspace
              projectId={activeId}
              api={desktopProductSpecApi}
              renderMarkdown={renderSpecMarkdown}
              refreshKey={refreshKey}
            />
          ) : (
            <p className="modal-subtitle">Add a project to start its Product Spec.</p>
          )}
        </div>
      </div>
    </div>
  );
};
