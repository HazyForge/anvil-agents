import React, { useCallback, useEffect, useMemo, useState } from "react";
import { bridgeApi } from "./client";
import { ContextBreakdownCard } from "./BuildingDebuggerPanel";
import { InlineCodeText } from "./InlineCodeText";
import type {
  ContextCompositionReportDto,
  ProjectSnapshot,
  SystemPromptCatalogDto,
} from "./types";

interface ContextTransparencyViewProps {
  projects: ProjectSnapshot[];
  workbenchEpoch: number;
  contextsEditorNode?: React.ReactNode;
  mode: ContextViewMode;
  onModeChange: (mode: ContextViewMode) => void;
  productSpecNode?: React.ReactNode;
  pendingSpecChanges?: number;
}

export type ContextViewMode = "transparency" | "catalog" | "manage" | "product_spec";

const ROLES = [
  { id: "project_manager", label: "Project Manager (Floor Agent)" },
  { id: "readonly_pm", label: "Read-Only PM Side-Thread" },
  { id: "builder", label: "Coding Builder (stack-contract.md)" },
  { id: "builder_master", label: "Coding Builder · Master/Subordinate (anvil-drive)" },
  { id: "specialist", label: "Shared Agent Hall · Specialist Agent" },
  { id: "human_trier", label: "Human Trier (Black-Box QA)" },
  { id: "artifact_producer", label: "Artifact Producer (Videographer)" },
  { id: "system_ops", label: "System Ops & Cluster Gate" },
  { id: "browser_ops", label: "System Ops · Browser / CUA Sub-Agent" },
  { id: "categorizer", label: "Categorizer / Cutter (Belt)" },
  { id: "discovery", label: "Project Discovery Sub-Harness" },
  { id: "general_q", label: "General Q&A Responder" },
  { id: "project_question", label: "Project Non-Mutating Q&A" },
  { id: "lookback", label: "Unsure / Lookback Clarifier" },
  { id: "goal_director", label: "Goal Director" },
  { id: "quota_strategist", label: "Quota Strategist" },
  { id: "inbox_steward", label: "Inbox Steward AI" },
  { id: "outbound_composer", label: "Outbound Chat Composer" },
];

const CATEGORY_LABELS: Record<string, string> = {
  all: "All Prompts",
  core_system_prompt: "Core System Prompts",
  sub_agent_prompt: "Sub-Agent Prompts",
  harness_contract: "Harness Contracts",
  process_context: "Built-in Process Contexts",
  agent_profile_prompt: "Agent Hall Profiles",
};

export const ContextTransparencyView: React.FC<ContextTransparencyViewProps> = ({
  projects,
  workbenchEpoch,
  contextsEditorNode,
  mode,
  onModeChange: setMode,
  productSpecNode,
  pendingSpecChanges = 0,
}) => {
  const [projectId, setProjectId] = useState<string>(projects[0]?.project.id ?? "");
  const [role, setRole] = useState<string>("project_manager");
  const [harness, setHarness] = useState<string>("pi");
  const [report, setReport] = useState<ContextCompositionReportDto | null>(null);
  const [catalog, setCatalog] = useState<SystemPromptCatalogDto | null>(null);
  const [catalogQuery, setCatalogQuery] = useState("");
  const [catalogCategory, setCatalogCategory] = useState<string>("all");
  const [expandedPromptIds, setExpandedPromptIds] = useState<Record<string, boolean>>({});
  const [copiedPromptId, setCopiedPromptId] = useState<string | null>(null);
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
        harness:
          role === "builder"
            ? harness
            : role === "builder_master"
              ? "master"
              : null,
      });
      setReport(res.report);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [projectId, role, harness]);

  const loadCatalog = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await bridgeApi.listSystemPrompts();
      setCatalog(res.catalog);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (mode === "transparency") {
      void loadReport();
    } else if (mode === "catalog") {
      void loadCatalog();
    }
  }, [loadReport, loadCatalog, mode, workbenchEpoch]);

  const filteredEntries = useMemo(() => {
    const entries = catalog?.entries ?? [];
    const q = catalogQuery.trim().toLowerCase();
    return entries.filter((e) => {
      if (catalogCategory !== "all" && e.category !== catalogCategory) return false;
      if (!q) return true;
      return (
        e.title.toLowerCase().includes(q) ||
        e.building_label.toLowerCase().includes(q) ||
        e.source_crate.toLowerCase().includes(q) ||
        e.source_file.toLowerCase().includes(q) ||
        e.source_symbol.toLowerCase().includes(q) ||
        e.summary.toLowerCase().includes(q) ||
        e.prompt_text.toLowerCase().includes(q)
      );
    });
  }, [catalog, catalogQuery, catalogCategory]);

  return (
    <div className="wb-fullscreen-view">
      <header className="wb-view-header">
        <div>
          <h2>Context Composition &amp; System Prompts</h2>
          <p className="wb-muted">
            Zero hidden prompts: inspect every piece of context (hover for exact source &amp;
            channel) and read every verbatim system prompt across the entire application.
          </p>
        </div>
        <div className="wb-subtabs inline">
          <button
            type="button"
            className={mode === "transparency" ? "active" : ""}
            onClick={() => setMode("transparency")}
          >
            Building Context Inspector
          </button>
          <button
            type="button"
            className={mode === "catalog" ? "active" : ""}
            onClick={() => setMode("catalog")}
          >
            All System Prompts{catalog ? ` (${catalog.total_prompts})` : ""}
          </button>
          <button
            type="button"
            className={mode === "manage" ? "active" : ""}
            onClick={() => setMode("manage")}
          >
            Composable Contexts &amp; Policies
          </button>
          <button
            type="button"
            className={mode === "product_spec" ? "active" : ""}
            onClick={() => setMode("product_spec")}
          >
            Product Spec{pendingSpecChanges > 0 ? ` (${pendingSpecChanges} to review)` : ""}
          </button>
        </div>
      </header>

      {mode === "product_spec" ? (
        <div className="wb-view-scroll">{productSpecNode}</div>
      ) : mode === "transparency" ? (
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
                <span>AI Building / Role</span>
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
      ) : mode === "catalog" ? (
        <div className="wb-view-scroll">
          <div className="wb-controls-card">
            <div className="wb-form-row" style={{ alignItems: "flex-end" }}>
              <label className="wb-field" style={{ flex: 2 }}>
                <span>Search prompts, buildings, crates, or text</span>
                <input
                  type="text"
                  className="wb-input"
                  value={catalogQuery}
                  onChange={(e) => setCatalogQuery(e.target.value)}
                  placeholder="Filter by role, file path, symbol, or prompt text…"
                />
              </label>
              <label className="wb-field">
                <span>Category</span>
                <select
                  className="wb-select"
                  value={catalogCategory}
                  onChange={(e) => setCatalogCategory(e.target.value)}
                >
                  {Object.entries(CATEGORY_LABELS).map(([k, label]) => (
                    <option key={k} value={k}>
                      {label}
                    </option>
                  ))}
                </select>
              </label>
              <button
                type="button"
                className="btn-primary-sm"
                onClick={() => void loadCatalog()}
                disabled={loading}
              >
                {loading ? "Refreshing…" : "↻ Refresh"}
              </button>
            </div>
            {catalog && (
              <div className="wb-muted" style={{ marginTop: 8, fontSize: 12 }}>
                Showing <strong>{filteredEntries.length}</strong> of{" "}
                <strong>{catalog.total_prompts}</strong> registered system prompts &amp; contracts (
                {catalog.total_chars.toLocaleString()} total chars · ~
                {catalog.total_estimated_tokens.toLocaleString()} est. tokens). Sourced verbatim
                directly from runtime Rust constants and live DB profiles.
              </div>
            )}
          </div>

          {error && <div className="wb-alert-error">{error}</div>}

          <div className="wb-prompt-catalog-list">
            {filteredEntries.map((entry) => {
              const isExpanded = Boolean(expandedPromptIds[entry.id]);
              return (
                <div key={entry.id} className="wb-prompt-catalog-card">
                  <div className="wb-prompt-catalog-head">
                    <div>
                      <div className="wb-prompt-catalog-badges">
                        <span className="wb-origin-pill catalog">{entry.building_label}</span>
                        <span className="wb-pill-muted">
                          {CATEGORY_LABELS[entry.category] ?? entry.category}
                        </span>
                        <span className="wb-mono-xs">
                          {entry.chars.toLocaleString()} ch · ~
                          {entry.estimated_tokens.toLocaleString()} tok
                        </span>
                      </div>
                      <h3 className="wb-prompt-catalog-title">{entry.title}</h3>
                      <div className="wb-muted" style={{ fontSize: 12 }}>
                        <InlineCodeText text={entry.summary} />
                      </div>
                    </div>
                    <div className="wb-prompt-catalog-actions">
                      <button
                        type="button"
                        className="btn-ghost-xs"
                        onClick={() => {
                          setRole(entry.role_id);
                          setMode("transparency");
                        }}
                        title={`Inspect full composed context for ${entry.building_label}`}
                      >
                        Inspect Building →
                      </button>
                      <button
                        type="button"
                        className="btn-ghost-xs"
                        onClick={() => {
                          void navigator.clipboard?.writeText(entry.prompt_text);
                          setCopiedPromptId(entry.id);
                          window.setTimeout(
                            () =>
                              setCopiedPromptId((cur) => (cur === entry.id ? null : cur)),
                            1500
                          );
                        }}
                      >
                        {copiedPromptId === entry.id ? "Copied ✓" : "Copy"}
                      </button>
                      <button
                        type="button"
                        className="btn-primary-sm"
                        onClick={() =>
                          setExpandedPromptIds((prev) => ({
                            ...prev,
                            [entry.id]: !prev[entry.id],
                          }))
                        }
                      >
                        {isExpanded ? "Collapse" : "View Full Prompt"}
                      </button>
                    </div>
                  </div>
                  <div className="wb-context-provenance-row">
                    <span>
                      <strong>Source:</strong>{" "}
                      <code>
                        {entry.source_file} :: {entry.source_symbol}
                      </code>
                    </span>
                    <span>
                      <strong>Crate:</strong> <code>{entry.source_crate}</code>
                    </span>
                    <span>
                      <strong>Channel:</strong> <code>{entry.injection_channel}</code>
                    </span>
                  </div>
                  <pre className={isExpanded ? "wb-code-block" : "wb-code-preview"}>
                    {isExpanded
                      ? entry.prompt_text
                      : entry.prompt_text.slice(0, 340) +
                        (entry.prompt_text.length > 340 ? "…" : "")}
                  </pre>
                </div>
              );
            })}
          </div>
        </div>
      ) : (
        <div className="wb-view-scroll">{contextsEditorNode}</div>
      )}
    </div>
  );
};
