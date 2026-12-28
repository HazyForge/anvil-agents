import React, { useEffect, useState } from "react";
import type {
  GlobalGoalDto,
  GlobalGoalKind,
  GoalAutonomyMode,
  GoalDirectorConfigDto,
  GoalDirectorOverviewDto,
  GoalDispatchDto,
  ProjectOverviewDto,
  ProjectQuotaAbsorption,
  ProjectQuotaProfileDto,
  QuotaDrainCampaignDto,
  QuotaDrainMode,
  QuotaEntropyPosture,
  QuotaPacingMode,
  QuotaResetNoticeIngestRequestDto,
} from "../types";
import { RefreshIcon, XIcon } from "./AnvilIcon";
import { isShortBurstQuotaWindow } from "./QuotasModal";

interface GoalsModalProps {
  open: boolean;
  overview?: GoalDirectorOverviewDto | null;
  projects: ProjectOverviewDto[];
  onRefresh: () => Promise<void>;
  onUpsertGoal: (goal: GlobalGoalDto) => Promise<void>;
  onDeleteGoal: (goalId: string) => Promise<void>;
  onUpdateConfig: (cfg: GoalDirectorConfigDto) => Promise<void>;
  onSweepNow: (force: boolean) => Promise<void>;
  onStartQuotaDrain?: (request: QuotaResetNoticeIngestRequestDto) => Promise<void>;
  onCancelQuotaDrain?: (drainId: string) => Promise<void>;
  onDeleteQuotaDrain?: (drainId: string) => Promise<void>;
  onVetoDispatch: (dispatchId: string) => Promise<void>;
  onRunDispatchNow: (dispatchId: string) => Promise<void>;
  onSetProjectFocusOrder?: (projectIds: string[]) => Promise<void>;
  onClose: () => void;
}

function fmtSecs(secs?: number | null): string {
  if (typeof secs !== "number" || !Number.isFinite(secs) || secs <= 0) return "—";
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${m}m`;
  return `${Math.max(1, m)}m`;
}

function renderInlineDecisionMarkdown(text: string): React.ReactNode[] {
  const parts = text.split(/(\*\*[^*]+\*\*|`[^`]+`)/g);
  return parts.map((part, idx) => {
    if (part.startsWith("**") && part.endsWith("**") && part.length > 4) {
      return <strong key={idx}>{part.slice(2, -2)}</strong>;
    }
    if (part.startsWith("`") && part.endsWith("`") && part.length > 2) {
      return <code key={idx}>{part.slice(1, -1)}</code>;
    }
    return <React.Fragment key={idx}>{part}</React.Fragment>;
  });
}

function fmtCountdown(executeAt?: string | null, nowMs?: number): string {
  if (!executeAt) return "";
  const ts = Date.parse(executeAt);
  if (Number.isNaN(ts)) return "";
  const rem = Math.max(0, Math.ceil((ts - (nowMs ?? Date.now())) / 1000));
  if (rem <= 0) return "dispatching…";
  return `${Math.floor(rem / 60)}:${String(rem % 60).padStart(2, "0")}`;
}

export const GoalsModal: React.FC<GoalsModalProps> = ({
  open,
  overview,
  projects,
  onRefresh,
  onUpsertGoal,
  onDeleteGoal,
  onUpdateConfig,
  onSweepNow,
  onStartQuotaDrain,
  onCancelQuotaDrain,
  onDeleteQuotaDrain,
  onVetoDispatch,
  onRunDispatchNow,
  onSetProjectFocusOrder,
  onClose,
}) => {
  const [refreshing, setRefreshing] = useState(false);
  const [sweeping, setSweeping] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [showForm, setShowForm] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [kind, setKind] = useState<GlobalGoalKind>("evergreen");
  const [autonomy, setAutonomy] = useState<GoalAutonomyMode>("immediate");
  const [priority, setPriority] = useState(10);
  const [targetScope, setTargetScope] = useState("*");
  const [policyDraft, setPolicyDraft] = useState<GoalDirectorConfigDto | null>(null);
  const [showDrainForm, setShowDrainForm] = useState(false);
  const [drainNoticeText, setDrainNoticeText] = useState("");
  const [drainProvider, setDrainProvider] = useState("openai-codex");
  const [drainResetAt, setDrainResetAt] = useState("");
  const [drainMode, setDrainMode] = useState<QuotaDrainMode>("priorities");
  const [drainDirective, setDrainDirective] = useState("");
  const [drainProjects, setDrainProjects] = useState("");
  const [drainFloorPct, setDrainFloorPct] = useState(2);
  const [drainBurstFloorPct, setDrainBurstFloorPct] = useState(5);
  const [drainMaxSlots, setDrainMaxSlots] = useState(5);
  const [savingDrain, setSavingDrain] = useState(false);
  const [drainError, setDrainError] = useState<string | null>(null);
  const [showDrainHistory, setShowDrainHistory] = useState(false);

  useEffect(() => {
    if (overview?.config) {
      setPolicyDraft(overview.config);
    }
  }, [overview?.config]);

  const pendingDispatches = (overview?.dispatches ?? []).filter(
    (d) => d.status === "pending_veto" || d.status === "awaiting_approval"
  );
  const allDrains: QuotaDrainCampaignDto[] = overview?.quota_drains ?? [];
  const activeDrains = allDrains.filter((d) => d.status === "active");
  const recentDrains = allDrains.filter((d) => d.status !== "active");

  useEffect(() => {
    if (!open || (pendingDispatches.length === 0 && activeDrains.length === 0)) return;
    const t = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(t);
  }, [open, pendingDispatches.length, activeDrains.length]);

  const handleStartDrain = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!onStartQuotaDrain) return;
    const notice = drainNoticeText.trim();
    const resetVal = drainResetAt.trim();
    if (!notice && !resetVal) {
      setDrainError("Enter a reset time (e.g. Dec 25 21:00 UTC or in 3h) or paste a reset notice.");
      return;
    }
    setDrainError(null);
    setSavingDrain(true);
    try {
      const targets = drainProjects
        .split(",")
        .map((s) => s.trim())
        .filter((s) => s.length > 0 && s !== "*");
      await onStartQuotaDrain({
        notice_text: notice || null,
        provider: notice ? (drainProvider === "auto" ? null : drainProvider) : drainProvider,
        reset_at: resetVal || null,
        mode: drainMode,
        focus_directive: drainDirective.trim() || null,
        target_projects: targets,
        target_floor_percent: drainFloorPct,
        burst_floor_percent: drainBurstFloorPct,
        max_concurrent_runs: drainMaxSlots,
        allow_busy_projects: true,
        source: "operator_ui",
        source_label: "desktop",
      });
      setDrainNoticeText("");
      setDrainResetAt("");
      setDrainDirective("");
      setDrainProjects("");
      setShowDrainForm(false);
    } catch (err) {
      setDrainError(String(err));
    } finally {
      setSavingDrain(false);
    }
  };

  if (!open) return null;

  const resetForm = () => {
    setEditingId(null);
    setTitle("");
    setDescription("");
    setKind("evergreen");
    setAutonomy("immediate");
    setPriority(10);
    setTargetScope("*");
  };

  const openEdit = (g: GlobalGoalDto) => {
    setEditingId(g.id);
    setTitle(g.title);
    setDescription(g.description);
    setKind(g.kind);
    setAutonomy(g.autonomy);
    setPriority(g.priority);
    const tp = g.target_projects ?? [];
    setTargetScope(tp.length === 0 ? "*" : tp.join(", "));
    setShowForm(true);
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!title.trim()) return;
    const existing = editingId ? overview?.goals.find((g) => g.id === editingId) : undefined;
    const nowIso = new Date().toISOString();
    const targets = targetScope
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    await onUpsertGoal({
      id: existing?.id ?? "",
      title: title.trim(),
      description: description.trim(),
      kind,
      status: existing?.status ?? "active",
      priority,
      target_projects: targets.length > 0 ? targets : ["*"],
      excluded_projects: existing?.excluded_projects ?? [],
      preferred_providers: existing?.preferred_providers ?? [],
      preferred_harnesses: existing?.preferred_harnesses ?? [],
      autonomy,
      cooldown_secs: existing?.cooldown_secs ?? 1800,
      last_dispatched_at: existing?.last_dispatched_at ?? null,
      dispatch_count: existing?.dispatch_count ?? 0,
      completed_count: existing?.completed_count ?? 0,
      vetoed_count: existing?.vetoed_count ?? 0,
      progress_notes: existing?.progress_notes ?? [],
      created_at: existing?.created_at ?? nowIso,
      updated_at: nowIso,
    });
    resetForm();
    setShowForm(false);
  };

  const goals = overview?.goals ?? [];
  const pace = overview?.analytics?.pace_insights ?? [];

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card modal-lg"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-label="Global Goals and Goal Director"
      >
        <div className="modal-head">
          <div>
            <h2 className="modal-title">Global Goals &amp; Quota Strategist</h2>
            <p className="modal-subtitle">
              Goal Director manages Global Goals; Quota Strategist tunes weekly pacing curves,
              project absorption sinks, and QA / research / review dispatches.
            </p>
          </div>
          <div className="modal-head-actions">
            <button
              type="button"
              className="btn-ghost-sm"
              disabled={sweeping}
              onClick={async () => {
                setSweeping(true);
                try {
                  await onSweepNow(true);
                } finally {
                  setSweeping(false);
                }
              }}
            >
              <span>{sweeping ? "Evaluating…" : "⚡ Evaluate Now"}</span>
            </button>
            <button
              type="button"
              className="btn-ghost-sm"
              disabled={refreshing}
              onClick={async () => {
                setRefreshing(true);
                try {
                  await onRefresh();
                } finally {
                  setRefreshing(false);
                }
              }}
            >
              <RefreshIcon size={13} />
              <span>{refreshing ? "Refreshing…" : "Refresh"}</span>
            </button>
            <button type="button" className="icon-btn" onClick={onClose} aria-label="Close">
              <XIcon size={16} />
            </button>
          </div>
        </div>

        <div className="modal-body">
          <div className="modal-stack">
            {overview && (
              <div style={{ display: "flex", flexWrap: "wrap", gap: 8, alignItems: "center" }}>
                <span className={`mono-chip ${overview.config.enabled ? "emerald" : ""}`}>
                  Autopilot: {overview.config.enabled ? "ON" : "PAUSED"}
                </span>
                <span className="mono-chip">
                  {(overview.config.pacing_mode ?? "reset_ratio_ramp") === "reset_ratio_ramp"
                    ? `Reset Ramp (${overview.config.cram_window_hours ?? 36}h · ${(
                        overview.config.ramp_speed_multiplier ?? 1.0
                      ).toFixed(2)}x)`
                    : `Steady Daily${
                        typeof overview.config.daily_target_percent === "number"
                          ? ` (${overview.config.daily_target_percent}%/d)`
                          : ""
                      }`}
                </span>
                <span className="mono-chip">
                  {overview.cluster_idle
                    ? `Idle (${fmtSecs(overview.idle_secs)})`
                    : `Busy (${overview.active_builders_count} builders)`}
                </span>
                <span className="mono-chip">Veto: {fmtSecs(overview.config.veto_window_secs)}</span>
                <span className="mono-chip">
                  Floor:{" "}
                  {(overview.config.pacing_mode ?? "reset_ratio_ramp") === "reset_ratio_ramp"
                    ? `${Math.round(overview.config.reserve_floor_percent)}%→${Math.round(
                        overview.config.final_reserve_floor_percent ?? 5
                      )}%@${overview.config.target_landing_buffer_hours ?? 2}h`
                    : `${Math.round(overview.config.reserve_floor_percent)}%`}
                </span>
                {activeDrains.length > 0 && (
                  <span
                    className="mono-chip"
                    style={{
                      borderColor: "#f97316",
                      color: "#fb923c",
                      fontWeight: 700,
                    }}
                  >
                    🔥 {activeDrains.length} Active {activeDrains.length === 1 ? "Drain" : "Drains"}
                  </span>
                )}
                <div style={{ display: "flex", gap: 6, marginLeft: "auto" }}>
                  {onStartQuotaDrain && (
                    <button
                      type="button"
                      className="btn-ghost-sm"
                      style={{
                        borderColor: showDrainForm ? "#ef4444" : "#f97316",
                        color: showDrainForm ? "#f87171" : "#fb923c",
                      }}
                      onClick={() => {
                        setDrainError(null);
                        setShowDrainForm((v) => !v);
                      }}
                    >
                      {showDrainForm ? "Close Drain" : "🔥 Drain Before Reset"}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn-primary-sm"
                    onClick={() => {
                      resetForm();
                      setShowForm((v) => !v);
                    }}
                  >
                    {showForm ? "Close Form" : "+ New Global Goal"}
                  </button>
                </div>
              </div>
            )}

            {showDrainForm && onStartQuotaDrain && (
              <form
                className="telemetry-card"
                style={{ borderColor: "#f97316" }}
                onSubmit={(e) => void handleStartDrain(e)}
              >
                <div className="section-label" style={{ color: "#fb923c" }}>
                  🔥 Start Incoming-Reset Quota Drain
                </div>
                <p style={{ margin: "4px 0 8px", fontSize: 12, opacity: 0.85 }}>
                  Drains remaining quota immediately via <strong>Quota Strategist dispatches</strong>{" "}
                  (PM briefs, QA passes, specialists) — project coding builder assignments remain
                  untouched. Stops automatically at reset, target floor, or early reset detection.
                </p>
                {drainError && (
                  <div style={{ color: "#f87171", fontSize: 12, marginBottom: 6 }}>
                    {drainError}
                  </div>
                )}
                <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                  <input
                    className="field-input"
                    type="text"
                    placeholder="Paste reset notice (optional, e.g. Codex will reset by Dec 25 21:00 UTC)"
                    value={drainNoticeText}
                    onChange={(e) => setDrainNoticeText(e.target.value)}
                  />
                  <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 8 }}>
                    <label style={{ fontSize: 11.5 }}>
                      Provider Pool
                      <select
                        className="field-input"
                        value={drainProvider}
                        onChange={(e) => setDrainProvider(e.target.value)}
                      >
                        <option value="openai-codex">OpenAI Codex</option>
                        <option value="anthropic-claude">Anthropic Claude</option>
                        <option value="google-ai-ultra">Google AI Ultra (Gemini)</option>
                        <option value="antigravity-3p">Antigravity 3P (Claude/GPT)</option>
                        <option value="google-ai-ultra-external">Google AI Ultra External (Pi)</option>
                        <option value="auto">Auto-detect from notice</option>
                      </select>
                    </label>
                    <label style={{ fontSize: 11.5 }}>
                      Reset Time (UTC or relative)
                      <input
                        className="field-input"
                        type="text"
                        placeholder="Dec 25 21:00 UTC or in 3h"
                        value={drainResetAt}
                        onChange={(e) => setDrainResetAt(e.target.value)}
                      />
                    </label>
                  </div>
                  <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 8 }}>
                    <label style={{ fontSize: 11.5 }}>
                      Burn Strategy
                      <select
                        className="field-input"
                        value={drainMode}
                        onChange={(e) => setDrainMode(e.target.value as QuotaDrainMode)}
                      >
                        <option value="priorities">Priorities (things that need to get done)</option>
                        <option value="directed">Directed (specific projects / focus)</option>
                      </select>
                    </label>
                    <label style={{ fontSize: 11.5 }}>
                      Target Projects (optional)
                      <input
                        className="field-input"
                        type="text"
                        placeholder={`* or ${projects.map((p) => p.project_id).join(", ")}`}
                        value={drainProjects}
                        onChange={(e) => setDrainProjects(e.target.value)}
                      />
                    </label>
                  </div>
                  <textarea
                    className="field-input"
                    rows={2}
                    placeholder="Optional burn directive (e.g. Focus on live QA and flaky auth test audits)"
                    value={drainDirective}
                    onChange={(e) => setDrainDirective(e.target.value)}
                  />
                  <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr 1fr", gap: 8 }}>
                    <label style={{ fontSize: 11.5 }}>
                      Target Floor %
                      <input
                        className="field-input"
                        type="number"
                        min={0}
                        max={50}
                        value={drainFloorPct}
                        onChange={(e) => setDrainFloorPct(Number(e.target.value))}
                      />
                    </label>
                    <label style={{ fontSize: 11.5 }}>
                      5h Guard Floor %
                      <input
                        className="field-input"
                        type="number"
                        min={0}
                        max={50}
                        value={drainBurstFloorPct}
                        onChange={(e) => setDrainBurstFloorPct(Number(e.target.value))}
                      />
                    </label>
                    <label style={{ fontSize: 11.5 }}>
                      Parallel Slots
                      <input
                        className="field-input"
                        type="number"
                        min={1}
                        max={6}
                        value={drainMaxSlots}
                        onChange={(e) => setDrainMaxSlots(Number(e.target.value))}
                      />
                    </label>
                  </div>
                  <div style={{ display: "flex", gap: 8 }}>
                    <button
                      type="submit"
                      className="btn-primary-sm"
                      disabled={savingDrain}
                      style={{ background: "#ea580c", borderColor: "#ea580c" }}
                    >
                      {savingDrain ? "Starting…" : "🔥 Start Draining Now"}
                    </button>
                    <button
                      type="button"
                      className="btn-ghost-sm"
                      onClick={() => setShowDrainForm(false)}
                    >
                      Cancel
                    </button>
                  </div>
                </div>
              </form>
            )}

            {(activeDrains.length > 0 || recentDrains.length > 0) && (
              <>
                <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}>
                  <div className="section-label" style={{ color: activeDrains.length > 0 ? "#fb923c" : undefined }}>
                    🔥 Quota Drain Campaigns ({activeDrains.length} active)
                  </div>
                  {recentDrains.length > 0 && (
                    <button
                      type="button"
                      className="btn-ghost-sm"
                      onClick={() => setShowDrainHistory((v) => !v)}
                    >
                      {showDrainHistory ? "Hide History" : `History (${recentDrains.length})`}
                    </button>
                  )}
                </div>
                {activeDrains.map((d) => {
                  const remSecs = Math.max(0, Math.floor((Date.parse(d.reset_at) - nowMs) / 1000));
                  return (
                    <div
                      key={d.id}
                      className="telemetry-card"
                      style={{ borderColor: "#f97316" }}
                    >
                      <div className="telemetry-head">
                        <div>
                          <div className="telemetry-title">{d.title}</div>
                          <div className="telemetry-sub">
                            {d.provider} · {d.mode === "directed" ? "Directed" : "Priorities"} · floor{" "}
                            {d.target_floor_percent}% · {d.max_concurrent_runs} slots ·{" "}
                            {d.dispatches_staged} dispatches
                            {typeof d.last_remaining_percent === "number"
                              ? typeof d.initial_remaining_percent === "number"
                                ? ` · ${d.initial_remaining_percent.toFixed(0)}% → ${d.last_remaining_percent.toFixed(0)}% left`
                                : ` · ${d.last_remaining_percent.toFixed(0)}% left`
                              : ""}
                          </div>
                        </div>
                        <span
                          className="mono-chip"
                          style={{ borderColor: "#f97316", color: "#fb923c", fontWeight: 700 }}
                        >
                          resets in {fmtSecs(remSecs)}
                        </span>
                      </div>
                      {d.target_projects && d.target_projects.length > 0 && (
                        <div style={{ fontSize: 12, marginTop: 4, opacity: 0.85 }}>
                          <strong>Targets:</strong> {d.target_projects.join(", ")}
                        </div>
                      )}
                      {d.focus_directive && (
                        <p style={{ margin: "6px 0", fontSize: 12, opacity: 0.9 }}>
                          {d.focus_directive}
                        </p>
                      )}
                      <div style={{ display: "flex", gap: 8, marginTop: 6 }}>
                        {onCancelQuotaDrain && (
                          <button
                            type="button"
                            className="btn-ghost-sm"
                            style={{ color: "#f87171" }}
                            onClick={() => void onCancelQuotaDrain(d.id)}
                          >
                            Stop Drain
                          </button>
                        )}
                        {onDeleteQuotaDrain && (
                          <button
                            type="button"
                            className="btn-ghost-sm"
                            onClick={() => void onDeleteQuotaDrain(d.id)}
                          >
                            Delete
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
                {showDrainHistory &&
                  recentDrains.slice(0, 8).map((d) => (
                    <div key={d.id} className="telemetry-card" style={{ opacity: 0.8 }}>
                      <div className="telemetry-head">
                        <div>
                          <div className="telemetry-title">{d.title}</div>
                          <div className="telemetry-sub">
                            {d.provider} · {d.status} · {d.dispatches_staged} dispatches
                            {d.resolution_note ? ` · ${d.resolution_note}` : ""}
                          </div>
                        </div>
                        {onDeleteQuotaDrain && (
                          <button
                            type="button"
                            className="btn-ghost-sm"
                            onClick={() => void onDeleteQuotaDrain(d.id)}
                          >
                            Delete
                          </button>
                        )}
                      </div>
                    </div>
                  ))}
              </>
            )}

            {overview?.config.last_decision_summary && (
              <div className="probe-line">
                <strong>Latest decision:</strong>{" "}
                {renderInlineDecisionMarkdown(overview.config.last_decision_summary)}
              </div>
            )}

            {pendingDispatches.length > 0 && (
              <>
                <div className="section-label">
                  Pre-Flight Veto Queue ({pendingDispatches.length})
                </div>
                {pendingDispatches.map((d: GoalDispatchDto) => (
                  <div
                    key={d.id}
                    className="telemetry-card"
                    style={{ borderColor: "var(--amber, #f59e0b)" }}
                  >
                    <div className="telemetry-head">
                      <div>
                        <div className="telemetry-title">
                          {d.title} → {d.project_id}
                        </div>
                        <div className="telemetry-sub">
                          {d.dispatch_mode === "qa_pass"
                            ? `QA Pass (${d.target_agent_profile_id ?? "human-trier"})`
                            : d.dispatch_mode === "specialist_run"
                            ? `Specialist (${d.target_agent_profile_id ?? "agent"})`
                            : "PM Review Brief"}
                          {d.entropy_posture ? ` · ${d.entropy_posture}` : ""} · Goal: {d.goal_title} ·{" "}
                          {d.provider} → {d.required_harness}
                        </div>
                      </div>
                      <span className="mono-chip">
                        {d.status === "pending_veto"
                          ? `Starts in ${fmtCountdown(d.execute_at, nowMs)}`
                          : "Awaiting approval"}
                      </span>
                    </div>
                    <p style={{ margin: "6px 0", fontSize: 12, opacity: 0.85 }}>{d.rationale}</p>
                    <div style={{ display: "flex", gap: 8 }}>
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        style={{ color: "#ef4444" }}
                        onClick={() => void onVetoDispatch(d.id)}
                      >
                        Stop / Veto
                      </button>
                      <button
                        type="button"
                        className="btn-primary-sm"
                        onClick={() => void onRunDispatchNow(d.id)}
                      >
                        Run Now
                      </button>
                    </div>
                  </div>
                ))}
              </>
            )}

            {showForm && (
              <form className="telemetry-card" onSubmit={(e) => void handleSubmit(e)}>
                <div className="section-label">
                  {editingId ? "Edit Global Goal" : "Create Global Goal"}
                </div>
                <div style={{ display: "flex", flexDirection: "column", gap: 8, marginTop: 6 }}>
                  <input
                    className="field-input"
                    type="text"
                    placeholder="Title (e.g. Random Code & Docs Review)"
                    value={title}
                    onChange={(e) => setTitle(e.target.value)}
                    required
                  />
                  <textarea
                    className="field-input"
                    rows={3}
                    placeholder="Criteria, focus areas, or instructions for the Goal Director…"
                    value={description}
                    onChange={(e) => setDescription(e.target.value)}
                  />
                  <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr 1fr", gap: 8 }}>
                    <select
                      className="field-input"
                      value={kind}
                      onChange={(e) => setKind(e.target.value as GlobalGoalKind)}
                    >
                      <option value="evergreen">Evergreen</option>
                      <option value="milestone">Milestone</option>
                    </select>
                    <select
                      className="field-input"
                      value={autonomy}
                      onChange={(e) => setAutonomy(e.target.value as GoalAutonomyMode)}
                    >
                      <option value="immediate">Immediate (unattended)</option>
                      <option value="pre_flight_veto">Pre-flight Veto (5m)</option>
                      <option value="propose_only">Propose Only</option>
                    </select>
                    <input
                      className="field-input"
                      type="number"
                      value={priority}
                      onChange={(e) => setPriority(Number(e.target.value) || 0)}
                      placeholder="Priority"
                    />
                  </div>
                  <input
                    className="field-input"
                    type="text"
                    value={targetScope}
                    onChange={(e) => setTargetScope(e.target.value)}
                    placeholder={`Projects (* or ${projects.map((p) => p.project_id).join(", ")})`}
                  />
                  <div style={{ display: "flex", gap: 8 }}>
                    <button type="submit" className="btn-primary-sm">
                      {editingId ? "Save Changes" : "Create Goal"}
                    </button>
                    <button
                      type="button"
                      className="btn-ghost-sm"
                      onClick={() => {
                        resetForm();
                        setShowForm(false);
                      }}
                    >
                      Cancel
                    </button>
                  </div>
                </div>
              </form>
            )}

            <div className="section-label">Global Goals ({goals.length})</div>
            {goals.length === 0 ? (
              <div className="drawer-empty">
                No Global Goals yet. Create one above or tell Anvil in chat (e.g. "Add a global goal
                to randomly review code and docs when idle").
              </div>
            ) : (
              <div className="quota-grid">
                {goals.map((g) => (
                  <div key={g.id} className="telemetry-card">
                    <div className="telemetry-head">
                      <div>
                        <div className="telemetry-title">{g.title}</div>
                        <div className="telemetry-sub">
                          {g.kind} · scope{" "}
                          {(g.target_projects ?? []).length === 0
                            ? "*"
                            : (g.target_projects ?? []).join(",")}{" "}
                          ·{" "}
                          {g.dispatch_count} runs · {g.completed_count} done · {g.vetoed_count}{" "}
                          vetoed
                        </div>
                      </div>
                      <span className={`mono-chip ${g.status === "active" ? "emerald" : ""}`}>
                        {g.status} · p={g.priority}
                      </span>
                    </div>
                    {g.description && (
                      <p style={{ margin: "6px 0", fontSize: 12, opacity: 0.85 }}>
                        {g.description}
                      </p>
                    )}
                    <div style={{ display: "flex", gap: 6, flexWrap: "wrap", marginTop: 6 }}>
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() => openEdit(g)}
                      >
                        Edit
                      </button>
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() =>
                          void onUpsertGoal({
                            ...g,
                            status: g.status === "active" ? "paused" : "active",
                          })
                        }
                      >
                        {g.status === "active" ? "Pause" : "Activate"}
                      </button>
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        style={{ color: "#ef4444" }}
                        onClick={() => void onDeleteGoal(g.id)}
                      >
                        Delete
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            )}

            <div className="section-label">Weekly Quota Pace &amp; Projected Unused at Reset</div>
            {pace.length === 0 ? (
              <div className="drawer-empty">No quota pace insights sampled yet.</div>
            ) : (
              <div className="quota-grid">
                {pace.map((p) => {
                  const isLowBurst = p.metered !== false && isShortBurstQuotaWindow(p.window_kind, p.window_id);
                  const isDraining = Boolean(p.active_drain_id);
                  return (
                  <div
                    key={`${p.provider}:${p.window_id}`}
                    className="telemetry-card"
                    style={isDraining ? { borderColor: "#f97316" } : undefined}
                  >
                    <div className="telemetry-head">
                      <div>
                        <div className="telemetry-title">
                          {p.display_name}
                          {isDraining && (
                            <span
                              className="mono-chip"
                              style={{
                                marginLeft: 6,
                                borderColor: "#f97316",
                                color: "#fb923c",
                                fontWeight: 700,
                              }}
                              title={p.active_drain_title ?? "Active quota drain"}
                            >
                              🔥 DRAIN
                            </span>
                          )}
                        </div>
                        <div className="telemetry-sub">
                          {p.window_label}
                          {typeof p.reset_after_secs === "number" && p.reset_after_secs > 0
                            ? ` · resets in ${fmtSecs(p.reset_after_secs)}`
                            : ""}
                        </div>
                      </div>
                      <span className="mono-chip">
                        {p.metered === false ? "Active Pool" : `${Math.round(p.remaining_percent)}% left`}
                      </span>
                    </div>
                    <div style={{ fontSize: 12, marginTop: 6, opacity: 0.88 }}>
                      {p.metered === false ? (
                        <>Separate monthly external-harness allowance (unmetered by API)</>
                      ) : isLowBurst ? (
                        <>5h burst limit running low — switch to another provider until reset</>
                      ) : (
                        <>
                          Today: <strong>{p.today_burn_percent.toFixed(1)}%</strong> · 7d avg:{" "}
                          <strong>{p.avg_daily_burn_percent_7d.toFixed(1)}%/d</strong>
                          {typeof p.projected_unspent_at_reset_percent === "number" && (
                            <>
                              {" "}
                              · Est. unused at reset:{" "}
                              <strong>{p.projected_unspent_at_reset_percent.toFixed(1)}%</strong>
                            </>
                          )}
                          {typeof p.required_burn_per_hour_percent === "number" && (
                            <div style={{ fontSize: 11.5, marginTop: 4, opacity: 0.92 }}>
                              3h burn:{" "}
                              <strong>
                                {typeof p.recent_burn_per_hour_percent === "number"
                                  ? `${p.recent_burn_per_hour_percent.toFixed(2)}%/h`
                                  : "sampling…"}
                              </strong>{" "}
                              vs need{" "}
                              <strong>{p.required_burn_per_hour_percent.toFixed(2)}%/h</strong>
                              {typeof p.burn_velocity_ratio === "number" && (
                                <> ({p.burn_velocity_ratio.toFixed(2)}×)</>
                              )}
                              {typeof p.projected_remaining_at_landing_percent === "number" && (
                                <>
                                  {" "}
                                  · proj at landing:{" "}
                                  <strong>
                                    {p.projected_remaining_at_landing_percent.toFixed(1)}%
                                  </strong>{" "}
                                  (target {Math.round(p.landing_target_percent ?? 5)}%)
                                </>
                              )}
                            </div>
                          )}
                          <div style={{ display: "flex", flexWrap: "wrap", gap: 6, marginTop: 6 }}>
                            {p.recommended_intensity && (
                              <span className="mono-chip">
                                intensity: {p.recommended_intensity}
                              </span>
                            )}
                            {p.urgency_band && (
                              <span className="mono-chip">
                                {p.urgency_band.replace(/_/g, " ")} (
                                {Math.round((p.urgency_score ?? 0) * 100)}%)
                              </span>
                            )}
                            {typeof p.remaining_to_time_ratio === "number" && (
                              <span className="mono-chip">
                                ratio {p.remaining_to_time_ratio.toFixed(2)}×
                              </span>
                            )}
                            {p.recommended_entropy && (
                              <span className="mono-chip">entropy: {p.recommended_entropy}</span>
                            )}
                            {typeof p.effective_reserve_floor_percent === "number" && (
                              <span className="mono-chip">
                                floor {p.effective_reserve_floor_percent.toFixed(0)}%
                              </span>
                            )}
                            {typeof p.burst_guard_remaining_percent === "number" && (
                              <span className="mono-chip">
                                5h guard {Math.round(p.burst_guard_remaining_percent)}%
                              </span>
                            )}
                          </div>
                        </>
                      )}
                    </div>
                  </div>
                  );
                })}
              </div>
            )}

            {policyDraft && (
              <div className="telemetry-card">
                <div className="section-label">Quota Strategist Policy &amp; Project Absorption</div>
                <div style={{ display: "flex", flexDirection: "column", gap: 8, marginTop: 6 }}>
                  <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 12.5 }}>
                    <input
                      type="checkbox"
                      checked={policyDraft.enabled}
                      onChange={(e) =>
                        setPolicyDraft({ ...policyDraft, enabled: e.target.checked })
                      }
                    />
                    <span>Enable automatic Quota Strategist evaluations</span>
                  </label>
                  <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 8 }}>
                    <label style={{ fontSize: 11.5 }}>
                      Weekly Pacing Mode
                      <select
                        className="field-input"
                        value={policyDraft.pacing_mode ?? "reset_ratio_ramp"}
                        onChange={(e) =>
                          setPolicyDraft({
                            ...policyDraft,
                            pacing_mode: e.target.value as QuotaPacingMode,
                          })
                        }
                      >
                        <option value="reset_ratio_ramp">Reset Ratio Ramp (Cram near reset)</option>
                        <option value="steady_daily">Steady Daily (Focused per-day target)</option>
                      </select>
                    </label>
                    <label style={{ fontSize: 11.5 }}>
                      Entropy Ceiling
                      <select
                        className="field-input"
                        value={policyDraft.entropy_ceiling ?? "liberal"}
                        onChange={(e) =>
                          setPolicyDraft({
                            ...policyDraft,
                            entropy_ceiling: e.target.value as QuotaEntropyPosture,
                          })
                        }
                      >
                        <option value="liberal">Liberal (exploratory cram allowed)</option>
                        <option value="balanced">Balanced</option>
                        <option value="focused">Focused (low-entropy only)</option>
                      </select>
                    </label>
                  </div>
                  <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr 1fr 1fr", gap: 8 }}>
                    {(policyDraft.pacing_mode ?? "reset_ratio_ramp") === "reset_ratio_ramp" ? (
                      <>
                        <label style={{ fontSize: 11.5 }}>
                          Ramp Speed (x)
                          <input
                            className="field-input"
                            type="number"
                            min={0.25}
                            max={2.0}
                            step={0.05}
                            value={policyDraft.ramp_speed_multiplier ?? 1.0}
                            onChange={(e) =>
                              setPolicyDraft({
                                ...policyDraft,
                                ramp_speed_multiplier: Math.max(
                                  0.25,
                                  Math.min(2.0, Number(e.target.value) || 1.0)
                                ),
                              })
                            }
                          />
                        </label>
                        <label style={{ fontSize: 11.5 }}>
                          Cram Window (h)
                          <input
                            className="field-input"
                            type="number"
                            min={6}
                            max={96}
                            value={policyDraft.cram_window_hours ?? 36}
                            onChange={(e) =>
                              setPolicyDraft({
                                ...policyDraft,
                                cram_window_hours: Number(e.target.value) || 36,
                              })
                            }
                          />
                        </label>
                        <label style={{ fontSize: 11.5 }}>
                          Final Floor (%)
                          <input
                            className="field-input"
                            type="number"
                            min={2}
                            max={policyDraft.reserve_floor_percent}
                            value={policyDraft.final_reserve_floor_percent ?? 5}
                            onChange={(e) =>
                              setPolicyDraft({
                                ...policyDraft,
                                final_reserve_floor_percent: Number(e.target.value) || 5,
                              })
                            }
                          />
                        </label>
                        <label style={{ fontSize: 11.5 }}>
                          Landing Buffer (h)
                          <input
                            className="field-input"
                            type="number"
                            min={0}
                            max={24}
                            value={policyDraft.target_landing_buffer_hours ?? 2}
                            onChange={(e) =>
                              setPolicyDraft({
                                ...policyDraft,
                                target_landing_buffer_hours: Math.max(
                                  0,
                                  Math.min(24, Number(e.target.value) || 0)
                                ),
                              })
                            }
                          />
                        </label>
                      </>
                    ) : (
                      <label style={{ fontSize: 11.5, gridColumn: "1 / span 2" }}>
                        Daily Target % (blank = auto)
                        <input
                          className="field-input"
                          type="number"
                          min={1}
                          max={50}
                          step={0.5}
                          placeholder="Auto"
                          value={policyDraft.daily_target_percent ?? ""}
                          onChange={(e) =>
                            setPolicyDraft({
                              ...policyDraft,
                              daily_target_percent:
                                e.target.value.trim() === "" ? null : Number(e.target.value),
                            })
                          }
                        />
                      </label>
                    )}
                    <label style={{ fontSize: 11.5 }}>
                      Max Concurrent
                      <input
                        className="field-input"
                        type="number"
                        min={1}
                        max={6}
                        value={policyDraft.max_concurrent_goal_runs}
                        onChange={(e) =>
                          setPolicyDraft({
                            ...policyDraft,
                            max_concurrent_goal_runs: Number(e.target.value) || 1,
                          })
                        }
                      />
                    </label>
                    <label style={{ fontSize: 11.5 }}>
                      Veto Window (s)
                      <input
                        className="field-input"
                        type="number"
                        min={15}
                        max={3600}
                        value={policyDraft.veto_window_secs}
                        onChange={(e) =>
                          setPolicyDraft({
                            ...policyDraft,
                            veto_window_secs: Number(e.target.value) || 300,
                          })
                        }
                      />
                    </label>
                    <label style={{ fontSize: 11.5 }}>
                      Base Floor (%)
                      <input
                        className="field-input"
                        type="number"
                        min={5}
                        max={80}
                        value={policyDraft.reserve_floor_percent}
                        onChange={(e) =>
                          setPolicyDraft({
                            ...policyDraft,
                            reserve_floor_percent: Number(e.target.value) || 20,
                          })
                        }
                      />
                    </label>
                    <label style={{ fontSize: 11.5 }}>
                      Idle Grace (s)
                      <input
                        className="field-input"
                        type="number"
                        min={0}
                        max={7200}
                        value={policyDraft.idle_grace_secs}
                        onChange={(e) =>
                          setPolicyDraft({
                            ...policyDraft,
                            idle_grace_secs: Number(e.target.value) || 300,
                          })
                        }
                      />
                    </label>
                  </div>

                  {projects.length > 0 && (
                    <div style={{ display: "flex", flexDirection: "column", gap: 6, marginTop: 4 }}>
                      <div className="section-label">
                        Focus Priority Order &amp; Per-Project Absorption Tiers (#1 gets top focus)
                      </div>
                      {projects.map((proj, idx) => {
                        const key = proj.project_id.toLowerCase();
                        const rank = proj.focus_rank ?? idx + 1;
                        const current: ProjectQuotaProfileDto =
                          policyDraft.project_quota_profiles?.[key] ?? {
                            absorption: "standard",
                            emphasis: "",
                            allow_specialist_when_queued: true,
                          };
                        const updateProj = (patch: Partial<ProjectQuotaProfileDto>) =>
                          setPolicyDraft({
                            ...policyDraft,
                            project_quota_profiles: {
                              ...(policyDraft.project_quota_profiles ?? {}),
                              [key]: { ...current, ...patch },
                            },
                          });
                        const moveOrder = (delta: -1 | 1) => {
                          if (!onSetProjectFocusOrder) return;
                          const ids = projects.map((p) => p.project_id);
                          const targetIdx = idx + delta;
                          if (targetIdx < 0 || targetIdx >= ids.length) return;
                          const next = [...ids];
                          const [moved] = next.splice(idx, 1);
                          next.splice(targetIdx, 0, moved);
                          void onSetProjectFocusOrder(next);
                        };
                        return (
                          <div
                            key={proj.project_id}
                            style={{
                              display: "grid",
                              gridTemplateColumns: "68px 140px 150px 1fr",
                              gap: 6,
                              alignItems: "center",
                            }}
                          >
                            <div style={{ display: "inline-flex", alignItems: "center", gap: 3 }}>
                              <span
                                style={{
                                  fontSize: 11,
                                  fontWeight: 700,
                                  color: rank === 1 && !proj.builder_paused ? "#38bdf8" : "#94a3b8",
                                  minWidth: 20,
                                }}
                              >
                                #{rank}
                              </span>
                              {onSetProjectFocusOrder && projects.length > 1 && (
                                <>
                                  <button
                                    type="button"
                                    className="btn-ghost-xs"
                                    style={{ padding: "1px 4px", fontSize: 10 }}
                                    disabled={idx === 0}
                                    title="Raise focus priority"
                                    onClick={() => moveOrder(-1)}
                                  >
                                    ↑
                                  </button>
                                  <button
                                    type="button"
                                    className="btn-ghost-xs"
                                    style={{ padding: "1px 4px", fontSize: 10 }}
                                    disabled={idx === projects.length - 1}
                                    title="Lower focus priority"
                                    onClick={() => moveOrder(1)}
                                  >
                                    ↓
                                  </button>
                                </>
                              )}
                            </div>
                            <strong style={{ fontSize: 12 }}>
                              {proj.name}
                              {proj.builder_paused ? " (paused)" : ""}
                            </strong>
                            <select
                              className="field-input"
                              value={current.absorption}
                              onChange={(e) =>
                                updateProj({
                                  absorption: e.target.value as ProjectQuotaAbsorption,
                                })
                              }
                            >
                              <option value="standard">Standard (Reviews)</option>
                              <option value="high">High (Deep/QA)</option>
                              <option value="unlimited">Unlimited (Sink)</option>
                            </select>
                            <input
                              className="field-input"
                              type="text"
                              placeholder="Surplus emphasis (optional)…"
                              value={current.emphasis ?? ""}
                              onChange={(e) => updateProj({ emphasis: e.target.value })}
                            />
                          </div>
                        );
                      })}
                    </div>
                  )}

                  <button
                    type="button"
                    className="btn-primary-sm"
                    style={{ alignSelf: "flex-start" }}
                    onClick={() => void onUpdateConfig(policyDraft)}
                  >
                    Save Strategy Policy
                  </button>
                </div>
              </div>
            )}

            {overview?.model_expertise_kb && (
              <div className="quota-card" style={{ marginTop: 10 }}>
                <div className="quota-card-header">
                  <strong>
                    Model Expertise KB & Proof Gate (
                    {overview.model_expertise_kb.models.length} models ·{" "}
                    {overview.model_expertise_kb.proofs?.length ?? 0} proofs ·{" "}
                    {overview.model_expertise_kb.recent_changes.length} swaps)
                  </strong>
                </div>
                <div style={{ display: "flex", flexDirection: "column", gap: 8, marginTop: 6, fontSize: 12 }}>
                  <div style={{ opacity: 0.9, lineHeight: 1.45 }}>
                    {overview.model_expertise_kb.operator_philosophy}
                  </div>
                  {(overview.model_expertise_kb.proofs?.length ?? 0) > 0 && (
                    <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                      <div className="section-label">
                        Empirical Model Proofs ({overview.model_expertise_kb.proofs?.length ?? 0})
                      </div>
                      {(overview.model_expertise_kb.proofs ?? []).slice(0, 10).map((pr) => (
                        <div
                          key={pr.id}
                          style={{
                            padding: "5px 8px",
                            borderRadius: 6,
                            border: pr.passed
                              ? "1px solid rgba(16,185,129,0.4)"
                              : "1px solid rgba(239,68,68,0.4)",
                          }}
                        >
                          <div style={{ display: "flex", justifyContent: "space-between", gap: 8, flexWrap: "wrap" }}>
                            <span>
                              <strong style={{ color: pr.passed ? "#34d399" : "#f87171" }}>
                                {pr.passed ? "PASS" : "FAIL"} {pr.score_percent}%
                              </strong>{" "}
                              <code>{pr.model_id}</code> → <code>{pr.target_role}</code>
                            </span>
                            <span style={{ fontSize: 11, opacity: 0.75 }}>
                              {pr.proof_kind} · {pr.checks_passed}/{pr.checks_total} · {pr.latency_ms}ms
                            </span>
                          </div>
                          <div style={{ fontSize: 11, opacity: 0.78, marginTop: 2 }}>
                            {pr.evidence_summary}
                          </div>
                        </div>
                      ))}
                    </div>
                  )}
                  <div style={{ display: "flex", flexWrap: "wrap", gap: 4 }}>
                    {overview.model_expertise_kb.slot_policies.map((sp) => (
                      <span key={sp.slot_key} className="pill-chip" title={sp.notes || sp.label}>
                        {sp.slot_key}: ≥ {sp.min_intelligence_tier}
                      </span>
                    ))}
                  </div>
                  <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                    {overview.model_expertise_kb.models.map((m) => (
                      <div
                        key={m.model_id}
                        style={{
                          padding: "5px 8px",
                          borderRadius: 6,
                          border: "1px solid var(--border-subtle, rgba(148,163,184,0.2))",
                        }}
                      >
                        <div style={{ display: "flex", justifyContent: "space-between", gap: 8, flexWrap: "wrap" }}>
                          <code>{m.model_id}</code>
                          <span style={{ fontSize: 11, opacity: 0.75 }}>
                            {m.intelligence_tier} · {m.provider_pool}
                            {m.verified_runs > 0 ? ` · ${m.verified_runs} verified` : ""}
                          </span>
                        </div>
                        {m.operational_tips && (
                          <div style={{ fontSize: 11, opacity: 0.78, marginTop: 2 }}>
                            {m.operational_tips}
                          </div>
                        )}
                      </div>
                    ))}
                  </div>
                  {overview.model_expertise_kb.recent_changes.length > 0 && (
                    <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                      <div className="section-label">Recent Proof-Authorized Fleet &amp; Policy Changes</div>
                      {overview.model_expertise_kb.recent_changes.slice(0, 8).map((c) => (
                        <div key={c.id} style={{ fontSize: 11.5 }}>
                          <strong>[{c.target_kind}]</strong> <code>{c.target_id}</code>:{" "}
                          <code>{c.previous_model ?? "default"}</code> → <code>{c.new_model}</code>
                          {c.proof_id ? ` [proof:${c.proof_id}]` : ""}{" "}
                          <span style={{ opacity: 0.75 }}>— {c.rationale}</span>
                          {c.proof_summary && (
                            <div style={{ fontSize: 10.5, opacity: 0.72, marginLeft: 8 }}>
                              Evidence: {c.proof_summary}
                            </div>
                          )}
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
