import React, { useEffect } from "react";
import { ProductSpecWorkspace, type ProductSpecApi } from "@anvil/ui";
import { ChatMarkdown } from "./ChatMarkdown";
import { bridgeApi } from "./client";
import type { ProjectSnapshot } from "./types";

/** Studio `/api` transport for the shared Product Spec widgets. */
export const studioProductSpecApi: ProductSpecApi = {
  get: bridgeApi.getProjectProductSpec,
  save: bridgeApi.updateProjectProductSpec,
  stage: bridgeApi.stageProjectProductSpecChanges,
  resolve: bridgeApi.resolveProjectProductSpecChange,
};

export const renderSpecMarkdown = (content: string): React.ReactNode => (
  <ChatMarkdown content={content} />
);

interface ProductSpecPanelProps {
  projects: ProjectSnapshot[];
  projectId: string;
  onSelectProject: (projectId: string) => void;
  refreshKey: string;
  onInboxChanged: () => void;
  onPromptResolved: (prompt: unknown) => void;
}

export const ProductSpecPanel: React.FC<ProductSpecPanelProps> = ({
  projects,
  projectId,
  onSelectProject,
  refreshKey,
  onInboxChanged,
  onPromptResolved,
}) => {
  const activeId = projects.some((p) => p.project.id === projectId)
    ? projectId
    : projects[0]?.project.id ?? "";

  useEffect(() => {
    if (activeId && activeId !== projectId) onSelectProject(activeId);
  }, [activeId, projectId, onSelectProject]);

  if (!activeId) {
    return <p className="wb-muted">Add a project to start its Product Spec.</p>;
  }

  return (
    <div className="wb-controls-card">
      <div className="wb-form-row" style={{ marginBottom: 14, maxWidth: 420 }}>
        <label className="wb-field">
          <span>Project</span>
          <select
            className="wb-select"
            value={activeId}
            onChange={(e) => onSelectProject(e.target.value)}
          >
            {projects.map((p) => (
              <option key={p.project.id} value={p.project.id}>
                {p.project.name} ({p.project.id})
              </option>
            ))}
          </select>
        </label>
      </div>
      <ProductSpecWorkspace
        projectId={activeId}
        api={studioProductSpecApi}
        renderMarkdown={renderSpecMarkdown}
        refreshKey={refreshKey}
        onStaged={onInboxChanged}
        onChangeResolved={(result) => {
          onPromptResolved(result.prompt);
          onInboxChanged();
        }}
      />
    </div>
  );
};
