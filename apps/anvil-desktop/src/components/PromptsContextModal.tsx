import React, { useCallback, useEffect, useMemo, useState } from "react";
import { desktopApi } from "../ipc";
import type {
  ContextCompositionReportDto,
  ContextSelectionItemDto,
  ProjectOverviewDto,
  SystemPromptCatalogDto,
} from "../types";

interface PromptsContextModalProps {
  open: boolean;
  projects: ProjectOverviewDto[];
  onClose: () => void;
}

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

function originBadge(item: ContextSelectionItemDto): { tag: string; label: string; color: string } {
  const k = (item.origin_kind ?? "").toLowerCase();
  if (k === "built_in_prompt") return { tag: "SYS", label: item.origin_label || "Built-in Crate Prompt", color: "#6366f1" };
  if (k === "sub_agent_prompt") return { tag: "SUB", label: item.origin_label || "Sub-Agent Prompt", color: "#8b5cf6" };
  if (k === "harness_contract") return { tag: "CTR", label: item.origin_label || "Harness Contract", color: "#a855f7" };
  if (k === "composable_context") return { tag: "LAW", label: item.origin_label || "Laws & Contexts Hub", color: "#f59e0b" };
  if (k === "process_context") return { tag: "PRC", label: item.origin_label || "Process Context", color: "#14b8a6" };
  if (k === "agent_profile") return { tag: "AGT", label: item.origin_label || "Agent Hall Profile", color: "#ec4899" };
  if (k === "repo_file") return { tag: "REPO", label: item.origin_label || "Repository Root", color: "#f97316" };
  if (k === "project_kb" || item.category === "kb") return { tag: "KB", label: item.origin_label || "Project KB", color: "#0ea5e9" };
  if (k === "skill" || item.category === "skills") return { tag: "SKL", label: item.origin_label || "Skill", color: "#10b981" };
  if (k === "conversation_tail" || item.category === "conversations") return { tag: "CHAT", label: item.origin_label || "Chat Tail", color: "#f43f5e" };
  if (k === "cluster_state") return { tag: "LIVE", label: item.origin_label || "Live Telemetry", color: "#06b6d4" };
  return { tag: "STK", label: item.origin_label || item.source || "Context", color: "#64748b" };
}

export const PromptsContextModal: React.FC<PromptsContextModalProps> = ({
  open,
  projects,
  onClose,
}) => {
  const [tab, setTab] = useState<"building" | "catalog">("building");
  const [projectId, setProjectId] = useState<string>(projects[0]?.project_id ?? "");
  const [role, setRole] = useState<string>("project_manager");
  const [harness, setHarness] = useState<string>("pi");
  const [report, setReport] = useState<ContextCompositionReportDto | null>(null);
  const [catalog, setCatalog] = useState<SystemPromptCatalogDto | null>(null);
  const [hoveredPiece, setHoveredPiece] = useState<ContextSelectionItemDto | null>(null);
  const [lockedPiece, setLockedPiece] = useState<ContextSelectionItemDto | null>(null);
  const [query, setQuery] = useState("");
  const [catFilter, setCatFilter] = useState("all");
  const [expandedIds, setExpandedIds] = useState<Record<string, boolean>>({});
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!projectId && projects.length > 0) {
      setProjectId(projects[0].project_id);
    }
  }, [projects, projectId]);

  const loadBuildingReport = useCallback(async () => {
    setLoading(true);
    setError(null);
    setHoveredPiece(null);
    setLockedPiece(null);
    try {
      const res = await desktopApi.inspectContextComposition({
        projectId: projectId || null,
        targetRole: role,
        harness:
          role === "builder" ? harness : role === "builder_master" ? "master" : null,
      });
      setReport(res);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, [projectId, role, harness]);

  const loadCatalog = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await desktopApi.listSystemPrompts();
      setCatalog(res);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!open) return;
    if (tab === "building") {
      void loadBuildingReport();
    } else {
      void loadCatalog();
    }
  }, [open, tab, loadBuildingReport, loadCatalog]);

  const allPieces = useMemo<ContextSelectionItemDto[]>(() => {
    if (!report) return [];
    return [
      ...(report.active_instructions ?? []),
      ...(report.included_kb_docs ?? []),
      ...(report.selected_skills ?? []),
      ...(report.project_history ?? []),
      ...(report.relevant_conversations ?? []),
    ];
  }, [report]);

  const activePiece = hoveredPiece ?? lockedPiece;

  const filteredCatalog = useMemo(() => {
    const entries = catalog?.entries ?? [];
    const q = query.trim().toLowerCase();
    return entries.filter((e) => {
      if (catFilter !== "all" && e.category !== catFilter) return false;
      if (!q) return true;
      return (
        e.title.toLowerCase().includes(q) ||
        e.building_label.toLowerCase().includes(q) ||
        e.source_file.toLowerCase().includes(q) ||
        e.source_symbol.toLowerCase().includes(q) ||
        e.prompt_text.toLowerCase().includes(q)
      );
    });
  }, [catalog, query, catFilter]);

  if (!open) return null;

  const copy = (id: string, text: string) => {
    void navigator.clipboard?.writeText(text);
    setCopiedId(id);
    window.setTimeout(() => setCopiedId((cur) => (cur === id ? null : cur)), 1500);
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card modal-wide"
        style={{ maxWidth: 960, maxHeight: "88vh", display: "flex", flexDirection: "column" }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-header">
          <div>
            <h3>Prompts &amp; Context Provenance</h3>
            <p className="modal-sub">
              Zero hidden prompts — hover any context piece on any LLM building to see its exact
              origin, channel, and full verbatim text.
            </p>
          </div>
          <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
            <button
              type="button"
              className={tab === "building" ? "btn-primary-sm" : "btn-ghost-sm"}
              onClick={() => setTab("building")}
            >
              Building Context
            </button>
            <button
              type="button"
              className={tab === "catalog" ? "btn-primary-sm" : "btn-ghost-sm"}
              onClick={() => setTab("catalog")}
            >
              All System Prompts{catalog ? ` (${catalog.total_prompts})` : ""}
            </button>
            <button type="button" className="icon-btn" onClick={onClose} aria-label="Close">
              ×
            </button>
          </div>
        </div>

        <div className="modal-body" style={{ overflowY: "auto", flex: 1, display: "flex", flexDirection: "column", gap: 12 }}>
          {error && (
            <div className="telemetry-card" style={{ borderColor: "#ef4444", color: "#fca5a5" }}>
              {error}
            </div>
          )}

          {tab === "building" ? (
            <>
              <div style={{ display: "flex", flexWrap: "wrap", gap: 8, alignItems: "flex-end" }}>
                <label style={{ fontSize: 11.5, flex: "1 1 200px" }}>
                  Project
                  <select
                    className="field-input"
                    value={projectId}
                    onChange={(e) => setProjectId(e.target.value)}
                  >
                    <option value="">Global / No specific project</option>
                    {projects.map((p) => (
                      <option key={p.project_id} value={p.project_id}>
                        {p.name} ({p.project_id})
                      </option>
                    ))}
                  </select>
                </label>
                <label style={{ fontSize: 11.5, flex: "1 1 240px" }}>
                  AI Building / Role
                  <select
                    className="field-input"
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
                  <label style={{ fontSize: 11.5, width: 140 }}>
                    Harness
                    <select
                      className="field-input"
                      value={harness}
                      onChange={(e) => setHarness(e.target.value)}
                    >
                      <option value="pi">pi</option>
                      <option value="codex">codex</option>
                      <option value="claude">claude</option>
                      <option value="agy">agy</option>
                      <option value="master">master</option>
                    </select>
                  </label>
                )}
                <button
                  type="button"
                  className="btn-primary-sm"
                  onClick={() => void loadBuildingReport()}
                  disabled={loading}
                >
                  {loading ? "Inspecting…" : "↻ Refresh"}
                </button>
              </div>

              {report && (
                <>
                  <div className="telemetry-card">
                    <div className="telemetry-head" style={{ marginBottom: 8 }}>
                      <div>
                        <div className="telemetry-title">
                          Context Pieces ({allPieces.length}) — hover to see source, click to lock
                        </div>
                        <div className="telemetry-sub">
                          Role: {report.target_role} · Policy: {report.context_policy} · Est:{" "}
                          {report.token_breakdown.total_estimated_tokens.toLocaleString()} tok
                        </div>
                      </div>
                    </div>
                    <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                      {allPieces.map((piece) => {
                        const b = originBadge(piece);
                        const isActive = activePiece?.id === piece.id;
                        const isLocked = lockedPiece?.id === piece.id;
                        return (
                          <button
                            key={piece.id}
                            type="button"
                            className="btn-ghost-sm"
                            style={{
                              borderColor: isActive ? b.color : undefined,
                              background: isActive ? "rgba(99,102,241,0.16)" : undefined,
                              display: "inline-flex",
                              alignItems: "center",
                              gap: 5,
                              padding: "4px 8px",
                              fontSize: 11.5,
                            }}
                            onMouseEnter={() => setHoveredPiece(piece)}
                            onMouseLeave={() =>
                              setHoveredPiece((cur) => (cur?.id === piece.id ? null : cur))
                            }
                            onClick={() =>
                              setLockedPiece((cur) => (cur?.id === piece.id ? null : piece))
                            }
                            title={`From: ${b.label} (${piece.origin_location || piece.source})`}
                          >
                            <span
                              style={{
                                background: b.color,
                                color: "#fff",
                                fontSize: 9,
                                fontWeight: 800,
                                padding: "1px 4px",
                                borderRadius: 4,
                              }}
                            >
                              {b.tag}
                            </span>
                            <span style={{ maxWidth: 240, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                              {piece.title}
                            </span>
                            {isLocked && <span>📌</span>}
                          </button>
                        );
                      })}
                    </div>

                    {activePiece && (() => {
                      const b = originBadge(activePiece);
                      const verbatim = activePiece.full_content ?? activePiece.preview ?? "";
                      return (
                        <div
                          style={{
                            marginTop: 10,
                            padding: 10,
                            borderRadius: 8,
                            border: "1px solid rgba(148,163,184,0.3)",
                            borderLeft: `4px solid ${b.color}`,
                            background: "rgba(15,23,42,0.55)",
                            display: "flex",
                            flexDirection: "column",
                            gap: 6,
                          }}
                        >
                          <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                            <span
                              style={{
                                background: b.color,
                                color: "#fff",
                                fontSize: 10,
                                fontWeight: 700,
                                padding: "2px 6px",
                                borderRadius: 4,
                              }}
                            >
                              {b.label}
                            </span>
                            <strong>{activePiece.title}</strong>
                            <span className="mono-chip" style={{ marginLeft: "auto" }}>
                              {activePiece.chars.toLocaleString()} ch · ~
                              {activePiece.estimated_tokens.toLocaleString()} tok
                            </span>
                            {verbatim && (
                              <button
                                type="button"
                                className="btn-ghost-sm"
                                onClick={() => copy(activePiece.id, verbatim)}
                              >
                                {copiedId === activePiece.id ? "Copied ✓" : "Copy"}
                              </button>
                            )}
                          </div>
                          <div style={{ fontSize: 11.5, opacity: 0.9, display: "flex", flexDirection: "column", gap: 2 }}>
                            <div>
                              <strong>Where from:</strong>{" "}
                              <code>{activePiece.origin_location || activePiece.source}</code>
                            </div>
                            {activePiece.injection_channel && (
                              <div>
                                <strong>Injected via:</strong>{" "}
                                <code>{activePiece.injection_channel}</code>
                              </div>
                            )}
                            <div>
                              <strong>Why included:</strong> {activePiece.selection_reason}
                            </div>
                          </div>
                          {verbatim && (
                            <pre
                              style={{
                                margin: 0,
                                padding: 10,
                                borderRadius: 6,
                                background: "#090d16",
                                color: "#e2e8f0",
                                fontSize: 11,
                                lineHeight: 1.45,
                                whiteSpace: "pre-wrap",
                                wordBreak: "break-word",
                                maxHeight: 280,
                                overflowY: "auto",
                              }}
                            >
                              {verbatim}
                            </pre>
                          )}
                        </div>
                      );
                    })()}
                  </div>

                  {allPieces.map((item) => {
                    const b = originBadge(item);
                    const full = item.full_content ?? item.preview ?? "";
                    const isExp = Boolean(expandedIds[item.id]);
                    return (
                      <div key={item.id} className="telemetry-card">
                        <div className="telemetry-head">
                          <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                            <span
                              style={{
                                background: b.color,
                                color: "#fff",
                                fontSize: 9.5,
                                fontWeight: 700,
                                padding: "1px 6px",
                                borderRadius: 4,
                              }}
                            >
                              {b.label}
                            </span>
                            <div className="telemetry-title">{item.title}</div>
                          </div>
                          <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                            <span className="mono-chip">
                              {item.chars.toLocaleString()} ch · ~{item.estimated_tokens} tok
                            </span>
                            {full && (
                              <>
                                <button
                                  type="button"
                                  className="btn-ghost-sm"
                                  onClick={() => copy(`row:${item.id}`, full)}
                                >
                                  {copiedId === `row:${item.id}` ? "Copied ✓" : "Copy"}
                                </button>
                                <button
                                  type="button"
                                  className="btn-ghost-sm"
                                  onClick={() =>
                                    setExpandedIds((p) => ({ ...p, [item.id]: !p[item.id] }))
                                  }
                                >
                                  {isExp ? "Collapse" : "Full Text"}
                                </button>
                              </>
                            )}
                          </div>
                        </div>
                        <div className="telemetry-sub" style={{ marginTop: 4 }}>
                          From: <code>{item.origin_location || item.source}</code>
                          {item.injection_channel ? (
                            <>
                              {" · "}Via: <code>{item.injection_channel}</code>
                            </>
                          ) : null}
                        </div>
                        <div style={{ fontSize: 11.5, opacity: 0.82, marginTop: 3 }}>
                          Why: {item.selection_reason}
                        </div>
                        {full && (
                          <pre
                            style={{
                              marginTop: 6,
                              marginBottom: 0,
                              padding: 8,
                              borderRadius: 6,
                              background: "#090d16",
                              color: "#e2e8f0",
                              fontSize: 11,
                              lineHeight: 1.45,
                              whiteSpace: "pre-wrap",
                              wordBreak: "break-word",
                              maxHeight: isExp ? 420 : 100,
                              overflowY: "auto",
                            }}
                          >
                            {isExp ? full : item.preview ?? full}
                          </pre>
                        )}
                      </div>
                    );
                  })}
                </>
              )}
            </>
          ) : (
            <>
              <div style={{ display: "flex", flexWrap: "wrap", gap: 8, alignItems: "flex-end" }}>
                <label style={{ fontSize: 11.5, flex: "2 1 240px" }}>
                  Search all system prompts
                  <input
                    className="field-input"
                    type="text"
                    value={query}
                    onChange={(e) => setQuery(e.target.value)}
                    placeholder="Filter by building, file, Rust symbol, or text…"
                  />
                </label>
                <label style={{ fontSize: 11.5, flex: "1 1 180px" }}>
                  Category
                  <select
                    className="field-input"
                    value={catFilter}
                    onChange={(e) => setCatFilter(e.target.value)}
                  >
                    {Object.entries(CATEGORY_LABELS).map(([k, lbl]) => (
                      <option key={k} value={k}>
                        {lbl}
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
                  {loading ? "Loading…" : "↻ Refresh"}
                </button>
              </div>
              {catalog && (
                <div style={{ fontSize: 11.5, opacity: 0.8 }}>
                  Showing <strong>{filteredCatalog.length}</strong> of{" "}
                  <strong>{catalog.total_prompts}</strong> verbatim system prompts &amp; contracts (
                  {catalog.total_chars.toLocaleString()} chars · ~
                  {catalog.total_estimated_tokens.toLocaleString()} tok).
                </div>
              )}
              {filteredCatalog.map((entry) => {
                const isExp = Boolean(expandedIds[`cat:${entry.id}`]);
                return (
                  <div key={entry.id} className="telemetry-card">
                    <div className="telemetry-head">
                      <div>
                        <div className="telemetry-title">{entry.title}</div>
                        <div className="telemetry-sub">
                          {entry.building_label} · {CATEGORY_LABELS[entry.category] ?? entry.category}
                        </div>
                      </div>
                      <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
                        <span className="mono-chip">
                          {entry.chars.toLocaleString()} ch · ~{entry.estimated_tokens} tok
                        </span>
                        <button
                          type="button"
                          className="btn-ghost-sm"
                          onClick={() => {
                            setRole(entry.role_id);
                            setTab("building");
                          }}
                        >
                          Inspect Building →
                        </button>
                        <button
                          type="button"
                          className="btn-ghost-sm"
                          onClick={() => copy(`cat:${entry.id}`, entry.prompt_text)}
                        >
                          {copiedId === `cat:${entry.id}` ? "Copied ✓" : "Copy"}
                        </button>
                        <button
                          type="button"
                          className="btn-primary-sm"
                          onClick={() =>
                            setExpandedIds((p) => ({
                              ...p,
                              [`cat:${entry.id}`]: !p[`cat:${entry.id}`],
                            }))
                          }
                        >
                          {isExp ? "Collapse" : "Full Prompt"}
                        </button>
                      </div>
                    </div>
                    <div style={{ fontSize: 11.5, opacity: 0.85, marginTop: 4 }}>
                      <strong>Source:</strong>{" "}
                      <code>
                        {entry.source_file} :: {entry.source_symbol}
                      </code>{" "}
                      · <strong>Channel:</strong> <code>{entry.injection_channel}</code>
                    </div>
                    <pre
                      style={{
                        marginTop: 6,
                        marginBottom: 0,
                        padding: 8,
                        borderRadius: 6,
                        background: "#090d16",
                        color: "#e2e8f0",
                        fontSize: 11,
                        lineHeight: 1.45,
                        whiteSpace: "pre-wrap",
                        wordBreak: "break-word",
                        maxHeight: isExp ? 440 : 100,
                        overflowY: "auto",
                      }}
                    >
                      {isExp
                        ? entry.prompt_text
                        : entry.prompt_text.slice(0, 320) +
                          (entry.prompt_text.length > 320 ? "…" : "")}
                    </pre>
                  </div>
                );
              })}
            </>
          )}
        </div>
      </div>
    </div>
  );
};
