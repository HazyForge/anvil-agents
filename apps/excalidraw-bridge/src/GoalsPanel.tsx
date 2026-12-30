import React, { useCallback, useEffect, useRef, useState } from "react";
import { bridgeApi } from "./client";
import { PagedRows } from "./PagedRows";
import { truncatePreview } from "./dockWindowing";
import { isShortBurstQuotaWindow } from "./QuotasResourcesModal";
import { sanitizePromptCachePercentages } from "./studioFormatters";
import { formatCompactTokens } from "./studioPolish";
import type {
  GlobalGoalDto,
  GlobalGoalKind,
  GoalAutonomyMode,
  GoalDirectorConfigDto,
  GoalDirectorOverviewDto,
  GoalDispatchDto,
  ProjectQuotaAbsorption,
  ProjectQuotaAllocationInsightDto,
  ProjectQuotaProfileDto,
  ProjectSnapshot,
  QuotaDrainCampaignDto,
  QuotaDrainMode,
  QuotaEntropyPosture,
  QuotaPacingMode,
} from "./types";

const SHARE_PALETTE = [
  "#2563eb",
  "#059669",
  "#d97706",
  "#7c3aed",
  "#0891b2",
  "#db2777",
  "#4f46e5",
  "#65a30d",
];

interface GoalsPanelProps {
  connected: boolean;
  projects: ProjectSnapshot[];
  refreshVersion: number;
  onFocusGoalDirectorOnMap: () => void;
  onToast: (msg: string) => void;
  onOverviewChanged?: (overview: GoalDirectorOverviewDto) => void;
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

function fmtLogTime(iso: string): string {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return "time unknown";
  return at.toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
}

function fmtTokens(n: number): string {
  return formatCompactTokens(n, 1);
}

function fmtCountdown(executeAt?: string | null, nowMs?: number): string {
  if (!executeAt) return "";
  const ts = Date.parse(executeAt);
  if (Number.isNaN(ts)) return "";
  const rem = Math.max(0, Math.ceil((ts - (nowMs ?? Date.now())) / 1000));
  if (rem <= 0) return "dispatching…";
  return `${Math.floor(rem / 60)}:${String(rem % 60).padStart(2, "0")}`;
}

function renderInlineDecisionMarkdown(text: string): React.ReactNode[] {
  const parts = text.split(/(\*\*[^*]+\*\*|`[^`]+`)/g);
  return parts.map((part, idx) => {
    if (part.startsWith("**") && part.endsWith("**") && part.length > 4) {
      return <strong key={idx}>{part.slice(2, -2)}</strong>;
    }
    if (part.startsWith("`") && part.endsWith("`") && part.length > 2) {
      return (
        <code
          key={idx}
          style={{
            background: "rgba(15, 23, 42, 0.08)",
            borderRadius: 3,
            padding: "0 3px",
            fontSize: "0.94em",
          }}
        >
          {part.slice(1, -1)}
        </code>
      );
    }
    return <React.Fragment key={idx}>{part}</React.Fragment>;
  });
}

export const GoalsPanel: React.FC<GoalsPanelProps> = ({
  connected,
  projects,
  refreshVersion,
  onFocusGoalDirectorOnMap,
  onToast,
  onOverviewChanged,
}) => {
  const [overview, setOverview] = useState<GoalDirectorOverviewDto | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [sweeping, setSweeping] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [editingGoalId, setEditingGoalId] = useState<string | null>(null);
  const [showCreateForm, setShowCreateForm] = useState(false);
  const [expandedGoalId, setExpandedGoalId] = useState<string | null>(null);
  const [latestDecisionExpanded, setLatestDecisionExpanded] = useState(false);

  // Incoming Reset Quota Drain form state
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
  const [showDrainHistory, setShowDrainHistory] = useState(false);

  // Create / edit goal form state
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [kind, setKind] = useState<GlobalGoalKind>("evergreen");
  const [priority, setPriority] = useState(10);
  const [targetScope, setTargetScope] = useState("*");
  const [preferredProviders, setPreferredProviders] = useState<string[]>([]);
  const [autonomy, setAutonomy] = useState<GoalAutonomyMode>("immediate");
  const [cooldownMins, setCooldownMins] = useState(30);
  const [savingGoal, setSavingGoal] = useState(false);

  // Policy draft
  const [policyDraft, setPolicyDraft] = useState<GoalDirectorConfigDto | null>(null);
  const [savingPolicy, setSavingPolicy] = useState(false);

  // Soft project quota priority share & absorption profile editor draft
  const [shareDraft, setShareDraft] = useState<Record<string, number>>({});
  const [profileDraft, setProfileDraft] = useState<Record<string, ProjectQuotaProfileDto>>({});
  const [sharesDirty, setSharesDirty] = useState(false);
  const [savingShares, setSavingShares] = useState(false);
  const [savingFocusOrder, setSavingFocusOrder] = useState(false);
  const sharesDirtyRef = useRef(false);
  useEffect(() => {
    sharesDirtyRef.current = sharesDirty;
  }, [sharesDirty]);

  // Keep callback refs stable so parent re-renders never trigger redundant GET /api/goals loops.
  const onToastRef = useRef(onToast);
  const onOverviewChangedRef = useRef(onOverviewChanged);
  useEffect(() => {
    onToastRef.current = onToast;
  }, [onToast]);
  useEffect(() => {
    onOverviewChangedRef.current = onOverviewChanged;
  }, [onOverviewChanged]);

  const loadOverview = useCallback(async () => {
    if (!connected) return;
    setLoading(true);
    try {
      const res = await bridgeApi.getGoalsOverview(7);
      if (!res?.overview) throw new Error("the server sent no goals overview");
      setOverview(res.overview);
      setLoadError(null);
      setPolicyDraft(res.overview.config);
      if (!sharesDirtyRef.current) {
        const nextShares: Record<string, number> = {};
        const nextProfiles: Record<string, ProjectQuotaProfileDto> = {};
        for (const alloc of res.overview.project_allocations ?? []) {
          nextShares[alloc.project_id] = Number(
            (alloc.configured_share_percent ?? alloc.effective_target_percent).toFixed(1)
          );
          nextProfiles[alloc.project_id] = {
            absorption: alloc.absorption ?? "standard",
            emphasis: alloc.emphasis ?? "",
            allow_specialist_when_queued: alloc.allow_specialist_when_queued ?? true,
          };
        }
        setShareDraft(nextShares);
        setProfileDraft(nextProfiles);
      }
      onOverviewChangedRef.current?.(res.overview);
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : String(e));
      onToastRef.current(`Failed to load Global Goals: ${String(e)}`);
    } finally {
      setLoading(false);
    }
  }, [connected]);

  useEffect(() => {
    void loadOverview();
  }, [loadOverview, refreshVersion]);

  const pendingDispatches = (overview?.dispatches ?? []).filter(
    (d) => d.status === "pending_veto" || d.status === "awaiting_approval"
  );
  const allDrains: QuotaDrainCampaignDto[] = overview?.quota_drains ?? [];
  const activeDrains = allDrains.filter((d) => d.status === "active");
  const recentDrains = allDrains.filter((d) => d.status !== "active");

  useEffect(() => {
    if (pendingDispatches.length === 0 && activeDrains.length === 0) return;
    const t = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(t);
  }, [pendingDispatches.length, activeDrains.length]);

  const handleStartDrain = async (e: React.FormEvent) => {
    e.preventDefault();
    const notice = drainNoticeText.trim();
    const resetVal = drainResetAt.trim();
    if (!notice && !resetVal) {
      onToast("Enter a reset time (e.g. `Dec 25 21:00 UTC` or `in 3h`) or paste a reset notice.");
      return;
    }
    setSavingDrain(true);
    try {
      const targets = drainProjects
        .split(",")
        .map((s) => s.trim())
        .filter((s) => s.length > 0 && s !== "*");
      const res = await bridgeApi.ingestQuotaResetNotice({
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
        source_label: "studio",
      });
      onToast(`Started drain: ${res.drain.title}`);
      setDrainNoticeText("");
      setDrainResetAt("");
      setDrainDirective("");
      setDrainProjects("");
      setShowDrainForm(false);
      await loadOverview();
    } catch (err) {
      onToast(`Start quota drain failed: ${String(err)}`);
    } finally {
      setSavingDrain(false);
    }
  };

  const handleCancelDrain = async (d: QuotaDrainCampaignDto) => {
    try {
      await bridgeApi.cancelQuotaDrain(d.id, "Stopped from Studio Goals panel");
      onToast(`Stopped drain "${d.title}"`);
      await loadOverview();
    } catch (err) {
      onToast(`Stop drain failed: ${String(err)}`);
    }
  };

  const handleDeleteDrain = async (d: QuotaDrainCampaignDto) => {
    try {
      await bridgeApi.deleteQuotaDrain(d.id);
      onToast(`Deleted drain "${d.title}"`);
      await loadOverview();
    } catch (err) {
      onToast(`Delete drain failed: ${String(err)}`);
    }
  };

  const resetForm = () => {
    setEditingGoalId(null);
    setTitle("");
    setDescription("");
    setKind("evergreen");
    setPriority(10);
    setTargetScope("*");
    setPreferredProviders([]);
    setAutonomy("immediate");
    setCooldownMins(30);
  };

  const openEditGoal = (g: GlobalGoalDto) => {
    setEditingGoalId(g.id);
    setTitle(g.title);
    setDescription(g.description);
    setKind(g.kind);
    setPriority(g.priority);
    setTargetScope(
      g.target_projects.length === 0 ? "*" : g.target_projects.join(", ")
    );
    setPreferredProviders(g.preferred_providers ?? []);
    setAutonomy(g.autonomy);
    setCooldownMins(Math.max(1, Math.round((g.cooldown_secs || 1800) / 60)));
    setShowCreateForm(true);
  };

  const handleSaveGoal = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!title.trim()) return;
    setSavingGoal(true);
    try {
      const existing = editingGoalId
        ? overview?.goals.find((g) => g.id === editingGoalId)
        : undefined;
      const targets = targetScope
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      const nowIso = new Date().toISOString();
      const payload: GlobalGoalDto = {
        id: existing?.id ?? "",
        title: title.trim(),
        description: description.trim(),
        kind,
        status: existing?.status ?? "active",
        priority,
        target_projects: targets.length > 0 ? targets : ["*"],
        excluded_projects: existing?.excluded_projects ?? [],
        preferred_providers: preferredProviders,
        preferred_harnesses: existing?.preferred_harnesses ?? [],
        autonomy,
        cooldown_secs: Math.max(60, cooldownMins * 60),
        last_dispatched_at: existing?.last_dispatched_at ?? null,
        dispatch_count: existing?.dispatch_count ?? 0,
        completed_count: existing?.completed_count ?? 0,
        vetoed_count: existing?.vetoed_count ?? 0,
        progress_notes: existing?.progress_notes ?? [],
        created_at: existing?.created_at ?? nowIso,
        updated_at: nowIso,
      };
      await bridgeApi.upsertGlobalGoal(payload);
      onToast(editingGoalId ? "Updated Global Goal" : "Created Global Goal");
      resetForm();
      setShowCreateForm(false);
      await loadOverview();
    } catch (err) {
      onToast(`Save goal failed: ${String(err)}`);
    } finally {
      setSavingGoal(false);
    }
  };

  const handleSetGoalStatus = async (
    g: GlobalGoalDto,
    status: GlobalGoalDto["status"]
  ) => {
    try {
      await bridgeApi.upsertGlobalGoal({ ...g, status });
      onToast(`Goal "${g.title}" -> ${status}`);
      await loadOverview();
    } catch (err) {
      onToast(`Update status failed: ${String(err)}`);
    }
  };

  const handleDeleteGoal = async (g: GlobalGoalDto) => {
    try {
      await bridgeApi.deleteGlobalGoal(g.id);
      onToast(`Deleted Global Goal "${g.title}"`);
      await loadOverview();
    } catch (err) {
      onToast(`Delete failed: ${String(err)}`);
    }
  };

  const handleVeto = async (d: GoalDispatchDto) => {
    try {
      await bridgeApi.vetoGoalDispatch(d.id, "Stopped from Studio Goals panel");
      onToast(`Stopped "${d.title}" before dispatch`);
      await loadOverview();
    } catch (err) {
      onToast(`Veto failed: ${String(err)}`);
    }
  };

  const handleRunNow = async (d: GoalDispatchDto) => {
    try {
      await bridgeApi.executeGoalDispatchNow(d.id);
      onToast(`Dispatched "${d.title}" to ${d.project_id}`);
      await loadOverview();
    } catch (err) {
      onToast(`Run now failed: ${String(err)}`);
    }
  };

  const handleSweep = async (force: boolean) => {
    setSweeping(true);
    try {
      const res = await bridgeApi.triggerGoalDirectorSweep("studio_manual_sweep", force);
      const summary =
        typeof res?.result?.summary === "string"
          ? res.result.summary
          : typeof res?.result?.reason === "string"
          ? res.result.reason
          : "Goal Director sweep completed";
      onToast(summary.slice(0, 140));
      await loadOverview();
    } catch (err) {
      onToast(`Sweep failed: ${String(err)}`);
    } finally {
      setSweeping(false);
    }
  };

  const handleSavePolicy = async () => {
    if (!policyDraft) return;
    setSavingPolicy(true);
    try {
      await bridgeApi.updateGoalDirectorConfig(policyDraft);
      onToast("Updated Goal Director policy");
      await loadOverview();
    } catch (err) {
      onToast(`Update policy failed: ${String(err)}`);
    } finally {
      setSavingPolicy(false);
    }
  };

  const allocations: ProjectQuotaAllocationInsightDto[] = overview?.project_allocations ?? [];

  const handleShareChange = (projectId: string, value: number) => {
    const clamped = Math.max(0, Math.min(100, Number.isFinite(value) ? value : 0));
    setShareDraft((prev) => ({ ...prev, [projectId]: Math.round(clamped * 10) / 10 }));
    setSharesDirty(true);
  };

  const handleProfileChange = (
    projectId: string,
    patch: Partial<ProjectQuotaProfileDto>
  ) => {
    setProfileDraft((prev) => {
      const existing = prev[projectId] ?? {
        absorption: "standard" as ProjectQuotaAbsorption,
        emphasis: "",
        allow_specialist_when_queued: true,
      };
      return {
        ...prev,
        [projectId]: { ...existing, ...patch },
      };
    });
    setSharesDirty(true);
  };

  const handleNormalizeShares = () => {
    if (allocations.length === 0) return;
    const vals = allocations.map((a) => Math.max(0, shareDraft[a.project_id] ?? a.effective_target_percent));
    const sum = vals.reduce((acc, v) => acc + v, 0);
    const next: Record<string, number> = {};
    if (sum <= 0) {
      const eq = Math.round((1000 / allocations.length)) / 10;
      allocations.forEach((a) => {
        next[a.project_id] = eq;
      });
    } else {
      let running = 0;
      allocations.forEach((a, idx) => {
        if (idx === allocations.length - 1) {
          next[a.project_id] = Math.max(0, Math.round((100 - running) * 10) / 10);
        } else {
          const norm = Math.round(((vals[idx] / sum) * 100) * 10) / 10;
          next[a.project_id] = norm;
          running += norm;
        }
      });
    }
    setShareDraft(next);
    setSharesDirty(true);
  };

  const handleEqualSplitShares = async () => {
    if (!overview) return;
    setSavingShares(true);
    try {
      await bridgeApi.updateGoalDirectorConfig({
        ...overview.config,
        project_quota_shares: {},
      });
      setSharesDirty(false);
      sharesDirtyRef.current = false;
      onToast("Reset project quota priorities to equal soft split");
      await loadOverview();
    } catch (err) {
      onToast(`Reset shares failed: ${String(err)}`);
    } finally {
      setSavingShares(false);
    }
  };

  const handleSaveShares = async () => {
    if (!overview) return;
    setSavingShares(true);
    try {
      const cleaned: Record<string, number> = {};
      const cleanedProfiles: Record<string, ProjectQuotaProfileDto> = {};
      for (const a of allocations) {
        const raw = shareDraft[a.project_id] ?? a.effective_target_percent;
        cleaned[a.project_id] = Math.max(0, Math.min(100, Math.round(raw * 10) / 10));
        const prof = profileDraft[a.project_id] ?? {
          absorption: a.absorption ?? "standard",
          emphasis: a.emphasis ?? "",
          allow_specialist_when_queued: a.allow_specialist_when_queued ?? true,
        };
        cleanedProfiles[a.project_id] = {
          absorption: prof.absorption ?? "standard",
          emphasis: (prof.emphasis ?? "").trim(),
          allow_specialist_when_queued: prof.allow_specialist_when_queued ?? true,
        };
      }
      await bridgeApi.updateGoalDirectorConfig({
        ...overview.config,
        project_quota_shares: cleaned,
        project_quota_profiles: cleanedProfiles,
      });
      setSharesDirty(false);
      sharesDirtyRef.current = false;
      onToast("Saved project quota priorities & absorption profiles");
      await loadOverview();
    } catch (err) {
      onToast(`Save shares failed: ${String(err)}`);
    } finally {
      setSavingShares(false);
    }
  };

  const handleMoveFocusOrder = async (
    orderedIds: string[],
    index: number,
    delta: -1 | 1
  ) => {
    const target = index + delta;
    if (target < 0 || target >= orderedIds.length) return;
    const next = [...orderedIds];
    const [moved] = next.splice(index, 1);
    next.splice(target, 0, moved);
    setSavingFocusOrder(true);
    try {
      await bridgeApi.setProjectFocusOrder(next);
      onToast(`Updated focus priority: ${moved} → #${target + 1}`);
      await loadOverview();
    } catch (err) {
      onToast(`Update focus order failed: ${String(err)}`);
    } finally {
      setSavingFocusOrder(false);
    }
  };

  const toggleProviderPref = (prov: string) => {
    setPreferredProviders((prev) =>
      prev.includes(prov) ? prev.filter((p) => p !== prov) : [...prev, prov]
    );
  };

  const goals = overview?.goals ?? [];
  const pace = overview?.analytics?.pace_insights ?? [];
  const modelDaily = overview?.analytics?.model_daily ?? [];
  const recentDispatches = (overview?.dispatches ?? []).filter(
    (d) => d.status !== "pending_veto" && d.status !== "awaiting_approval"
  );

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
      {/* Header / Status card */}
      <div className="card">
        <div className="card-title">
          <span>Global Goals &amp; Quota Strategist</span>
          <div style={{ display: "flex", gap: 6 }}>
            <button
              type="button"
              className="pill-btn"
              onClick={onFocusGoalDirectorOnMap}
              title="Focus Goal Director & Quota Strategist stations on the 3D Iso floor"
            >
              Locate on Map
            </button>
            <button
              type="button"
              className="pill-btn"
              disabled={!connected || loading}
              onClick={() => void loadOverview()}
              title="Refresh Global Goals and Quota Strategist"
              aria-label="Refresh Global Goals and Quota Strategist"
            >
              {loading ? "…" : "↻"}
            </button>
          </div>
        </div>
        <p style={{ margin: "0 0 8px", fontSize: 11, color: "#475569" }}>
          <strong>Goal Director</strong> manages Global Goals while <strong>Quota Strategist</strong>{" "}
          tunes weekly pacing curves, per-project absorption sinks, and QA / research / review dispatches.
        </p>
        {overview && (
          <div style={{ display: "flex", flexWrap: "wrap", gap: 6, marginBottom: 8, fontSize: 11 }}>
            <span
              className="badge"
              style={{
                background: overview.config.enabled ? "#dcfce7" : "#f1f5f9",
                color: overview.config.enabled ? "#166534" : "#475569",
              }}
            >
              Autopilot: {overview.config.enabled ? "ON" : "PAUSED"}
            </span>
            <span
              className="badge"
              style={{
                background:
                  (overview.config.pacing_mode ?? "reset_ratio_ramp") === "reset_ratio_ramp"
                    ? "#ccfbf1"
                    : "#e0e7ff",
                color:
                  (overview.config.pacing_mode ?? "reset_ratio_ramp") === "reset_ratio_ramp"
                    ? "#0f766e"
                    : "#3730a3",
              }}
            >
              {(overview.config.pacing_mode ?? "reset_ratio_ramp") === "reset_ratio_ramp"
                ? `Reset Ramp (${overview.config.cram_window_hours ?? 36}h · ${(
                    overview.config.ramp_speed_multiplier ?? 1.0
                  ).toFixed(2)}x)`
                : `Steady Daily${
                    typeof overview.config.daily_target_percent === "number"
                      ? ` (${overview.config.daily_target_percent}%/d)`
                      : " (auto)"
                  }`}
            </span>
            <span
              className="badge"
              style={{
                background: overview.cluster_idle ? "#e0f2fe" : "#fef3c7",
                color: overview.cluster_idle ? "#075985" : "#92400e",
              }}
            >
              {overview.cluster_idle
                ? `Idle (${fmtSecs(overview.idle_secs)})`
                : `Active (${overview.active_builders_count} builders)`}
            </span>
            <span className="badge">
              Veto: {fmtSecs(overview.config.veto_window_secs)}
            </span>
            <span className="badge">
              Floor:{" "}
              {(overview.config.pacing_mode ?? "reset_ratio_ramp") === "reset_ratio_ramp"
                ? `${Math.round(overview.config.reserve_floor_percent)}%→${Math.round(
                    overview.config.final_reserve_floor_percent ?? 5
                  )}%@${overview.config.target_landing_buffer_hours ?? 2}h`
                : `${Math.round(overview.config.reserve_floor_percent)}%`}
            </span>
            {activeDrains.length > 0 && (
              <span
                className="badge"
                style={{ background: "#fee2e2", color: "#b91c1c", fontWeight: 700 }}
              >
                🔥 {activeDrains.length} Active {activeDrains.length === 1 ? "Drain" : "Drains"}
              </span>
            )}
          </div>
        )}
        {overview?.config.last_decision_summary && (() => {
          const fullDecision = sanitizePromptCachePercentages(
            overview.config.last_decision_summary
          );
          const isLong = fullDecision.length > 220;
          const shownDecision =
            isLong && !latestDecisionExpanded
              ? truncatePreview(fullDecision, 220)
              : fullDecision;
          return (
            <div
              className="wb-latest-decision-box"
              title={fullDecision}
            >
              <strong>Latest decision:</strong>{" "}
              {renderInlineDecisionMarkdown(shownDecision)}
              {isLong && (
                <button
                  type="button"
                  className="btn-ghost-xs wb-inline-expand-btn"
                  aria-expanded={latestDecisionExpanded}
                  onClick={() => setLatestDecisionExpanded((v) => !v)}
                >
                  {latestDecisionExpanded ? "Show less" : "Show full"}
                </button>
              )}
            </div>
          );
        })()}
        <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
          <button
            type="button"
            className="primary-btn"
            style={{ fontSize: 11, padding: "5px 10px" }}
            disabled={!connected}
            onClick={() => {
              resetForm();
              setShowCreateForm((v) => !v);
            }}
          >
            {showCreateForm ? "Close Form" : "+ New Global Goal"}
          </button>
          <button
            type="button"
            className="pill-btn"
            style={{
              borderColor: showDrainForm ? "#dc2626" : "#f97316",
              color: showDrainForm ? "#b91c1c" : "#c2410c",
              fontWeight: 600,
            }}
            disabled={!connected}
            onClick={() => setShowDrainForm((v) => !v)}
            title="Schedule an incoming provider quota reset and drain remaining usage immediately via Quota Strategist dispatches"
          >
            {showDrainForm ? "Close Drain" : "🔥 Drain Before Reset"}
          </button>
          <button
            type="button"
            className="pill-btn"
            disabled={!connected || sweeping}
            onClick={() => void handleSweep(true)}
            title="Ask the Goal Director AI to evaluate current quotas, daily usage, and goals right now"
          >
            {sweeping ? "Evaluating…" : "⚡ Evaluate Now"}
          </button>
        </div>
      </div>

      {/* Start Incoming-Reset Quota Drain Form */}
      {showDrainForm && (
        <form
          className="card"
          style={{ borderColor: "#fb923c", background: "rgba(255, 247, 237, 0.7)" }}
          onSubmit={(e) => void handleStartDrain(e)}
        >
          <div className="card-title" style={{ color: "#9a3412" }}>
            <span>🔥 Start Incoming-Reset Quota Drain</span>
          </div>
          <p style={{ margin: "0 0 8px", fontSize: 11, color: "#7c2d12" }}>
            Starts draining immediately via <strong>Quota Strategist dispatches</strong> (PM briefs,
            QA passes, specialists) — project coding builder assignments stay untouched. Stops
            automatically at reset, target floor, or if an early provider reset is detected.
          </p>
          <div style={{ display: "flex", flexDirection: "column", gap: 7, fontSize: 11.5 }}>
            <input
              type="text"
              placeholder="Paste reset notice (optional, e.g. Codex will reset by Dec 25 21:00 UTC)"
              value={drainNoticeText}
              onChange={(e) => setDrainNoticeText(e.target.value)}
            />
            <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 6 }}>
              <label>
                Provider Pool
                <select
                  value={drainProvider}
                  onChange={(e) => setDrainProvider(e.target.value)}
                  style={{ width: "100%", marginTop: 2 }}
                >
                  <option value="openai-codex">OpenAI Codex</option>
                  <option value="anthropic-claude">Anthropic Claude</option>
                  <option value="google-ai-ultra">Google AI Ultra (Gemini)</option>
                  <option value="antigravity-3p">Antigravity 3P (Claude/GPT)</option>
                  <option value="google-ai-ultra-external">Google AI Ultra External (Pi)</option>
                  <option value="auto">Auto-detect from notice</option>
                </select>
              </label>
              <label>
                Reset Time (UTC or relative)
                <input
                  type="text"
                  placeholder="Dec 25 21:00 UTC or in 3h"
                  value={drainResetAt}
                  onChange={(e) => setDrainResetAt(e.target.value)}
                  style={{ width: "100%", marginTop: 2 }}
                />
              </label>
            </div>
            <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 6 }}>
              <label>
                Burn Strategy
                <select
                  value={drainMode}
                  onChange={(e) => setDrainMode(e.target.value as QuotaDrainMode)}
                  style={{ width: "100%", marginTop: 2 }}
                >
                  <option value="priorities">Priorities (things that need to get done)</option>
                  <option value="directed">Directed (specific projects / focus)</option>
                </select>
              </label>
              <label>
                Target Projects (optional, comma-separated)
                <input
                  type="text"
                  placeholder="* (all eligible) or world-economy, anvil-agents"
                  value={drainProjects}
                  onChange={(e) => setDrainProjects(e.target.value)}
                  style={{ width: "100%", marginTop: 2 }}
                />
              </label>
            </div>
            <textarea
              rows={2}
              placeholder="Optional burn directive (e.g. Hammer live globe QA and audit flaky auth tests)"
              value={drainDirective}
              onChange={(e) => setDrainDirective(e.target.value)}
            />
            <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr 1fr", gap: 6 }}>
              <label>
                Target Floor %
                <input
                  type="number"
                  min={0}
                  max={50}
                  step={1}
                  value={drainFloorPct}
                  onChange={(e) => setDrainFloorPct(Number(e.target.value))}
                  style={{ width: "100%", marginTop: 2 }}
                />
              </label>
              <label>
                5h Guard Floor %
                <input
                  type="number"
                  min={0}
                  max={50}
                  step={1}
                  value={drainBurstFloorPct}
                  onChange={(e) => setDrainBurstFloorPct(Number(e.target.value))}
                  style={{ width: "100%", marginTop: 2 }}
                />
              </label>
              <label>
                Parallel Slots
                <input
                  type="number"
                  min={1}
                  max={6}
                  step={1}
                  value={drainMaxSlots}
                  onChange={(e) => setDrainMaxSlots(Number(e.target.value))}
                  style={{ width: "100%", marginTop: 2 }}
                />
              </label>
            </div>
            <div style={{ display: "flex", gap: 6, justifyContent: "flex-end" }}>
              <button
                type="button"
                className="pill-btn"
                onClick={() => setShowDrainForm(false)}
              >
                Cancel
              </button>
              <button
                type="submit"
                className="primary-btn"
                style={{ fontSize: 11, padding: "5px 12px", background: "#ea580c" }}
                disabled={savingDrain}
              >
                {savingDrain ? "Starting…" : "🔥 Start Draining Now"}
              </button>
            </div>
          </div>
        </form>
      )}

      {/* Active & Recent Quota Drain Campaigns */}
      {(activeDrains.length > 0 || recentDrains.length > 0) && (
        <div
          className="card"
          style={
            activeDrains.length > 0
              ? { borderColor: "#f97316", background: "rgba(255, 247, 237, 0.55)" }
              : undefined
          }
        >
          <div className="card-title">
            <span style={{ color: activeDrains.length > 0 ? "#9a3412" : undefined }}>
              🔥 Quota Drain Campaigns ({activeDrains.length} active)
            </span>
            {recentDrains.length > 0 && (
              <button
                type="button"
                className="mini-btn"
                onClick={() => setShowDrainHistory((v) => !v)}
              >
                {showDrainHistory
                  ? "Hide History"
                  : `History (${recentDrains.length})`}
              </button>
            )}
          </div>
          {activeDrains.map((d) => {
            const remSecs = Math.max(0, Math.floor((Date.parse(d.reset_at) - nowMs) / 1000));
            return (
              <div
                key={d.id}
                style={{
                  border: "1px solid #fb923c",
                  background: "#fff7ed",
                  borderRadius: 8,
                  padding: 8,
                  marginBottom: 6,
                  fontSize: 11.5,
                }}
              >
                <div
                  style={{
                    display: "flex",
                    justifyContent: "space-between",
                    alignItems: "center",
                    gap: 6,
                    marginBottom: 4,
                  }}
                >
                  <strong style={{ color: "#7c2d12" }}>{d.title}</strong>
                  <span
                    className="badge"
                    style={{ background: "#fed7aa", color: "#9a3412", fontWeight: 700 }}
                  >
                    resets in {fmtSecs(remSecs)}
                  </span>
                </div>
                <div
                  style={{
                    display: "flex",
                    flexWrap: "wrap",
                    gap: 5,
                    fontSize: 10.5,
                    color: "#7c2d12",
                    marginBottom: 4,
                  }}
                >
                  <span className="badge">{d.provider}</span>
                  <span className="badge">
                    {d.mode === "directed" ? "Directed" : "Priorities"}
                  </span>
                  <span className="badge">
                    floor {d.target_floor_percent}% · {d.max_concurrent_runs} slots
                  </span>
                  <span className="badge">{d.dispatches_staged} dispatches</span>
                  {typeof d.last_remaining_percent === "number" && (
                    <span className="badge">
                      {typeof d.initial_remaining_percent === "number"
                        ? `${d.initial_remaining_percent.toFixed(0)}% → ${d.last_remaining_percent.toFixed(0)}% left`
                        : `${d.last_remaining_percent.toFixed(0)}% left`}
                    </span>
                  )}
                </div>
                {d.target_projects && d.target_projects.length > 0 && (
                  <div style={{ fontSize: 10.5, color: "#475569", marginBottom: 3 }}>
                    <strong>Targets:</strong> {d.target_projects.join(", ")}
                  </div>
                )}
                {d.focus_directive && (
                  <div style={{ fontSize: 11, color: "#334155", marginBottom: 5 }}>
                    {d.focus_directive}
                  </div>
                )}
                <div style={{ display: "flex", gap: 6, justifyContent: "space-between", alignItems: "center" }}>
                  <span style={{ fontSize: 10, color: "#64748b" }}>
                    Reset: {new Date(d.reset_at).toUTCString().replace("GMT", "UTC")}
                    {d.source_label ? ` · via ${d.source_label}` : ""}
                  </span>
                  <button
                    type="button"
                    className="mini-btn"
                    style={{ borderColor: "#dc2626", color: "#b91c1c" }}
                    onClick={() => void handleCancelDrain(d)}
                  >
                    Stop Drain
                  </button>
                </div>
              </div>
            );
          })}
          {showDrainHistory &&
            recentDrains.map((d) => (
              <div
                key={d.id}
                style={{
                  border: "1px solid #e2e8f0",
                  background: "#f8fafc",
                  borderRadius: 7,
                  padding: "6px 8px",
                  marginBottom: 5,
                  fontSize: 11,
                }}
              >
                <div style={{ display: "flex", justifyContent: "space-between", gap: 6 }}>
                  <span>
                    <strong>{d.title}</strong> ({d.provider} · {d.dispatches_staged} dispatches)
                  </span>
                  <div style={{ display: "flex", gap: 5, alignItems: "center" }}>
                    <span className="badge">{d.status}</span>
                    <button
                      type="button"
                      className="mini-btn"
                      onClick={() => void handleDeleteDrain(d)}
                    >
                      ✕
                    </button>
                  </div>
                </div>
                {d.resolution_note && (
                  <div className="goal-resolution-note" style={{ fontSize: 10, marginTop: 2 }}>
                    {d.resolution_note}
                  </div>
                )}
              </div>
            ))}
        </div>
      )}

      {/* Pending Pre-Flight Veto Queue */}
      {pendingDispatches.length > 0 && (
        <div
          className="card"
          style={{
            borderColor: "#f59e0b",
            background: "rgba(254, 243, 199, 0.45)",
          }}
        >
          <div className="card-title" style={{ color: "#92400e" }}>
            <span>⏱ Pre-Flight Veto Queue ({pendingDispatches.length})</span>
          </div>
          {pendingDispatches.map((d) => (
            <div
              key={d.id}
              style={{
                border: "1px solid #fbbf24",
                background: "#fffbeb",
                borderRadius: 8,
                padding: 8,
                marginBottom: 6,
                fontSize: 11.5,
              }}
            >
              <div
                style={{
                  display: "flex",
                  justifyContent: "space-between",
                  alignItems: "center",
                  gap: 6,
                  marginBottom: 4,
                }}
              >
                <strong>
                  {d.title} → <code>{d.project_id}</code>
                </strong>
                <span
                  style={{
                    fontFamily: "monospace",
                    fontWeight: 700,
                    color: "#b45309",
                    background: "#fef3c7",
                    padding: "2px 6px",
                    borderRadius: 99,
                  }}
                >
                  {d.status === "pending_veto"
                    ? `Starts in ${fmtCountdown(d.execute_at, nowMs)}`
                    : "Awaiting approval"}
                </span>
              </div>
              <div style={{ color: "#475569", marginBottom: 4, display: "flex", flexWrap: "wrap", gap: 4, alignItems: "center" }}>
                <span
                  className="badge"
                  style={{
                    background:
                      d.dispatch_mode === "qa_pass"
                        ? "#ede9fe"
                        : d.dispatch_mode === "specialist_run"
                        ? "#ccfbf1"
                        : "#f1f5f9",
                    color:
                      d.dispatch_mode === "qa_pass"
                        ? "#5b21b6"
                        : d.dispatch_mode === "specialist_run"
                        ? "#0f766e"
                        : "#334155",
                    fontSize: 10,
                  }}
                >
                  {d.dispatch_mode === "qa_pass"
                    ? `QA Pass · ${d.target_agent_profile_id ?? "human-trier"}`
                    : d.dispatch_mode === "specialist_run"
                    ? `Specialist · ${d.target_agent_profile_id ?? "agent"}`
                    : "PM Review Brief"}
                </span>
                {d.entropy_posture && (
                  <span className="badge" style={{ fontSize: 10 }}>
                    {d.entropy_posture}
                  </span>
                )}
                <span>
                  Goal: <strong>{d.goal_title}</strong> · {d.provider} → <code>{d.required_harness}</code>
                  {typeof d.remaining_percent_at_plan === "number"
                    ? ` (${Math.round(d.remaining_percent_at_plan)}% left)`
                    : ""}
                </span>
              </div>
              <div style={{ color: "#334155", marginBottom: 6 }}>
                {sanitizePromptCachePercentages(d.rationale)}
              </div>
              <div style={{ display: "flex", gap: 6 }}>
                <button
                  type="button"
                  className="mini-btn"
                  style={{ borderColor: "#dc2626", color: "#b91c1c" }}
                  onClick={() => void handleVeto(d)}
                >
                  Stop / Veto
                </button>
                <button
                  type="button"
                  className="mini-btn"
                  style={{ borderColor: "#059669", color: "#047857" }}
                  onClick={() => void handleRunNow(d)}
                >
                  Run Now
                </button>
              </div>
            </div>
          ))}
        </div>
      )}

      {/* Create / Edit Goal Form */}
      {showCreateForm && (
        <form className="card" onSubmit={(e) => void handleSaveGoal(e)}>
          <div className="card-title">
            <span>{editingGoalId ? "Edit Global Goal" : "New Global Goal"}</span>
          </div>
          <div style={{ display: "flex", flexDirection: "column", gap: 7, fontSize: 11.5 }}>
            <input
              type="text"
              placeholder="Goal title (e.g. Continuous Code & Docs Review)"
              value={title}
              onChange={(e) => setTitle(e.target.value)}
              required
            />
            <textarea
              rows={3}
              placeholder="Criteria, focus areas, or instructions (e.g. Randomly pick untested modules, stale docs, or rough UX spots across projects and propose/implement clean improvements)"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
            />
            <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 6 }}>
              <label>
                Kind
                <select
                  value={kind}
                  onChange={(e) => setKind(e.target.value as GlobalGoalKind)}
                  style={{ width: "100%", marginTop: 2 }}
                >
                  <option value="evergreen">Evergreen (ongoing)</option>
                  <option value="milestone">Milestone (finite target)</option>
                </select>
              </label>
              <label>
                Autonomy
                <select
                  value={autonomy}
                  onChange={(e) => setAutonomy(e.target.value as GoalAutonomyMode)}
                  style={{ width: "100%", marginTop: 2 }}
                >
                  <option value="immediate">Immediate (unattended)</option>
                  <option value="pre_flight_veto">Pre-flight notice + veto timer</option>
                  <option value="propose_only">Propose only (manual Run Now)</option>
                </select>
              </label>
            </div>
            <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 6 }}>
              <label>
                Priority
                <input
                  type="number"
                  value={priority}
                  onChange={(e) => setPriority(Number(e.target.value) || 0)}
                  style={{ width: "100%", marginTop: 2 }}
                />
              </label>
              <label>
                Cooldown (mins)
                <input
                  type="number"
                  min={1}
                  value={cooldownMins}
                  onChange={(e) => setCooldownMins(Math.max(1, Number(e.target.value) || 30))}
                  style={{ width: "100%", marginTop: 2 }}
                />
              </label>
            </div>
            <label>
              Target Projects (<code>*</code> for all, or comma-separated IDs:{" "}
              {projects.map((p) => p.project.id).join(", ") || "none"})
              <input
                type="text"
                value={targetScope}
                onChange={(e) => setTargetScope(e.target.value)}
                style={{ width: "100%", marginTop: 2 }}
              />
            </label>
            <div>
              <div style={{ marginBottom: 3 }}>Preferred Quota Pools (optional — empty = any):</div>
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                {[
                  { id: "google-ai-ultra", label: "Antigravity · Gemini" },
                  { id: "antigravity-3p", label: "Antigravity · Claude & GPT" },
                  { id: "google-ai-ultra-external", label: "Google AI Ultra · External (Pi)" },
                  { id: "openai-codex", label: "OpenAI Codex" },
                  { id: "anthropic-claude", label: "Anthropic Claude" },
                ].map((prov) => (
                  <label key={prov.id} style={{ display: "inline-flex", alignItems: "center", gap: 4 }}>
                    <input
                      type="checkbox"
                      checked={preferredProviders.includes(prov.id)}
                      onChange={() => toggleProviderPref(prov.id)}
                    />
                    <span>{prov.label}</span>
                  </label>
                ))}
              </div>
            </div>
            <div style={{ display: "flex", gap: 6, marginTop: 4 }}>
              <button type="submit" className="primary-btn" disabled={savingGoal}>
                {savingGoal ? "Saving…" : editingGoalId ? "Save Changes" : "Create Goal"}
              </button>
              <button
                type="button"
                className="pill-btn"
                onClick={() => {
                  resetForm();
                  setShowCreateForm(false);
                }}
              >
                Cancel
              </button>
            </div>
          </div>
        </form>
      )}

      {/* Global Goals List */}
      <div className="card">
        <div className="card-title">
          <span>Global Goals ({overview ? goals.length : "—"})</span>
        </div>
        {!overview ? (
          connected && loadError && !loading ? (
            <div role="alert" style={{ fontSize: 11.5, color: "#991b1b" }}>
              Couldn&apos;t load Global Goals: {loadError}{" "}
              <button type="button" className="mini-btn" onClick={() => void loadOverview()}>
                Try again
              </button>
            </div>
          ) : (
            <div role="status" style={{ fontSize: 11.5, color: "#64748b" }}>
              {connected ? "Loading Global Goals…" : "Waiting for the Studio server…"}
            </div>
          )
        ) : goals.length === 0 ? (
          <div style={{ fontSize: 11.5, color: "#64748b" }}>
            No Global Goals yet. Add a Milestone or Evergreen goal (like random code/docs review
            when idle) — or just ask in Chat!
          </div>
        ) : (
          <div style={{ display: "flex", flexDirection: "column", gap: 7 }}>
            {goals.map((g) => {
              const expanded = expandedGoalId === g.id;
              return (
                <div
                  key={g.id}
                  style={{
                    border: "1px solid #e2e8f0",
                    borderRadius: 8,
                    padding: 8,
                    background: g.status === "active" ? "#fff" : "#f8fafc",
                    fontSize: 11.5,
                  }}
                >
                  <div
                    style={{
                      display: "flex",
                      justifyContent: "space-between",
                      alignItems: "center",
                      gap: 6,
                    }}
                  >
                    <strong>{g.title}</strong>
                    <span className="badge">
                      {g.status} · {g.kind} · p={g.priority}
                    </span>
                  </div>
                  {g.description && (
                    <div style={{ color: "#475569", marginTop: 3 }}>{g.description}</div>
                  )}
                  <div
                    style={{
                      display: "flex",
                      flexWrap: "wrap",
                      gap: 6,
                      marginTop: 5,
                      fontSize: 10.5,
                      color: "#64748b",
                    }}
                  >
                    <span>
                      scope:{" "}
                      <code>
                        {g.target_projects.length === 0 ? "*" : g.target_projects.join(",")}
                      </code>
                    </span>
                    <span>autonomy: {g.autonomy}</span>
                    <span>
                      runs: {g.dispatch_count} · done: {g.completed_count} · vetoed:{" "}
                      {g.vetoed_count}
                    </span>
                  </div>
                  <div style={{ display: "flex", gap: 5, flexWrap: "wrap", marginTop: 6 }}>
                    <button
                      type="button"
                      className="mini-btn"
                      onClick={() => openEditGoal(g)}
                    >
                      Edit
                    </button>
                    {g.status === "active" ? (
                      <button
                        type="button"
                        className="mini-btn"
                        onClick={() => void handleSetGoalStatus(g, "paused")}
                      >
                        Pause
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="mini-btn"
                        onClick={() => void handleSetGoalStatus(g, "active")}
                      >
                        Activate
                      </button>
                    )}
                    {g.status !== "achieved" && g.kind === "milestone" && (
                      <button
                        type="button"
                        className="mini-btn"
                        onClick={() => void handleSetGoalStatus(g, "achieved")}
                      >
                        Mark Achieved
                      </button>
                    )}
                    {(g.progress_notes?.length ?? 0) > 0 && (
                      <button
                        type="button"
                        className="mini-btn"
                        onClick={() => setExpandedGoalId(expanded ? null : g.id)}
                      >
                        {expanded
                          ? "Hide Log"
                          : `Log (${g.progress_notes?.length ?? 0})`}
                      </button>
                    )}
                    <button
                      type="button"
                      className="mini-btn"
                      style={{ color: "#b91c1c" }}
                      onClick={() => void handleDeleteGoal(g)}
                    >
                      Delete
                    </button>
                  </div>
                  {expanded && g.progress_notes && g.progress_notes.length > 0 && (
                    <div
                      style={{
                        marginTop: 6,
                        paddingTop: 6,
                        borderTop: "1px solid #e2e8f0",
                        display: "flex",
                        flexDirection: "column",
                        gap: 4,
                        fontSize: 10.5,
                      }}
                    >
                      <PagedRows
                        items={[...g.progress_notes].reverse()}
                        pageSize={8}
                        noun="log entries, newest first"
                      >
                        {(n) => (
                          <div key={n.id} className="goal-log-row">
                            <time dateTime={n.timestamp} title={n.timestamp}>
                              {fmtLogTime(n.timestamp)}
                            </time>{" "}
                            <strong>[{n.kind}]</strong> {n.summary}
                          </div>
                        )}
                      </PagedRows>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Soft Project Quota Priority Shares */}
      {allocations.length > 0 && (() => {
        const ordered = [...allocations].sort((a, b) => {
          const ra = a.focus_rank ?? Number.MAX_SAFE_INTEGER;
          const rb = b.focus_rank ?? Number.MAX_SAFE_INTEGER;
          if (ra !== rb) return ra - rb;
          return (
            a.project_name.localeCompare(b.project_name) ||
            a.project_id.localeCompare(b.project_id)
          );
        });
        const orderedIds = ordered.map((a) => a.project_id);
        const draftSum = ordered.reduce(
          (acc, a) => acc + Math.max(0, shareDraft[a.project_id] ?? a.effective_target_percent),
          0
        );
        const effectivePreview = (a: ProjectQuotaAllocationInsightDto) => {
          const raw = Math.max(0, shareDraft[a.project_id] ?? a.effective_target_percent);
          if (draftSum <= 0) return 100 / ordered.length;
          return (raw / draftSum) * 100;
        };
        return (
          <div className="card">
            <div className="card-title">
              <span>Project Priorities &amp; Absorption Tiers</span>
              <span
                className="badge"
                style={{ background: "#ecfeff", color: "#155e75", fontWeight: 600 }}
                title="Soft priority weights & absorption tiers — guides Quota Strategist without hard-capping or starving projects"
              >
                Soft · Never Blocks
              </span>
            </div>
            <p style={{ margin: "0 0 8px", fontSize: 11, color: "#475569" }}>
              Set soft priority weights and how much surplus quota each project can productively
              absorb (<strong>Standard</strong> granular reviews, <strong>High</strong> deep audits,
              or <strong>Unlimited</strong> token sinks like continuous online research &amp; QA).
            </p>

            {/* Stacked visual share bar */}
            <div
              style={{
                display: "flex",
                height: 10,
                borderRadius: 999,
                overflow: "hidden",
                background: "#e2e8f0",
                marginBottom: 8,
              }}
              aria-label="Soft project quota priority distribution"
            >
              {ordered.map((a, idx) => {
                const pct = effectivePreview(a);
                if (pct <= 0) return null;
                return (
                  <div
                    key={a.project_id}
                    style={{
                      width: `${pct}%`,
                      background: SHARE_PALETTE[idx % SHARE_PALETTE.length],
                      transition: "width 140ms ease",
                    }}
                    title={`${a.project_name}: ${pct.toFixed(1)}% soft target`}
                  />
                );
              })}
            </div>

            <div style={{ display: "flex", flexDirection: "column", gap: 7 }}>
              {ordered.map((a, idx) => {
                const color = SHARE_PALETTE[idx % SHARE_PALETTE.length];
                const rawVal = shareDraft[a.project_id] ?? a.effective_target_percent;
                const normPct = effectivePreview(a);
                const statusBadge = a.builder_paused
                  ? { bg: "#fee2e2", fg: "#991b1b", label: "PAUSED · 0%" }
                  : a.deficit_percent >= 5
                    ? { bg: "#dcfce7", fg: "#166534", label: `+${a.deficit_percent.toFixed(0)}% due` }
                    : a.deficit_percent <= -5
                    ? { bg: "#fef3c7", fg: "#92400e", label: `${a.deficit_percent.toFixed(0)}% ahead` }
                    : { bg: "#f1f5f9", fg: "#475569", label: "balanced" };
                return (
                  <div
                    key={a.project_id}
                    style={{
                      border: "1px solid #e2e8f0",
                      borderRadius: 7,
                      padding: "6px 8px",
                      background: a.builder_paused ? "#f1f5f9" : "#f8fafc",
                      opacity: a.builder_paused ? 0.78 : 1,
                      fontSize: 11,
                    }}
                  >
                    <div
                      style={{
                        display: "flex",
                        justifyContent: "space-between",
                        alignItems: "center",
                        gap: 6,
                        marginBottom: 4,
                      }}
                    >
                      <div style={{ display: "flex", alignItems: "center", gap: 5, minWidth: 0 }}>
                        <span
                          style={{
                            width: 8,
                            height: 8,
                            borderRadius: 999,
                            background: color,
                            flexShrink: 0,
                          }}
                        />
                        <span
                          className="badge"
                          style={{
                            fontSize: 9.5,
                            background: a.focus_rank ? "#e0e7ff" : "#f1f5f9",
                            color: a.focus_rank ? "#3730a3" : "#475569",
                            fontWeight: 700,
                          }}
                          title="Focus importance order (#1 = highest priority)"
                        >
                          #{a.focus_rank ?? idx + 1}
                        </span>
                        <strong style={{ overflow: "hidden", textOverflow: "ellipsis" }}>
                          {a.project_name}
                        </strong>
                        <button
                          type="button"
                          className="mini-btn"
                          style={{ padding: "0 4px", fontSize: 10 }}
                          disabled={!connected || savingFocusOrder || idx === 0}
                          onClick={() => void handleMoveFocusOrder(orderedIds, idx, -1)}
                          title="Move higher in Focus Priority Order"
                          aria-label={`Move ${a.project_name} higher in focus priority order`}
                        >
                          ↑
                        </button>
                        <button
                          type="button"
                          className="mini-btn"
                          style={{ padding: "0 4px", fontSize: 10 }}
                          disabled={!connected || savingFocusOrder || idx === ordered.length - 1}
                          onClick={() => void handleMoveFocusOrder(orderedIds, idx, 1)}
                          title="Move lower in Focus Priority Order"
                          aria-label={`Move ${a.project_name} lower in focus priority order`}
                        >
                          ↓
                        </button>
                      </div>
                      <span
                        className="badge"
                        style={{
                          background: statusBadge.bg,
                          color: statusBadge.fg,
                          fontSize: 9.5,
                          whiteSpace: "nowrap",
                        }}
                      >
                        {statusBadge.label}
                      </span>
                    </div>

                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        gap: 6,
                        marginBottom: 3,
                      }}
                    >
                      <input
                        type="range"
                        min={0}
                        max={100}
                        step={5}
                        value={rawVal}
                        onChange={(e) => handleShareChange(a.project_id, Number(e.target.value))}
                        aria-label={`${a.project_name} soft quota priority percentage`}
                        style={{ flex: 1, accentColor: color }}
                      />
                      <input
                        type="number"
                        min={0}
                        max={100}
                        step={1}
                        value={rawVal}
                        onChange={(e) => handleShareChange(a.project_id, Number(e.target.value))}
                        aria-label={`${a.project_name} priority percent input`}
                        style={{ width: 52, textAlign: "right", fontSize: 11, padding: "2px 4px" }}
                      />
                      <span style={{ color: "#475569", fontSize: 11, width: 12 }}>%</span>
                      {Math.abs(draftSum - 100) > 0.5 && (
                        <span
                          style={{
                            fontSize: 10,
                            color: "#64748b",
                            whiteSpace: "nowrap",
                            minWidth: 48,
                            textAlign: "right",
                          }}
                          title="Effective normalized soft share"
                        >
                          → {normPct.toFixed(0)}%
                        </span>
                      )}
                    </div>

                    <div style={{ fontSize: 10, color: "#64748b", display: "flex", justifyContent: "space-between", gap: 6, marginBottom: 5 }}>
                      <span>
                        7d goal share: <strong>{a.actual_goal_share_percent.toFixed(0)}%</strong> (
                        {a.recent_goal_dispatches}{" "}
                        {a.recent_goal_dispatches === 1 ? "run" : "runs"})
                      </span>
                      <span>
                        {a.recent_project_tokens > 0
                          ? `${fmtTokens(a.recent_project_tokens)} tok`
                          : typeof a.hours_since_last_goal_dispatch === "number"
                          ? `last ${a.hours_since_last_goal_dispatch.toFixed(1)}h ago`
                          : "awaiting turn"}
                      </span>
                    </div>

                    {/* Per-project absorption tier & surplus emphasis */}
                    {(() => {
                      const prof = profileDraft[a.project_id] ?? {
                        absorption: a.absorption ?? "standard",
                        emphasis: a.emphasis ?? "",
                        allow_specialist_when_queued: a.allow_specialist_when_queued ?? true,
                      };
                      return (
                        <div style={{ display: "flex", flexDirection: "column", gap: 4, paddingTop: 4, borderTop: "1px dashed #e2e8f0" }}>
                          <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                            <select
                              value={prof.absorption}
                              onChange={(e) =>
                                handleProfileChange(a.project_id, {
                                  absorption: e.target.value as ProjectQuotaAbsorption,
                                })
                              }
                              aria-label={`${a.project_name} quota absorption tier`}
                              style={{ fontSize: 10.5, padding: "2px 4px", flex: "1 1 130px" }}
                            >
                              <option value="standard">Standard · Granular Reviews</option>
                              <option value="high">High · Deep Audits &amp; QA</option>
                              <option value="unlimited">Unlimited · Token Sink (Research/QA)</option>
                            </select>
                            <label
                              style={{
                                display: "inline-flex",
                                alignItems: "center",
                                gap: 4,
                                fontSize: 10,
                                color: "#475569",
                                whiteSpace: "nowrap",
                              }}
                              title="Allow Quota Strategist to run read-only Human Trier QA or research specialists even while coding work items are queued"
                            >
                              <input
                                type="checkbox"
                                checked={prof.allow_specialist_when_queued !== false}
                                onChange={(e) =>
                                  handleProfileChange(a.project_id, {
                                    allow_specialist_when_queued: e.target.checked,
                                  })
                                }
                              />
                              <span>QA/Research when queued</span>
                            </label>
                          </div>
                          <input
                            type="text"
                            value={prof.emphasis ?? ""}
                            placeholder="Optional surplus emphasis (e.g. online registry research, live globe QA, deep audits…)"
                            onChange={(e) =>
                              handleProfileChange(a.project_id, { emphasis: e.target.value })
                            }
                            aria-label={`${a.project_name} surplus quota emphasis`}
                            style={{ fontSize: 10.5, padding: "3px 6px", width: "100%", boxSizing: "border-box" }}
                          />
                        </div>
                      );
                    })()}
                  </div>
                );
              })}
            </div>

            <div
              style={{
                display: "flex",
                alignItems: "center",
                justifyContent: "space-between",
                gap: 6,
                marginTop: 8,
                flexWrap: "wrap",
              }}
            >
              <div style={{ fontSize: 10.5, color: "#64748b" }}>
                Total input: <strong>{draftSum.toFixed(0)}%</strong>
                {Math.abs(draftSum - 100) > 0.5 ? " (auto-normalized to 100%)" : ""}
              </div>
              <div style={{ display: "flex", gap: 5, flexWrap: "wrap" }}>
                <button
                  type="button"
                  className="mini-btn"
                  disabled={!connected || savingShares}
                  onClick={handleNormalizeShares}
                  title="Scale current sliders cleanly to sum to 100%"
                >
                  Normalize 100%
                </button>
                <button
                  type="button"
                  className="mini-btn"
                  disabled={!connected || savingShares}
                  onClick={() => void handleEqualSplitShares()}
                  title="Reset all projects to an equal soft share"
                >
                  Equal Split
                </button>
                <button
                  type="button"
                  className="primary-btn"
                  style={{ fontSize: 11, padding: "4px 10px" }}
                  disabled={!connected || savingShares || !sharesDirty}
                  onClick={() => void handleSaveShares()}
                >
                  {savingShares ? "Saving…" : sharesDirty ? "Save Priorities" : "Saved ✓"}
                </button>
              </div>
            </div>
          </div>
        );
      })()}

      {/* Weekly Quota Pace & Per-Model Usage */}
      <div className="card">
        <div className="card-title">
          <span>Weekly Quota Pace &amp; Model Usage (7d)</span>
        </div>
        {pace.length === 0 ? (
          <div style={{ fontSize: 11, color: "#64748b" }}>
            {overview ? "Waiting for live subscription quota samples…" : "Loading quota pace…"}
          </div>
        ) : (
          <div style={{ display: "flex", flexDirection: "column", gap: 6, marginBottom: 8 }}>
            {pace.map((p) => {
              const isLowBurst = p.metered !== false && isShortBurstQuotaWindow(p.window_kind, p.window_id);
              return (
              <div
                key={`${p.provider}:${p.window_id}`}
                style={{
                  border: isLowBurst ? "1px solid #fecaca" : "1px solid #e2e8f0",
                  background: isLowBurst ? "#fef2f2" : undefined,
                  borderRadius: 6,
                  padding: "6px 8px",
                  fontSize: 11,
                }}
              >
                <div
                  style={{
                    display: "flex",
                    justifyContent: "space-between",
                    alignItems: "flex-start",
                    gap: 8,
                  }}
                >
                  <strong>
                    {p.display_name} · {p.window_label}
                  </strong>
                  <span style={{ textAlign: "right", whiteSpace: "nowrap", flexShrink: 0 }}>
                    <strong style={{ color: isLowBurst ? "#b91c1c" : undefined }}>
                      {p.metered === false ? "Active Pool" : `${Math.round(p.remaining_percent)}% left`}
                    </strong>
                    {typeof p.reset_after_secs === "number" && p.reset_after_secs > 0 && (
                      <div style={{ fontSize: 10, color: "#64748b" }}>
                        resets in {fmtSecs(p.reset_after_secs)}
                      </div>
                    )}
                  </span>
                </div>
                <div style={{ color: isLowBurst ? "#991b1b" : "#475569", marginTop: 2 }}>
                  {p.metered === false ? (
                    <>Separate monthly external-harness allowance (unmetered by API; tracked in token ledger)</>
                  ) : isLowBurst ? (
                    <>5h burst limit running low — switch to another provider until reset (not a consumption target)</>
                  ) : (
                    <>
                      Today: <strong>{p.today_burn_percent.toFixed(1)}%</strong> · 7d avg:{" "}
                      <strong>{p.avg_daily_burn_percent_7d.toFixed(1)}%/d</strong>
                      {typeof p.projected_unspent_at_reset_percent === "number" && (
                        <>
                          {" "}
                          <br />
                          {p.urgency_band === "drain_active" ? "At the last-3h pace" : "At the 7d average pace"}
                          , unused at reset:{" "}
                          <strong
                            style={{
                              color:
                                p.projected_unspent_at_reset_percent >= 25
                                  ? "#d97706"
                                  : "#059669",
                            }}
                          >
                            {p.projected_unspent_at_reset_percent.toFixed(1)}%
                          </strong>
                        </>
                      )}
                      {typeof p.required_burn_per_hour_percent === "number" && (
                        <div style={{ fontSize: 10.5, color: "#334155", marginTop: 3 }}>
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
                              <br />
                              At the last-3h pace, left at landing
                              {p.urgency_band === "drain_active"
                                ? ""
                                : ` (${overview?.config.target_landing_buffer_hours ?? 2}h before reset)`}
                              :{" "}
                              <strong>
                                {p.projected_remaining_at_landing_percent.toFixed(1)}%
                              </strong>{" "}
                              (target {Math.round(p.landing_target_percent ?? 5)}%)
                            </>
                          )}
                        </div>
                      )}
                      <div style={{ display: "flex", flexWrap: "wrap", gap: 4, marginTop: 4, alignItems: "center" }}>
                        {p.recommended_intensity && (
                          <span
                            className="badge"
                            style={{
                              fontSize: 9.5,
                              background:
                                p.recommended_intensity === "maximum" ||
                                p.recommended_intensity === "heavy"
                                  ? "#fee2e2"
                                  : p.recommended_intensity === "brake" ||
                                    p.recommended_intensity === "throttle"
                                  ? "#fef3c7"
                                  : "#e0f2fe",
                              color:
                                p.recommended_intensity === "maximum" ||
                                p.recommended_intensity === "heavy"
                                  ? "#991b1b"
                                  : p.recommended_intensity === "brake" ||
                                    p.recommended_intensity === "throttle"
                                  ? "#92400e"
                                  : "#075985",
                            }}
                          >
                            intensity: {p.recommended_intensity}
                          </span>
                        )}
                        {p.urgency_band && (
                          <span
                            className="badge"
                            style={{
                              fontSize: 9.5,
                              background:
                                p.urgency_band === "drain_active"
                                  ? "#ffedd5"
                                  : p.urgency_band === "final_sprint" || p.urgency_band === "cram"
                                  ? "#fef3c7"
                                  : p.urgency_band === "daily_met" || p.urgency_band === "calm"
                                  ? "#dcfce7"
                                  : "#e0f2fe",
                              color:
                                p.urgency_band === "drain_active"
                                  ? "#9a3412"
                                  : p.urgency_band === "final_sprint" || p.urgency_band === "cram"
                                  ? "#92400e"
                                  : p.urgency_band === "daily_met" || p.urgency_band === "calm"
                                  ? "#166534"
                                  : "#075985",
                              fontWeight: p.urgency_band === "drain_active" ? 700 : undefined,
                            }}
                          >
                            {p.urgency_band === "drain_active"
                              ? `🔥 DRAIN (${p.active_drain_title ?? "active"})`
                              : `${p.urgency_band.replace(/_/g, " ")} (${Math.round(
                                  (p.urgency_score ?? 0) * 100
                                )}%)`}
                          </span>
                        )}
                        {typeof p.remaining_to_time_ratio === "number" && (
                          <span className="badge" style={{ fontSize: 9.5 }}>
                            ratio {p.remaining_to_time_ratio.toFixed(2)}×
                          </span>
                        )}
                        {p.recommended_entropy && (
                          <span className="badge" style={{ fontSize: 9.5 }}>
                            entropy: {p.recommended_entropy}
                          </span>
                        )}
                        {typeof p.effective_reserve_floor_percent === "number" && (
                          <span className="badge" style={{ fontSize: 9.5 }}>
                            floor {p.effective_reserve_floor_percent.toFixed(0)}%
                          </span>
                        )}
                        {typeof p.burst_guard_remaining_percent === "number" && (
                          <span className="badge" style={{ fontSize: 9.5 }}>
                            5h guard {Math.round(p.burst_guard_remaining_percent)}%
                          </span>
                        )}
                        {p.pacing_mode === "steady_daily" &&
                          typeof p.daily_target_percent === "number" && (
                            <span className="badge" style={{ fontSize: 9.5 }}>
                              target {p.daily_target_percent.toFixed(1)}%/d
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

        {modelDaily.length > 0 && (
          <details>
            <summary style={{ cursor: "pointer", fontSize: 11, fontWeight: 600 }}>
              Daily Per-Model Token Ledger ({modelDaily.length} rows)
            </summary>
            <div style={{ marginTop: 6, display: "flex", flexDirection: "column", gap: 3, fontSize: 10.5 }}>
              <PagedRows items={modelDaily} pageSize={14} noun="rows, newest first">
                {(m, idx) => (
                <div
                  key={`${m.date}-${m.provider}-${m.harness}-${m.model}-${idx}`}
                  style={{ display: "flex", justifyContent: "space-between", gap: 6 }}
                >
                  <span>
                    <code>{m.date}</code> · {m.harness} · <strong>{m.model}</strong>
                  </span>
                  <span
                    style={{
                      fontFamily: "monospace",
                      color: "#475569",
                      whiteSpace: "nowrap",
                      flexShrink: 0,
                    }}
                  >
                    {m.runs_count} {m.runs_count === 1 ? "run" : "runs"} · {fmtTokens(m.input_tokens)}{" "}
                    in / {fmtTokens(m.output_tokens)} out
                  </span>
                </div>
                )}
              </PagedRows>
            </div>
          </details>
        )}
      </div>

      {/* Policy Settings */}
      {policyDraft && (
        <details className="card">
          <summary style={{ cursor: "pointer", fontSize: 12, fontWeight: 700 }}>
            Quota Strategist Pacing &amp; Autopilot Policy
          </summary>
          <div style={{ display: "flex", flexDirection: "column", gap: 7, marginTop: 8, fontSize: 11.5 }}>
            <label style={{ display: "flex", alignItems: "center", gap: 6 }}>
              <input
                type="checkbox"
                checked={policyDraft.enabled}
                onChange={(e) =>
                  setPolicyDraft({ ...policyDraft, enabled: e.target.checked })
                }
              />
              <span>Enable automatic Quota Strategist evaluations</span>
            </label>
            <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 6 }}>
              <label>
                Weekly Pacing Mode
                <select
                  value={policyDraft.pacing_mode ?? "reset_ratio_ramp"}
                  onChange={(e) =>
                    setPolicyDraft({
                      ...policyDraft,
                      pacing_mode: e.target.value as QuotaPacingMode,
                    })
                  }
                  style={{ width: "100%", marginTop: 2 }}
                >
                  <option value="reset_ratio_ramp">Reset Ratio Ramp (Cram near reset)</option>
                  <option value="steady_daily">Steady Daily (Focused per-day target)</option>
                </select>
              </label>
              <label>
                Entropy Ceiling
                <select
                  value={policyDraft.entropy_ceiling ?? "liberal"}
                  onChange={(e) =>
                    setPolicyDraft({
                      ...policyDraft,
                      entropy_ceiling: e.target.value as QuotaEntropyPosture,
                    })
                  }
                  style={{ width: "100%", marginTop: 2 }}
                >
                  <option value="liberal">Liberal (exploratory cram allowed)</option>
                  <option value="balanced">Balanced (moderate depth)</option>
                  <option value="focused">Focused (surgical low-entropy only)</option>
                </select>
              </label>
              {(policyDraft.pacing_mode ?? "reset_ratio_ramp") === "reset_ratio_ramp" ? (
                <>
                  <label>
                    Ramp Speed (0.25x–2.0x)
                    <input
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
                      style={{ width: "100%", marginTop: 2 }}
                    />
                  </label>
                  <label>
                    Cram Window (hours)
                    <input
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
                      style={{ width: "100%", marginTop: 2 }}
                    />
                  </label>
                  <label>
                    Final Floor at Reset (%)
                    <input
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
                      style={{ width: "100%", marginTop: 2 }}
                    />
                  </label>
                  <label>
                    Landing Buffer (h before reset)
                    <input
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
                      style={{ width: "100%", marginTop: 2 }}
                    />
                  </label>
                </>
              ) : (
                <label style={{ gridColumn: "1 / -1" }}>
                  Daily Target % (blank = auto usable/days_left)
                  <input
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
                    style={{ width: "100%", marginTop: 2 }}
                  />
                </label>
              )}
              <label>
                Base Reserve Floor (%)
                <input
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
                  style={{ width: "100%", marginTop: 2 }}
                />
              </label>
              <label>
                <span id="max-concurrent-runs-label">Base Concurrent Runs (Cluster-Wide)</span>
                <input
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
                  aria-labelledby="max-concurrent-runs-label"
                  aria-describedby="max-concurrent-runs-help"
                  style={{ width: "100%", marginTop: 2 }}
                />
                <span id="max-concurrent-runs-help" className="goal-field-help">
                  Not a hard cap: adaptive pacing and drain campaigns can raise the limit as high as
                  6.
                </span>
              </label>
              <label>
                Pre-flight Veto (secs)
                <input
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
                  style={{ width: "100%", marginTop: 2 }}
                />
              </label>
              <label>
                Idle Grace (secs)
                <input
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
                  style={{ width: "100%", marginTop: 2 }}
                />
              </label>
              <label style={{ gridColumn: "1 / -1" }}>
                Eval Cadence (secs)
                <input
                  type="number"
                  min={60}
                  max={14400}
                  value={policyDraft.evaluation_interval_secs}
                  onChange={(e) =>
                    setPolicyDraft({
                      ...policyDraft,
                      evaluation_interval_secs: Number(e.target.value) || 900,
                    })
                  }
                  style={{ width: "100%", marginTop: 2 }}
                />
              </label>
            </div>
            <label style={{ display: "flex", alignItems: "center", gap: 6 }}>
              <input
                type="checkbox"
                checked={policyDraft.allow_busy_projects}
                onChange={(e) =>
                  setPolicyDraft({
                    ...policyDraft,
                    allow_busy_projects: e.target.checked,
                  })
                }
              />
              <span>Allow targeting busy coding projects (QA/research specialists already respect per-project toggle)</span>
            </label>
            <button
              type="button"
              className="primary-btn"
              disabled={savingPolicy}
              onClick={() => void handleSavePolicy()}
            >
              {savingPolicy ? "Saving…" : "Save Strategy Policy"}
            </button>
          </div>
        </details>
      )}

      {/* Quota Strategist · Model Expertise Knowledge Base & Empirical Proof Gate */}
      {overview?.model_expertise_kb && (
        <details
          className="card"
          open={
            (overview.model_expertise_kb.proofs?.length ?? 0) > 0 ||
            (overview.model_expertise_kb.recent_changes?.length ?? 0) > 0
          }
        >
          <summary style={{ cursor: "pointer", fontSize: 12, fontWeight: 700 }}>
            Model Expertise KB & Proof Gate (
            {overview.model_expertise_kb.models.length} models ·{" "}
            {overview.model_expertise_kb.proofs?.length ?? 0} proofs ·{" "}
            {overview.model_expertise_kb.recent_changes.length} swaps)
          </summary>
          <div style={{ marginTop: 8, display: "flex", flexDirection: "column", gap: 8, fontSize: 11 }}>
            <div
              style={{
                background: "rgba(37, 99, 235, 0.06)",
                border: "1px solid rgba(37, 99, 235, 0.18)",
                borderRadius: 6,
                padding: "6px 8px",
                color: "#1e293b",
                lineHeight: 1.45,
              }}
            >
              <strong style={{ fontSize: 10.5, textTransform: "uppercase", color: "#1d4ed8" }}>
                Operator Philosophy (Prove Before Promote)
              </strong>
              <div style={{ marginTop: 2 }}>{overview.model_expertise_kb.operator_philosophy}</div>
            </div>

            {(overview.model_expertise_kb.proofs?.length ?? 0) > 0 && (
              <div>
                <div style={{ fontWeight: 700, fontSize: 10.5, color: "#475569", marginBottom: 4 }}>
                  Empirical Model Proofs ({overview.model_expertise_kb.proofs?.length ?? 0})
                </div>
                <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                  <PagedRows items={overview.model_expertise_kb.proofs ?? []} pageSize={12} noun="proofs">
                    {(pr) => (
                    <div
                      key={pr.id}
                      style={{
                        border: pr.passed
                          ? "1px solid rgba(16, 185, 129, 0.35)"
                          : "1px solid rgba(239, 68, 68, 0.35)",
                        background: pr.passed
                          ? "rgba(16, 185, 129, 0.05)"
                          : "rgba(239, 68, 68, 0.05)",
                        borderRadius: 5,
                        padding: "5px 7px",
                      }}
                    >
                      <div style={{ display: "flex", justifyContent: "space-between", gap: 6, flexWrap: "wrap" }}>
                        <span>
                          <strong style={{ color: pr.passed ? "#047857" : "#b91c1c" }}>
                            {pr.passed ? "PASS" : "FAIL"} {pr.score_percent}%
                          </strong>{" "}
                          <code>{pr.model_id}</code> → <code>{pr.target_role}</code>
                        </span>
                        <span className="badge" style={{ fontSize: 9.5 }}>
                          {pr.proof_kind} · {pr.checks_passed}/{pr.checks_total} · {pr.latency_ms}ms
                        </span>
                      </div>
                      <div
                        className="goal-proof-evidence"
                        style={{ color: "#475569", fontSize: 10.2, marginTop: 2 }}
                      >
                        {sanitizePromptCachePercentages(pr.evidence_summary)}
                      </div>
                    </div>
                    )}
                  </PagedRows>
                </div>
              </div>
            )}

            <div>
              <div style={{ fontWeight: 700, fontSize: 10.5, color: "#475569", marginBottom: 4 }}>
                Slot Intelligence Floors (Hard Runtime Guardrails)
              </div>
              <div style={{ display: "flex", flexWrap: "wrap", gap: 4 }}>
                {overview.model_expertise_kb.slot_policies.map((sp) => (
                  <span
                    key={sp.slot_key}
                    title={sp.notes || sp.label}
                    className="badge"
                    style={{
                      fontSize: 10,
                      background:
                        sp.min_intelligence_tier === "frontier_xhigh" ||
                        sp.min_intelligence_tier === "frontier_high"
                          ? "rgba(220, 38, 38, 0.10)"
                          : "rgba(15, 23, 42, 0.06)",
                      color:
                        sp.min_intelligence_tier === "frontier_xhigh" ||
                        sp.min_intelligence_tier === "frontier_high"
                          ? "#991b1b"
                          : "#334155",
                    }}
                  >
                    {sp.slot_key}: ≥ {sp.min_intelligence_tier}
                  </span>
                ))}
              </div>
            </div>

            <div>
              <div style={{ fontWeight: 700, fontSize: 10.5, color: "#475569", marginBottom: 4 }}>
                Known Models & Pools
              </div>
              <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                {overview.model_expertise_kb.models.map((m) => (
                  <div
                    key={m.model_id}
                    style={{
                      border: "1px solid #e2e8f0",
                      borderRadius: 5,
                      padding: "5px 7px",
                      background: "#ffffff",
                    }}
                  >
                    <div style={{ display: "flex", justifyContent: "space-between", gap: 6, flexWrap: "wrap" }}>
                      <code>{m.model_id}</code>
                      <span className="badge" style={{ fontSize: 9.5 }}>
                        {m.intelligence_tier} · {m.provider_pool}
                        {m.verified_runs > 0 ? ` · ${m.verified_runs} verified` : ""}
                      </span>
                    </div>
                    {m.operational_tips && (
                      <div style={{ color: "#475569", fontSize: 10.5, marginTop: 2 }}>
                        {m.operational_tips}
                      </div>
                    )}
                  </div>
                ))}
              </div>
            </div>

            {overview.model_expertise_kb.recent_changes.length > 0 && (
              <div>
                <div style={{ fontWeight: 700, fontSize: 10.5, color: "#475569", marginBottom: 4 }}>
                  Recent Proof-Authorized Fleet &amp; Policy Changes
                </div>
                <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                  <PagedRows items={overview.model_expertise_kb.recent_changes} pageSize={8} noun="changes">
                    {(c) => (
                    <div
                      key={c.id}
                      style={{ borderBottom: "1px solid #f1f5f9", paddingBottom: 4 }}
                    >
                      <div
                        className="goal-change-head"
                        style={{
                          display: "flex",
                          alignItems: "center",
                          flexWrap: "wrap",
                          gap: "3px 6px",
                        }}
                      >
                        <span>
                          <strong>[{c.target_kind}]</strong> <code>{c.target_id}</code>:{" "}
                          <code>{c.previous_model ?? "default"}</code> → <code>{c.new_model}</code>
                        </span>
                        {c.proof_id && (
                          <>
                            {" "}
                            <span className="badge goal-proof-badge" style={{ fontSize: 9.5 }}>
                              proof:{c.proof_id}
                            </span>
                          </>
                        )}
                      </div>
                      <div style={{ color: "#64748b", fontSize: 10 }}>
                        {sanitizePromptCachePercentages(c.rationale)}
                      </div>
                      {c.proof_summary && (
                        <div
                          className="goal-change-evidence"
                          style={{ color: "#047857", fontSize: 9.8, marginTop: 1 }}
                        >
                          Evidence: {sanitizePromptCachePercentages(c.proof_summary)}
                        </div>
                      )}
                    </div>
                    )}
                  </PagedRows>
                </div>
              </div>
            )}
          </div>
        </details>
      )}

      {/* Recent Dispatch History */}
      {recentDispatches.length > 0 && (
        <details className="card">
          <summary style={{ cursor: "pointer", fontSize: 12, fontWeight: 700 }}>
            Recent Goal Dispatches ({recentDispatches.length})
          </summary>
          <div style={{ marginTop: 6, display: "flex", flexDirection: "column", gap: 5, fontSize: 11 }}>
            <PagedRows items={recentDispatches} pageSize={10} noun="dispatches">
              {(d) => (
              <div key={d.id} className={`goal-dispatch-row status-${d.status}`}>
                <div>
                  <strong className={`goal-dispatch-status status-${d.status}`}>
                    [{d.status}]
                  </strong>{" "}
                  {d.dispatch_mode && d.dispatch_mode !== "pm_review_brief" && (
                    <>
                      <span className="badge goal-dispatch-mode">
                        {d.dispatch_mode === "qa_pass"
                          ? `QA:${d.target_agent_profile_id ?? "human-trier"}`
                          : `Spec:${d.target_agent_profile_id ?? "agent"}`}
                      </span>{" "}
                    </>
                  )}
                  {d.title} → <code>{d.project_id}</code> ({d.required_harness})
                </div>
                {d.resolution_note && (
                  <div className="goal-resolution-note">
                    {sanitizePromptCachePercentages(d.resolution_note)}
                  </div>
                )}
              </div>
              )}
            </PagedRows>
          </div>
        </details>
      )}
    </div>
  );
};
