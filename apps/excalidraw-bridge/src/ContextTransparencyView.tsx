import React, { useCallback, useEffect, useState } from "react";
import { bridgeApi } from "./client";
import { ContextBreakdownCard } from "./BuildingDebuggerPanel";
import type { ContextCompositionReportDto, ProjectSnapshot } from "./types";

interface ContextTransparencyViewProps {
  projects: ProjectSnapshot[];
  workbenchEpoch: number;
  contextsEditorNode?: React.ReactNode;
}

const ROLES = [
  { id: "project_manager", label: "Project Manager" },
  { id: "builder", label: "Coding Builder" },
  { id: "specialist", label: "Specialist Agent" },
  { id: "system_ops", label: "System Ops" },
  { id: "readonly_pm", label: "Read-Only PM" },
  { id: "human_trier", label: "Human Trier" },
  { id: "artifact_producer", label: "Artifact Producer (Videographer)" },
  { id: "categorizer", label: "Categorizer / Cutter" },
  { id: "general_q", label: "General Q&A Responder" },
  { id: "lookback", label: "Unsure / Lookback Responder" },
  { id: "goal_director", label: "Goal Director" },
  { id: "quota_strategist", label: "Quota Strategist" },
  { id: "outbound_composer", label: "Outbound Chat Composer" },
];

export const ContextTransparencyView: React.FC<ContextTransparencyViewProps> = ({
  projects,
  workbenchEpoch,
  contextsEditorNode,
}) => {
  const [mode, setMode] = useState<"transparency" | "manage">("transparency");
  const [projectId, setProjectId] = useState<string>(projects[0]?.project.id ?? "");
  const [role, setRole] = useState<string>("project_manager");
  const [harness, setHarness] = useState<string>("pi");
  const [report, setReport] = useState<ContextCompositionReportDto | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!projectId && projects.length > 0) {
      setProjectId(projects[0].project.id);
    }
  }, [projects, projectId]);

  const loadReport = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await bridgeApi.inspectContextComposition({
        project_id: projectId || null,
        target_role: role,
        harness: role === "builder" ? harness : null,
      });
      setReport(res.report);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [projectId, role, harness]);

  useEffect(() => {
    if (mode === "transparency") {
      void loadReport();
    }
  }, [loadReport, mode, workbenchEpoch]);

  return (
    <div className="wb-fullscreen-view">
      <header className="wb-view-header">
        <div>
          <h2>Context Composition &amp; Instructions</h2>
          <p className="wb-muted">
            Inspect exactly what every AI component knows before execution — included KB docs,
            history, skills, instructions, conversations, excluded items, and token budgets.
          </p>
        </div>
        <div className="wb-subtabs inline">
          <button
            type="button"
            className={mode === "transparency" ? "active" : ""}
            onClick={() => setMode("transparency")}
          >
            Pre-Execution Inspector
          </button>
          <button
            type="button"
            className={mode === "manage" ? "active" : ""}
            onClick={() => setMode("manage")}
          >
            Composable Contexts &amp; Policies
          </button>
        </div>
      </header>

      {mode === "transparency" ? (
        <div className="wb-view-scroll">
          <div className="wb-controls-card">
            <div className="wb-form-row">
              <label className="wb-field">
                <span>Project</span>
                <select
                  className="wb-select"
                  value={projectId}
                  onChange={(e) => setProjectId(e.target.value)}
                >
                  <option value="">Global / No specific project</option>
                  {projects.map((p) => (
                    <option key={p.project.id} value={p.project.id}>
                      {p.project.name} ({p.project.id})
                    </option>
                  ))}
                </select>
              </label>

              <label className="wb-field">
                <span>AI Component Role</span>
                <select
                  className="wb-select"
                  value={role}
                  onChange={(e) => setRole(e.target.value)}
                >
                  {ROLES.map((r) => (
                    <option key={r.id} value={r.id}>
                      {r.label}
                    </option>
                  ))}
                </select>
              </label>

              {role === "builder" && (
                <label className="wb-field">
                  <span>Harness</span>
                  <select
                    className="wb-select"
                    value={harness}
                    onChange={(e) => setHarness(e.target.value)}
                  >
                    <option value="pi">pi</option>
                    <option value="codex">codex</option>
                    <option value="claude">claude</option>
                    <option value="agy">agy</option>
                    <option value="master">master (paired driver)</option>
                  </select>
                </label>
              )}

              <button
                type="button"
                className="btn-primary-sm"
                style={{ alignSelf: "flex-end" }}
                onClick={() => void loadReport()}
                disabled={loading}
              >
                {loading ? "Inspecting…" : "↻ Inspect Composition"}
              </button>
            </div>
          </div>

          {error && <div className="wb-alert-error">{error}</div>}
          {report ? (
            <ContextBreakdownCard report={report} />
          ) : (
            <div className="wb-empty-card">Loading context composition…</div>
          )}
        </div>
      ) : (
        <div className="wb-view-scroll">{contextsEditorNode}</div>
      )}
    </div>
  );
};
