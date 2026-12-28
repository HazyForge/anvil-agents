import React, { useCallback, useEffect, useMemo, useState } from "react";
import { bridgeApi } from "./client";
import { InlineCodeText } from "./InlineCodeText";
import { formatCompactTokens } from "./studioPolish";
import {
  flattenContextPieces,
  getContextOriginStyle,
  isSystemPromptPiece,
} from "./contextProvenance";
import type {
  BuildingDebugSnapshotDto,
  ContextCompositionReportDto,
  ContextSelectionItemDto,
  ExecutionSpanDto,
  InspectInfo,
  InterventionActionDto,
  InterventionRecordDto,
  MachineCapacityDto,
} from "./types";

export type DebuggerSubTab = "debug" | "context" | "intervene";

interface BuildingOption {
  id: string;
  label: string;
}

interface BuildingDebuggerPanelProps {
  buildingId: string;
  initialTab?: DebuggerSubTab;
  inspectHint?: InspectInfo | null;
  availableBuildings: BuildingOption[];
  clusterMachines: MachineCapacityDto[];
  workbenchEpoch: number;
  onSelectBuilding: (buildingId: string) => void;
  onFocusIsoNode?: (nodeId: string) => void;
  onOpenWorkItem?: (projectId: string, workItemId: string) => void;
  onTraceMessage?: (messageId: string) => void;
  onNotify?: (msg: string, isError?: boolean) => void;
  onDetach?: () => void;
  isDetached?: boolean;
}

function fmtDuration(ms: number): string {
  if (!ms || ms < 1000) return `${ms || 0}ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`;
  return `${Math.floor(ms / 60_000)}m ${Math.round((ms % 60_000) / 1000)}s`;
}

function fmtTokens(n: number): string {
  return formatCompactTokens(n, 2);
}

function fmtTime(iso?: string | null): string {
  if (!iso) return "—";
  try {
    return new Date(iso).toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
  } catch {
    return iso;
  }
}

export const ContextBreakdownCard: React.FC<{ report: ContextCompositionReportDto }> = ({
  report,
}) => {
  const [showPrompt, setShowPrompt] = useState(false);
  const [hoveredPiece, setHoveredPiece] = useState<ContextSelectionItemDto | null>(null);
  const [lockedPiece, setLockedPiece] = useState<ContextSelectionItemDto | null>(null);
  const [expandedIds, setExpandedIds] = useState<Record<string, boolean>>({});
  const [copiedId, setCopiedId] = useState<string | null>(null);

  const tb = report.token_breakdown;
  const total = Math.max(1, tb.total_estimated_tokens);
  const segs = [
    { label: "KB", val: tb.kb_tokens, color: "#0284c7" },
    { label: "History", val: tb.project_history_tokens, color: "#7c3aed" },
    { label: "Skills", val: tb.skills_tokens, color: "#059669" },
    { label: "Instructions", val: tb.instructions_tokens, color: "#d97706" },
    { label: "Conversations", val: tb.conversations_tokens, color: "#db2777" },
  ];

  const allPieces = useMemo(() => flattenContextPieces(report), [report]);
  const systemPromptItems = useMemo(
    () => (report.active_instructions ?? []).filter(isSystemPromptPiece),
    [report.active_instructions]
  );
  const otherInstructionItems = useMemo(
    () => (report.active_instructions ?? []).filter((i) => !isSystemPromptPiece(i)),
    [report.active_instructions]
  );
  const activePiece = hoveredPiece ?? lockedPiece;

  const copyText = (id: string, text: string) => {
    void navigator.clipboard?.writeText(text);
    setCopiedId(id);
    window.setTimeout(() => setCopiedId((cur) => (cur === id ? null : cur)), 1500);
  };

  const renderSection = (
    title: string,
    items: ContextCompositionReportDto["included_kb_docs"],
    defaultOpenAll = false
  ) => (
    <details
      className="wb-collapsible"
      open={defaultOpenAll ? items.length > 0 : items.length > 0 && items.length <= 6}
    >
      <summary>
        <span>{title}</span>
        <span className="wb-pill-muted">{items.length}</span>
      </summary>
      {items.length === 0 ? (
        <div className="wb-empty-xs">None included.</div>
      ) : (
        <div className="wb-list-compact">
          {items.map((item) => {
            const st = getContextOriginStyle(item);
            const fullText = item.full_content ?? item.preview ?? "";
            const isExpanded = Boolean(expandedIds[item.id]);
            const hasLongerFull =
              Boolean(item.full_content) &&
              item.full_content!.length > (item.preview?.length ?? 0) + 12;
            return (
              <div
                key={item.id}
                className="wb-context-item"
                onMouseEnter={() => setHoveredPiece(item)}
                onMouseLeave={() =>
                  setHoveredPiece((cur) => (cur?.id === item.id ? null : cur))
                }
              >
                <div className="wb-context-item-head">
                  <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                    <span
                      className="wb-origin-pill"
                      style={{
                        color: st.color,
                        background: st.bg,
                        borderColor: st.border,
                      }}
                      title={`Origin: ${st.label}${item.origin_location ? ` · ${item.origin_location}` : ""}`}
                    >
                      {st.label}
                    </span>
                    <strong>{item.title}</strong>
                  </div>
                  <span className="wb-mono-xs">
                    {item.chars.toLocaleString()} ch · ~{fmtTokens(item.estimated_tokens)} tok
                  </span>
                </div>
                <div className="wb-context-provenance-row">
                  <span>
                    <strong>From:</strong>{" "}
                    <code>{item.origin_location || item.source}</code>
                  </span>
                  {item.injection_channel && (
                    <span>
                      <strong>Via:</strong> <code>{item.injection_channel}</code>
                    </span>
                  )}
                </div>
                <div className="wb-context-reason">
                  Why: <InlineCodeText text={item.selection_reason} />
                </div>
                {fullText && (
                  <>
                    <div className="wb-context-actions-row">
                      {(hasLongerFull || isSystemPromptPiece(item)) && (
                        <button
                          type="button"
                          className="btn-ghost-xs"
                          onClick={() =>
                            setExpandedIds((prev) => ({ ...prev, [item.id]: !prev[item.id] }))
                          }
                        >
                          {isExpanded
                            ? "Collapse Verbatim Text"
                            : `Show Full Verbatim Text (${fullText.length.toLocaleString()} chars)`}
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn-ghost-xs"
                        onClick={() => copyText(item.id, fullText)}
                      >
                        {copiedId === item.id ? "Copied ✓" : "Copy"}
                      </button>
                    </div>
                    <pre className={isExpanded ? "wb-code-block" : "wb-code-preview"}>
                      {isExpanded ? fullText : item.preview ?? fullText}
                    </pre>
                  </>
                )}
              </div>
            );
          })}
        </div>
      )}
    </details>
  );

  return (
    <div className="wb-context-card">
      <div className="wb-kv-row">
        <span>Role: <strong>{report.target_role}</strong></span>
        <span>Policy: <strong>{report.context_policy}</strong></span>
        <span>Est: <strong>{fmtTokens(tb.total_estimated_tokens)} tok</strong></span>
        {(report.stable_prefix_estimated_tokens ?? 0) > 0 && (
          <span className="wb-muted">
            Stable prefix: {fmtTokens(report.stable_prefix_estimated_tokens ?? 0)} tok
          </span>
        )}
        {(report.repeated_unchanged_estimated_tokens ?? 0) > 0 && (
          <span className="wb-muted" title={`Repeated unchanged blocks: ${(report.repeated_unchanged_blocks ?? []).join(", ")}`}>
            Repeated: {fmtTokens(report.repeated_unchanged_estimated_tokens ?? 0)} tok
          </span>
        )}
        {tb.excluded_estimated_tokens > 0 && (
          <span className="wb-muted">
            Excluded: {fmtTokens(tb.excluded_estimated_tokens)} tok
          </span>
        )}
      </div>

      {/* Hoverable Context Pieces Strip — hover any piece to see exact source & provenance */}
      {allPieces.length > 0 && (
        <div className="wb-context-pieces-strip">
          <div className="wb-context-pieces-head">
            <span>All Context Pieces ({allPieces.length}) — hover to see exact source, click to lock verbatim text</span>
          </div>
          <div className="building-context-chip-grid">
            {allPieces.map((piece) => {
              const st = getContextOriginStyle(piece);
              const isActive = activePiece?.id === piece.id;
              const isLocked = lockedPiece?.id === piece.id;
              return (
                <button
                  key={piece.id}
                  type="button"
                  className={`building-context-chip ${isActive ? "active" : ""}`}
                  style={{
                    borderColor: isActive ? st.color : st.border,
                    background: isActive ? st.bg : undefined,
                  }}
                  onMouseEnter={() => setHoveredPiece(piece)}
                  onMouseLeave={() =>
                    setHoveredPiece((cur) => (cur?.id === piece.id ? null : cur))
                  }
                  onFocus={() => setHoveredPiece(piece)}
                  onClick={() =>
                    setLockedPiece((cur) => (cur?.id === piece.id ? null : piece))
                  }
                  title={`From: ${st.label}${piece.origin_location ? ` (${piece.origin_location})` : ""}`}
                >
                  <span
                    className="building-context-chip-tag"
                    style={{ background: st.color }}
                  >
                    {st.shortTag}
                  </span>
                  <span className="building-context-chip-title">{piece.title}</span>
                  {isLocked && <span className="building-context-chip-pin">📌</span>}
                </button>
              );
            })}
          </div>
          {activePiece && (() => {
            const st = getContextOriginStyle(activePiece);
            const verbatim = activePiece.full_content ?? activePiece.preview ?? "";
            const isLocked = lockedPiece?.id === activePiece.id;
            return (
              <div
                className="building-context-popover"
                style={{ borderLeftColor: st.color }}
              >
                <div className="building-context-popover-head">
                  <span
                    className="building-context-chip-tag"
                    style={{ background: st.color }}
                  >
                    {st.label}
                  </span>
                  <strong>{activePiece.title}</strong>
                  <span className="building-context-popover-meta">
                    {activePiece.chars.toLocaleString()} ch · ~
                    {fmtTokens(activePiece.estimated_tokens)} tok
                  </span>
                  {verbatim && (
                    <button
                      type="button"
                      className="btn-ghost-xs"
                      onClick={() => copyText(`pop:${activePiece.id}`, verbatim)}
                    >
                      {copiedId === `pop:${activePiece.id}` ? "Copied ✓" : "Copy"}
                    </button>
                  )}
                  {isLocked && (
                    <button
                      type="button"
                      className="btn-ghost-xs"
                      onClick={() => setLockedPiece(null)}
                    >
                      Unpin ×
                    </button>
                  )}
                </div>
                <div className="building-context-provenance-grid">
                  <div>
                    <span>Where from:</span>{" "}
                    <code>{activePiece.origin_location || activePiece.source}</code>
                  </div>
                  {activePiece.injection_channel && (
                    <div>
                      <span>Injected via:</span>{" "}
                      <code>{activePiece.injection_channel}</code>
                    </div>
                  )}
                  <div>
                    <span>Why included:</span> <InlineCodeText text={activePiece.selection_reason} />
                  </div>
                </div>
                {verbatim && (
                  <pre className="building-context-verbatim">{verbatim}</pre>
                )}
              </div>
            );
          })()}
        </div>
      )}

      <div className="wb-token-bar" title="Estimated token share by context category">
        {segs.map(
          (s) =>
            s.val > 0 && (
              <div
                key={s.label}
                style={{
                  width: `${Math.max(4, (s.val / total) * 100)}%`,
                  background: s.color,
                }}
                title={`${s.label}: ~${s.val} tokens`}
              />
            )
        )}
      </div>
      <div className="wb-token-legend">
        {segs.map((s) => (
          <span key={s.label} className="wb-legend-chip">
            <i style={{ background: s.color }} />
            {s.label}: {fmtTokens(s.val)}
          </span>
        ))}
      </div>

      {renderSection("System Prompts & Harness Contracts (Verbatim)", systemPromptItems, true)}
      {renderSection("Composable Contexts, Process Contexts & Live Inputs", otherInstructionItems)}
      {renderSection("Included Knowledge-Base Docs", report.included_kb_docs)}
      {renderSection("Project History", report.project_history)}
      {renderSection("Selected Skills", report.selected_skills)}
      {renderSection("Relevant Conversations", report.relevant_conversations)}

      <details className="wb-collapsible" open={report.excluded_context.length > 0}>
        <summary>
          <span>Excluded Context</span>
          <span className="wb-pill-warn">{report.excluded_context.length}</span>
        </summary>
        {report.excluded_context.length === 0 ? (
          <div className="wb-empty-xs">No excluded candidates.</div>
        ) : (
          <div className="wb-list-compact">
            {report.excluded_context.map((ex) => (
              <div key={ex.id} className="wb-context-item excluded">
                <div className="wb-context-item-head">
                  <strong>{ex.title}</strong>
                  <span className="wb-mono-xs">~{fmtTokens(ex.estimated_tokens)} tok</span>
                </div>
                <div className="wb-context-reason warn">Excluded: {ex.exclusion_reason}</div>
                <div className="wb-meta-xs">{ex.category} · {ex.source}</div>
              </div>
            ))}
          </div>
        )}
      </details>

      {report.composed_prompt_preview && (
        <div className="wb-section-box">
          <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={() => setShowPrompt((v) => !v)}
            >
              {showPrompt ? "Hide" : "Show"} Full Composed Prompt Preview
            </button>
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={() => copyText("composed_preview", report.composed_prompt_preview)}
            >
              {copiedId === "composed_preview" ? "Copied ✓" : "Copy All"}
            </button>
          </div>
          {showPrompt && (
            <pre className="wb-code-block">{report.composed_prompt_preview}</pre>
          )}
        </div>
      )}
    </div>
  );
};

export const BuildingDebuggerPanel: React.FC<BuildingDebuggerPanelProps> = ({
  buildingId,
  initialTab = "debug",
  inspectHint,
  availableBuildings,
  clusterMachines,
  workbenchEpoch,
  onSelectBuilding,
  onFocusIsoNode,
  onOpenWorkItem,
  onTraceMessage,
  onNotify,
  onDetach,
  isDetached = false,
}) => {
  const [subTab, setSubTab] = useState<DebuggerSubTab>(initialTab);
  const [snapshot, setSnapshot] = useState<BuildingDebugSnapshotDto | null>(null);
  const [selectedSpanId, setSelectedSpanId] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // ANV-21 Live Intervention state
  const [interventions, setInterventions] = useState<InterventionRecordDto[]>([]);
  const [ivBusy, setIvBusy] = useState(false);
  const [ivHarness, setIvHarness] = useState("");
  const [ivDirective, setIvDirective] = useState("");
  const [ivScopeWorkId, setIvScopeWorkId] = useState("");
  const [ivScopePrompt, setIvScopePrompt] = useState("");
  const [ivScopePaths, setIvScopePaths] = useState("");
  const [ivScopeAccess, setIvScopeAccess] = useState("read_write");
  const [ivScopePriority, setIvScopePriority] = useState("");
  const [ivTargetMachine, setIvTargetMachine] = useState("");
  const [ivNewModel, setIvNewModel] = useState("");
  const [ivQuestion, setIvQuestion] = useState("");
  const [ivStopMessageId, setIvStopMessageId] = useState("");
  const [lastIntervention, setLastIntervention] = useState<InterventionRecordDto | null>(null);
  const [contextSource, setContextSource] = useState<"auto" | "span" | "live">("auto");
  const [cpBusy, setCpBusy] = useState(false);

  useEffect(() => {
    setSubTab(initialTab);
  }, [initialTab, buildingId]);

  const loadSnapshot = useCallback(async () => {
    if (!buildingId) return;
    setLoading(true);
    setError(null);
    try {
      const res = await bridgeApi.inspectBuildingExecution(buildingId, 25);
      setSnapshot(res.snapshot);
      if (res.snapshot.harness) {
        setIvHarness(res.snapshot.harness);
      }
      if (res.snapshot.current_model) {
        setIvNewModel(res.snapshot.current_model);
      }
      const projId = res.snapshot.project_id ?? undefined;
      const ivRes = await bridgeApi.listInterventions(projId, 20);
      setInterventions(ivRes.interventions);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [buildingId]);

  useEffect(() => {
    void loadSnapshot();
  }, [loadSnapshot, workbenchEpoch]);

  useEffect(() => {
    if (!ivTargetMachine && clusterMachines.length > 0) {
      setIvTargetMachine(clusterMachines[0].node_id);
    }
  }, [clusterMachines, ivTargetMachine]);

  const allSpans = useMemo<ExecutionSpanDto[]>(() => {
    if (!snapshot) return [];
    const list: ExecutionSpanDto[] = [];
    if (snapshot.active_span) list.push(snapshot.active_span);
    for (const s of snapshot.recent_spans) {
      if (!snapshot.active_span || s.span_id !== snapshot.active_span.span_id) {
        list.push(s);
      }
    }
    return list;
  }, [snapshot]);

  const activeSpan = useMemo<ExecutionSpanDto | null>(() => {
    if (allSpans.length === 0) return null;
    if (selectedSpanId) {
      const found = allSpans.find((s) => s.span_id === selectedSpanId);
      if (found) return found;
    }
    return allSpans[0];
  }, [allSpans, selectedSpanId]);

  const runIntervention = async (action: InterventionActionDto) => {
    setIvBusy(true);
    try {
      const res = await bridgeApi.executeIntervention(action);
      setLastIntervention(res.intervention);
      setInterventions((prev) => [
        res.intervention,
        ...prev.filter((i) => i.intervention_id !== res.intervention.intervention_id),
      ]);
      onNotify?.(
        `Intervention (${res.intervention.ack_status}): ${res.intervention.ack_detail}`,
        res.intervention.ack_status === "failed"
      );
      void loadSnapshot();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      onNotify?.(`Intervention failed: ${msg}`, true);
    } finally {
      setIvBusy(false);
    }
  };

  const resolvedProjectId = snapshot?.project_id ?? null;

  const recentStopMessageCandidates = useMemo(() => {
    const ids = new Set<string>();
    for (const sp of allSpans) {
      for (const mid of sp.source_message_ids ?? []) {
        if (mid) ids.add(mid);
      }
    }
    return Array.from(ids).slice(0, 6);
  }, [allSpans]);

  const spanContextIsSubstantive = useMemo(() => {
    const r = activeSpan?.context_report;
    if (!r) return false;
    return (
      (r.included_kb_docs?.length ?? 0) > 0 ||
      (r.project_history?.length ?? 0) > 0 ||
      (r.selected_skills?.length ?? 0) > 0 ||
      (r.active_instructions?.length ?? 0) > 0 ||
      (r.relevant_conversations?.length ?? 0) > 0 ||
      (r.token_breakdown?.total_estimated_tokens ?? 0) > 0
    );
  }, [activeSpan]);

  const effectiveContextReport = useMemo(() => {
    const spanRep = activeSpan?.context_report ?? null;
    const liveRep = snapshot?.live_context ?? null;
    if (contextSource === "live") return liveRep ?? spanRep;
    if (contextSource === "span") return spanRep ?? liveRep;
    return spanContextIsSubstantive ? spanRep : liveRep ?? spanRep;
  }, [activeSpan, snapshot, contextSource, spanContextIsSubstantive]);

  const captureQuickCheckpoint = async () => {
    if (!resolvedProjectId) return;
    setCpBusy(true);
    try {
      const res = await bridgeApi.captureExecutionCheckpoint(
        resolvedProjectId,
        undefined,
        "Captured from Iso Live Intervention"
      );
      onNotify?.(
        `Checkpoint ${res.checkpoint.checkpoint_id.slice(0, 8)} saved (${res.checkpoint.outstanding_actions.length} outstanding action(s)).`
      );
      void loadSnapshot();
    } catch (err) {
      onNotify?.(
        `Checkpoint failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setCpBusy(false);
    }
  };

  return (
    <div className="wb-panel">
      <div className="wb-panel-toolbar">
        <select
          className="wb-select"
          value={buildingId}
          onChange={(e) => {
            setSelectedSpanId(null);
            onSelectBuilding(e.target.value);
          }}
          aria-label="Select building to debug"
        >
          {!availableBuildings.some((b) => b.id === buildingId) && buildingId && (
            <option value={buildingId}>{snapshot?.building_label || buildingId}</option>
          )}
          {availableBuildings.map((b) => (
            <option key={b.id} value={b.id}>
              {b.label}
            </option>
          ))}
        </select>
        <div className="wb-toolbar-actions">
          {onFocusIsoNode && buildingId && (
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={() => onFocusIsoNode(buildingId)}
              title="Center this building in Iso"
            >
              Locate
            </button>
          )}
          <button
            type="button"
            className="btn-ghost-xs"
            onClick={() => void loadSnapshot()}
            disabled={loading}
            title="Refresh execution debugger"
            aria-label="Refresh execution debugger"
          >
            {loading ? "…" : "↻"}
          </button>
          {onDetach && !isDetached && (
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={onDetach}
              title="Detach Execution Debugger into a floating window"
              aria-label="Detach execution debugger into floating window"
            >
              ⧉
            </button>
          )}
        </div>
      </div>

      <div className="wb-subtabs">
        <button
          type="button"
          className={subTab === "debug" ? "active" : ""}
          onClick={() => setSubTab("debug")}
        >
          Execution ({allSpans.length})
        </button>
        <button
          type="button"
          className={subTab === "context" ? "active" : ""}
          onClick={() => setSubTab("context")}
        >
          Context
        </button>
        <button
          type="button"
          className={subTab === "intervene" ? "active" : ""}
          onClick={() => setSubTab("intervene")}
        >
          Live Intervene
        </button>
      </div>

      {error && <div className="wb-alert-error">{error}</div>}

      {snapshot && (
        <div className="wb-summary-strip">
          <div>
            <strong>{snapshot.building_label}</strong>
            {(activeSpan?.model || snapshot.current_model) && (
              <span className="wb-pill-blue">{activeSpan?.model || snapshot.current_model}</span>
            )}
            {snapshot.harness && (
              <span className="wb-pill-muted">{snapshot.harness}</span>
            )}
          </div>
          <div className="wb-mono-xs">
            Σ In {fmtTokens(snapshot.total_input_tokens)} (Uncached{" "}
            {fmtTokens(
              snapshot.total_uncached_input_tokens ??
                Math.max(0, snapshot.total_input_tokens - snapshot.total_cached_input_tokens)
            )}{" "}
            · Cached {fmtTokens(snapshot.total_cached_input_tokens)}) · Out{" "}
            {fmtTokens(snapshot.total_output_tokens)}
          </div>
        </div>
      )}

      {subTab === "debug" && (
        <div className="wb-scroll-body">
          {allSpans.length > 0 && (
            <div className="wb-span-picker">
              {allSpans.slice(0, 10).map((sp) => (
                <button
                  key={sp.span_id}
                  type="button"
                  className={`wb-span-chip ${activeSpan?.span_id === sp.span_id ? "active" : ""} status-${sp.status}`}
                  onClick={() => setSelectedSpanId(sp.span_id)}
                >
                  <span className={`wb-dot status-${sp.status}`} />
                  <span>{sp.kind}</span>
                  <span className="wb-mono-xs">{fmtDuration(sp.duration_ms)}</span>
                </button>
              ))}
            </div>
          )}

          {activeSpan ? (
            <div className="wb-span-detail">
              <div className="wb-metric-grid">
                <div className="wb-metric-card">
                  <span>Status</span>
                  <strong className={`wb-status-text status-${activeSpan.status}`}>
                    {activeSpan.status}
                  </strong>
                </div>
                <div className="wb-metric-card">
                  <span>Model</span>
                  <strong>{activeSpan.model || "—"}</strong>
                </div>
                <div className="wb-metric-card">
                  <span>Tokens (Uncached / Cached / Out)</span>
                  <strong>
                    {fmtTokens(
                      activeSpan.uncached_input_tokens ??
                        Math.max(0, activeSpan.input_tokens - activeSpan.cached_input_tokens)
                    )}{" "}
                    / {fmtTokens(activeSpan.cached_input_tokens)} /{" "}
                    {fmtTokens(activeSpan.output_tokens)}
                  </strong>
                </div>
                <div className="wb-metric-card">
                  <span>Duration</span>
                  <strong>
                    {fmtDuration(activeSpan.duration_ms)}
                    {activeSpan.latency?.deterministic_fast_path ? " (fast-path)" : ""}
                  </strong>
                </div>
              </div>

              {(activeSpan.work_item_id || (activeSpan.source_message_ids?.length ?? 0) > 0) && (
                <div className="wb-link-row">
                  {activeSpan.work_item_id && activeSpan.project_id && onOpenWorkItem && (
                    <button
                      type="button"
                      className="btn-link-chip"
                      onClick={() =>
                        onOpenWorkItem(activeSpan.project_id!, activeSpan.work_item_id!)
                      }
                    >
                      Work Item {activeSpan.work_item_id} →
                    </button>
                  )}
                  {(activeSpan.source_message_ids ?? []).slice(0, 3).map(
                    (mid) =>
                      onTraceMessage && (
                        <button
                          key={mid}
                          type="button"
                          className="btn-link-chip"
                          onClick={() => onTraceMessage(mid)}
                        >
                          Trace Msg {mid.slice(0, 8)} →
                        </button>
                      )
                  )}
                </div>
              )}

              {activeSpan.failure_detail && (
                <div className="wb-alert-error">
                  <strong>Failure Details</strong>
                  <pre className="wb-code-preview">{activeSpan.failure_detail}</pre>
                </div>
              )}

              {activeSpan.reasoning_summary && (
                <div className="wb-callout-reasoning">
                  <div className="wb-section-label">Current Reasoning Summary</div>
                  <p>{activeSpan.reasoning_summary}</p>
                </div>
              )}

              <details className="wb-collapsible" open>
                <summary>
                  <span>Current Input &amp; Output</span>
                  <span className="wb-mono-xs">{fmtTime(activeSpan.started_at)}</span>
                </summary>
                <div className="wb-io-pair">
                  <div>
                    <div className="wb-section-label">Input</div>
                    <pre className="wb-code-block">
                      {activeSpan.input_text || "(empty)"}
                    </pre>
                  </div>
                  <div>
                    <div className="wb-section-label">Output</div>
                    <pre className="wb-code-block">
                      {activeSpan.output_text || "(awaiting output)"}
                    </pre>
                  </div>
                </div>
              </details>

              <details className="wb-collapsible">
                <summary>
                  <span>Actual Prompt &amp; Supplied Context</span>
                </summary>
                <div className="wb-io-pair">
                  <div>
                    <div className="wb-section-label">Actual Prompt</div>
                    <pre className="wb-code-block">
                      {activeSpan.actual_prompt || "(not captured)"}
                    </pre>
                  </div>
                  <div>
                    <div className="wb-section-label">Supplied Context</div>
                    <pre className="wb-code-block">
                      {activeSpan.supplied_context || "(none)"}
                    </pre>
                  </div>
                </div>
              </details>

              <details className="wb-collapsible" open={(activeSpan.tool_calls?.length ?? 0) > 0}>
                <summary>
                  <span>Tool Calls &amp; Results</span>
                  <span className="wb-pill-muted">{activeSpan.tool_calls?.length ?? 0}</span>
                </summary>
                {(activeSpan.tool_calls?.length ?? 0) === 0 ? (
                  <div className="wb-empty-xs">No tool calls recorded in this span.</div>
                ) : (
                  <div className="wb-list-compact">
                    {(activeSpan.tool_calls ?? []).map((tc) => (
                      <div
                        key={tc.tool_call_id}
                        className={`wb-tool-card ${tc.is_error ? "error" : ""}`}
                      >
                        <div className="wb-tool-head">
                          <strong>{tc.tool_name}</strong>
                          <span className="wb-mono-xs">
                            {tc.is_error ? "ERR · " : ""}
                            {fmtDuration(tc.duration_ms)}
                          </span>
                        </div>
                        {tc.input_summary && (
                          <div className="wb-tool-io">
                            <span>In:</span> {tc.input_summary}
                          </div>
                        )}
                        {tc.output_summary && (
                          <div className="wb-tool-io">
                            <span>Out:</span> {tc.output_summary}
                          </div>
                        )}
                      </div>
                    ))}
                  </div>
                )}
              </details>
            </div>
          ) : (
            <div className="wb-empty-card">
              <strong>No execution spans recorded yet for this building.</strong>
              {inspectHint && (
                <div className="wb-muted" style={{ marginTop: 6 }}>
                  {inspectHint.subtitle || inspectHint.body}
                </div>
              )}
              <p className="wb-muted">
                Send a message or dispatch work to inspect live prompts, reasoning, tool calls,
                and token usage right here.
              </p>
            </div>
          )}

          <details
            className="wb-collapsible"
            open={(snapshot?.recent_db_changes?.length ?? 0) > 0}
          >
            <summary>
              <span>Relevant Database Changes</span>
              <span className="wb-pill-muted">
                {(activeSpan?.db_changes?.length ?? 0) +
                  (snapshot?.recent_db_changes?.length ?? 0)}
              </span>
            </summary>
            {((activeSpan?.db_changes?.length ?? 0) +
              (snapshot?.recent_db_changes?.length ?? 0)) === 0 ? (
              <div className="wb-empty-xs">No recent database mutations for this building.</div>
            ) : (
              <div className="wb-list-compact">
                {[...(activeSpan?.db_changes ?? []), ...(snapshot?.recent_db_changes ?? [])]
                  .slice(0, 20)
                  .map((db, idx) => (
                    <div key={`${db.entity_id}-${idx}`} className="wb-db-row">
                      <span className="wb-pill-muted">{db.table}</span>
                      <span className="wb-mono-xs">{db.operation}</span>
                      <span className="wb-db-summary">{db.summary}</span>
                      <span className="wb-meta-xs">{fmtTime(db.timestamp)}</span>
                    </div>
                  ))}
              </div>
            )}
          </details>
        </div>
      )}

      {subTab === "context" && (
        <div className="wb-scroll-body">
          {snapshot?.live_context && activeSpan?.context_report && (
            <div className="wb-chip-wrap" style={{ marginBottom: 8 }}>
              <button
                type="button"
                className={
                  effectiveContextReport === activeSpan.context_report
                    ? "btn-primary-sm"
                    : "btn-ghost-xs"
                }
                onClick={() => setContextSource("span")}
              >
                Captured Span Context
              </button>
              <button
                type="button"
                className={
                  effectiveContextReport === snapshot.live_context
                    ? "btn-primary-sm"
                    : "btn-ghost-xs"
                }
                onClick={() => setContextSource("live")}
              >
                Live Pre-Execution Context
              </button>
            </div>
          )}
          {effectiveContextReport ? (
            <ContextBreakdownCard report={effectiveContextReport} />
          ) : (
            <div className="wb-empty-card">
              Context composition report is not available for this building.
            </div>
          )}
        </div>
      )}

      {subTab === "intervene" && (
        <div className="wb-scroll-body">
          {lastIntervention && (
            <div className={`wb-ack-banner ack-${lastIntervention.ack_status}`}>
              <div className="wb-ack-head">
                <strong>
                  Ack: {lastIntervention.ack_status.toUpperCase()}
                </strong>
                <span className="wb-mono-xs">
                  {fmtTime(lastIntervention.acknowledged_at ?? lastIntervention.created_at)}
                </span>
              </div>
              <div>{lastIntervention.ack_detail}</div>
              {lastIntervention.response_text && (
                <pre className="wb-code-block">{lastIntervention.response_text}</pre>
              )}
            </div>
          )}

          {resolvedProjectId ? (
            <div className="wb-intervene-stack">
              <div className="wb-section-box">
                <div className="wb-section-label">
                  Agent Control · Project <code>{resolvedProjectId}</code>
                </div>
                <div className="wb-form-row">
                  <input
                    type="text"
                    className="wb-input"
                    value={ivHarness}
                    onChange={(e) => setIvHarness(e.target.value)}
                    placeholder="Harness (optional: pi / codex / claude / agy / master)"
                  />
                </div>
                <div className="wb-btn-row">
                  <button
                    type="button"
                    className="btn-warn-sm"
                    disabled={ivBusy}
                    onClick={() =>
                      void runIntervention({
                        action: "pause_agent",
                        project_id: resolvedProjectId,
                        harness: ivHarness.trim() || null,
                      })
                    }
                  >
                    ⏸ Pause Agent
                  </button>
                  <button
                    type="button"
                    className="btn-primary-sm"
                    disabled={ivBusy}
                    onClick={() =>
                      void runIntervention({
                        action: "resume_agent",
                        project_id: resolvedProjectId,
                        harness: ivHarness.trim() || null,
                      })
                    }
                  >
                    ▶ Resume Agent
                  </button>
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    disabled={cpBusy || ivBusy}
                    onClick={() => void captureQuickCheckpoint()}
                    title="Capture execution checkpoint & git workspace state for cross-agent recovery"
                  >
                    {cpBusy ? "Saving…" : "💾 Checkpoint"}
                  </button>
                </div>
              </div>

              <div className="wb-section-box">
                <div className="wb-section-label">Change Instructions (Live Steer)</div>
                <textarea
                  className="wb-textarea"
                  rows={2}
                  value={ivDirective}
                  onChange={(e) => setIvDirective(e.target.value)}
                  placeholder="Enter updated instructions for this agent..."
                />
                <button
                  type="button"
                  className="btn-primary-sm"
                  disabled={ivBusy || !ivDirective.trim()}
                  onClick={() => {
                    const dir = ivDirective.trim();
                    setIvDirective("");
                    void runIntervention({
                      action: "update_instructions",
                      project_id: resolvedProjectId,
                      harness: ivHarness.trim() || null,
                      directive: dir,
                    });
                  }}
                >
                  Send Instruction Override
                </button>
              </div>

              <div className="wb-section-box">
                <div className="wb-section-label">Ask Current Understanding</div>
                <div className="wb-form-row">
                  <input
                    type="text"
                    className="wb-input"
                    value={ivQuestion}
                    onChange={(e) => setIvQuestion(e.target.value)}
                    placeholder="Optional question (default: summarize objective, progress, blockers)"
                  />
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    disabled={ivBusy}
                    onClick={() =>
                      void runIntervention({
                        action: "ask_understanding",
                        project_id: resolvedProjectId,
                        harness: ivHarness.trim() || null,
                        question: ivQuestion.trim() || null,
                      })
                    }
                  >
                    Ask
                  </button>
                </div>
              </div>

              <div className="wb-section-box">
                <div className="wb-section-label">Change Model</div>
                <div className="wb-form-row">
                  <input
                    type="text"
                    className="wb-input"
                    value={ivNewModel}
                    onChange={(e) => setIvNewModel(e.target.value)}
                    placeholder="e.g. gpt-6.2-sol or claude-opus-5-6"
                  />
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    disabled={ivBusy || !ivNewModel.trim()}
                    onClick={() =>
                      void runIntervention({
                        action: "change_model",
                        project_id: resolvedProjectId,
                        harness: ivHarness.trim() || null,
                        new_model: ivNewModel.trim(),
                      })
                    }
                  >
                    Switch Model
                  </button>
                </div>
              </div>

              <div className="wb-section-box">
                <div className="wb-section-label">Reassign Machine</div>
                <div className="wb-form-row">
                  <select
                    className="wb-select"
                    value={ivTargetMachine}
                    onChange={(e) => setIvTargetMachine(e.target.value)}
                  >
                    {clusterMachines.map((m) => (
                      <option key={m.node_id} value={m.node_id}>
                        {m.node_label} ({m.online ? m.estimated_availability : "offline"})
                      </option>
                    ))}
                  </select>
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    disabled={ivBusy || !ivTargetMachine}
                    onClick={() =>
                      void runIntervention({
                        action: "reassign_machine",
                        project_id: resolvedProjectId,
                        target_worker_id: ivTargetMachine,
                        harness: ivHarness.trim() || null,
                      })
                    }
                  >
                    Reassign
                  </button>
                </div>
              </div>

              <details className="wb-collapsible">
                <summary>
                  <span>Modify Scope (Owned Paths / Access / Priority)</span>
                </summary>
                <div className="wb-form-stack">
                  <input
                    type="text"
                    className="wb-input"
                    value={ivScopeWorkId}
                    onChange={(e) => setIvScopeWorkId(e.target.value)}
                    placeholder="Work item ID (optional — defaults to active)"
                  />
                  <input
                    type="text"
                    className="wb-input"
                    value={ivScopePaths}
                    onChange={(e) => setIvScopePaths(e.target.value)}
                    placeholder="Owned paths (comma-separated, e.g. src/auth, tests/)"
                  />
                  <div className="wb-form-row">
                    <select
                      className="wb-select"
                      value={ivScopeAccess}
                      onChange={(e) => setIvScopeAccess(e.target.value)}
                    >
                      <option value="read_write">read_write</option>
                      <option value="read_only">read_only</option>
                    </select>
                    <input
                      type="number"
                      className="wb-input"
                      value={ivScopePriority}
                      onChange={(e) => setIvScopePriority(e.target.value)}
                      placeholder="Priority (0-100)"
                    />
                  </div>
                  <textarea
                    className="wb-textarea"
                    rows={2}
                    value={ivScopePrompt}
                    onChange={(e) => setIvScopePrompt(e.target.value)}
                    placeholder="Optional prompt override"
                  />
                  <button
                    type="button"
                    className="btn-secondary-sm"
                    disabled={ivBusy}
                    onClick={() => {
                      const paths = ivScopePaths
                        .split(",")
                        .map((s) => s.trim())
                        .filter(Boolean);
                      const prio = ivScopePriority.trim()
                        ? Number(ivScopePriority.trim())
                        : null;
                      void runIntervention({
                        action: "modify_scope",
                        project_id: resolvedProjectId,
                        work_item_id: ivScopeWorkId.trim() || null,
                        owned_paths: paths.length > 0 ? paths : null,
                        access: ivScopeAccess,
                        prompt_override: ivScopePrompt.trim() || null,
                        priority: Number.isFinite(prio) ? prio : null,
                      });
                    }}
                  >
                    Apply Scope Changes
                  </button>
                </div>
              </details>
            </div>
          ) : (
            <div className="wb-empty-card">
              Select a Project or Builder building to pause, steer, change model, or reassign
              machines. You can still stop all work associated with a message below.
            </div>
          )}

          <div className="wb-section-box" style={{ marginTop: 10 }}>
            <div className="wb-section-label">Stop All Work For Message</div>
            {recentStopMessageCandidates.length > 0 && (
              <div className="wb-chip-wrap" style={{ marginBottom: 6 }}>
                {recentStopMessageCandidates.map((mid) => (
                  <button
                    key={mid}
                    type="button"
                    className={ivStopMessageId === mid ? "btn-primary-sm" : "btn-link-chip"}
                    onClick={() => setIvStopMessageId(mid)}
                  >
                    {mid.slice(0, 12)}
                  </button>
                ))}
              </div>
            )}
            <div className="wb-form-row">
              <input
                type="text"
                className="wb-input"
                value={ivStopMessageId}
                onChange={(e) => setIvStopMessageId(e.target.value)}
                placeholder="Message ID (e.g. msg-...)"
              />
              <button
                type="button"
                className="btn-danger-sm"
                disabled={ivBusy || !ivStopMessageId.trim()}
                onClick={() =>
                  void runIntervention({
                    action: "stop_message_work",
                    message_id: ivStopMessageId.trim(),
                    reason: "Operator stopped work from Iso live intervention",
                  })
                }
              >
                Stop All Work
              </button>
            </div>
          </div>

          <details className="wb-collapsible" open={interventions.length > 0}>
            <summary>
              <span>Intervention History &amp; Acknowledgments</span>
              <span className="wb-pill-muted">{interventions.length}</span>
            </summary>
            {interventions.length === 0 ? (
              <div className="wb-empty-xs">No interventions recorded yet.</div>
            ) : (
              <div className="wb-list-compact">
                {interventions.map((iv) => (
                  <div key={iv.intervention_id} className="wb-iv-row">
                    <div className="wb-iv-head">
                      <strong>{iv.action.action}</strong>
                      <span className={`wb-ack-pill ack-${iv.ack_status}`}>
                        {iv.ack_status}
                      </span>
                    </div>
                    <div className="wb-meta-xs">{iv.ack_detail}</div>
                    {iv.response_text && (
                      <pre className="wb-code-preview">{iv.response_text}</pre>
                    )}
                  </div>
                ))}
              </div>
            )}
          </details>
        </div>
      )}
    </div>
  );
};
