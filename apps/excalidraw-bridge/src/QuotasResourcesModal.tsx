import React, { useState } from "react";
import { bridgeApi } from "./client";
import { harnessLoginTargetForQuota, isQuotaAuthError } from "./BrowserHandoffPanel";
import { InlineCodeText } from "./InlineCodeText";
import { quotaPoolModelLabels } from "./studioPolish";
import type {
  BrowserHandoffSessionDto,
  ClusterResourcesSnapshot,
  QuotaWindowDto,
  StartHarnessLoginRequest,
  SubscriptionQuotaDto,
  SubscriptionQuotasSnapshot,
} from "./types";

export function isShortBurstQuotaWindow(windowKind?: string | null, windowId?: string | null): boolean {
  const kind = (windowKind ?? "").trim().toLowerCase();
  if (kind === "5h" || kind === "five_hour" || kind === "5-hour" || kind === "5_hour") {
    return true;
  }
  if (/^\d+h$/.test(kind)) {
    const hours = Number.parseInt(kind.slice(0, -1), 10);
    if (hours > 0 && hours < 24) return true;
  }
  if (/^\d+m$/.test(kind)) {
    const mins = Number.parseInt(kind.slice(0, -1), 10);
    if (mins > 0) return true;
  }
  const id = (windowId ?? "").trim().toLowerCase();
  return (
    id === "5h" ||
    id === "five_hour" ||
    id.endsWith("-5h") ||
    id.endsWith("_5h") ||
    id.includes("five_hour") ||
    id.includes("5-hour") ||
    id.includes("5_hour")
  );
}

export function isWeeklyQuotaWindow(windowKind?: string | null): boolean {
  const kind = (windowKind ?? "").trim().toLowerCase();
  return kind === "weekly" || kind === "7d";
}

/**
 * Picks the primary metered window for compact quota badges/pills.
 * Ignores healthy short-burst (5h) windows and prefers weekly resetting windows;
 * surfaces a 5h window ONLY when it drops below `lowGuardPct` (default 20%) and is
 * tighter than the weekly window (signaling that we should switch providers).
 */
export function pickCompactQuotaWindow(
  windows: QuotaWindowDto[],
  lowGuardPct = 20
): { window: QuotaWindowDto; isLowBurst: boolean } | null {
  const metered = windows.filter((w) => w.metered !== false);
  if (metered.length === 0) return null;
  const pickMin = (list: QuotaWindowDto[]): QuotaWindowDto | null =>
    list.length === 0
      ? null
      : list.reduce((min, w) => (w.remaining_percent < min.remaining_percent ? w : min), list[0]);

  const weeklyMin = pickMin(metered.filter((w) => isWeeklyQuotaWindow(w.window)));
  const otherLongMin = pickMin(
    metered.filter((w) => !isShortBurstQuotaWindow(w.window, w.id) && !isWeeklyQuotaWindow(w.window))
  );
  const primaryLong = weeklyMin ?? otherLongMin;
  const lowBurstMin = pickMin(
    metered.filter((w) => isShortBurstQuotaWindow(w.window, w.id) && w.remaining_percent < lowGuardPct)
  );

  if (primaryLong && lowBurstMin) {
    return lowBurstMin.remaining_percent < primaryLong.remaining_percent
      ? { window: lowBurstMin, isLowBurst: true }
      : { window: primaryLong, isLowBurst: false };
  }
  if (lowBurstMin) return { window: lowBurstMin, isLowBurst: true };
  if (primaryLong) return { window: primaryLong, isLowBurst: false };
  const fallback = pickMin(metered);
  return fallback ? { window: fallback, isLowBurst: false } : null;
}

function formatResetCountdown(secs?: number | null, resetsAt?: string | null): string {
  if (typeof secs === "number" && Number.isFinite(secs) && secs > 0) {
    const d = Math.floor(secs / 86400);
    const h = Math.floor((secs % 86400) / 3600);
    const m = Math.floor((secs % 3600) / 60);
    if (d > 0) return `resets in ${d}d ${h}h`;
    if (h > 0) return `resets in ${h}h ${m}m`;
    return `resets in ${Math.max(1, m)}m`;
  }
  if (resetsAt) {
    const dt = new Date(resetsAt);
    if (!Number.isNaN(dt.getTime())) {
      const diffSec = Math.max(0, Math.floor((dt.getTime() - Date.now()) / 1000));
      if (diffSec > 0) return formatResetCountdown(diffSec, null);
    }
  }
  return "";
}

function quotaTone(remainingPct: number): string {
  if (remainingPct <= 15) return "#dc2626";
  if (remainingPct <= 35) return "#d97706";
  return "#059669";
}

function usageTone(usedPct: number): string {
  if (usedPct >= 90) return "#dc2626";
  if (usedPct >= 75) return "#d97706";
  return "#0284c7";
}

export function formatCompactQuotaPill(quotas: SubscriptionQuotasSnapshot | null): string {
  if (!quotas || quotas.subscriptions.length === 0) return "Quotas";
  const parts: string[] = [];
  const labelFor = (sub: SubscriptionQuotaDto): string => {
    if (sub.provider === "google-ai-ultra") return "G";
    if (sub.provider === "antigravity-3p") return "3P";
    if (sub.provider === "google-ai-ultra-external") return "EXT";
    if (sub.provider === "openai-codex") return "O";
    if (sub.provider === "anthropic-claude") return "C";
    return sub.provider.slice(0, 3).toUpperCase();
  };
  for (const sub of quotas.subscriptions) {
    if (sub.status !== "ok" || sub.windows.length === 0) continue;
    const picked = pickCompactQuotaWindow(sub.windows, 20);
    if (picked) {
      const suffix = picked.isLowBurst ? " (5h!)" : "";
      parts.push(`${labelFor(sub)} ${Math.round(picked.window.remaining_percent)}%${suffix}`);
    } else {
      parts.push(`${labelFor(sub)} ✓`);
    }
  }
  return parts.length > 0 ? `Quota: ${parts.join(" · ")}` : "Quotas";
}

export interface QuotasResourcesModalProps {
  open: boolean;
  quotas: SubscriptionQuotasSnapshot | null;
  resources: ClusterResourcesSnapshot | null;
  loading: boolean;
  error: string | null;
  onRefresh: () => void;
  onClose: () => void;
  onHandoffOpened?: (session: BrowserHandoffSessionDto) => void;
}

export const QuotasResourcesModal: React.FC<QuotasResourcesModalProps> = ({
  open,
  quotas,
  resources,
  loading,
  error,
  onRefresh,
  onClose,
  onHandoffOpened,
}) => {
  const [loginBusyKey, setLoginBusyKey] = useState<string | null>(null);
  const [loginError, setLoginError] = useState<string | null>(null);
  const [quickHarness, setQuickHarness] = useState("codex");
  const [quickNode, setQuickNode] = useState("");
  const [quickDeviceAuth, setQuickDeviceAuth] = useState(false);

  const startLogin = async (key: string, req: StartHarnessLoginRequest) => {
    if (loginBusyKey) return;
    setLoginBusyKey(key);
    setLoginError(null);
    try {
      const res = await bridgeApi.startHarnessLogin(req);
      onHandoffOpened?.(res.session);
      onClose();
    } catch (err) {
      setLoginError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoginBusyKey(null);
    }
  };
  React.useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  if (!open) return null;

  return (
    <div className="token-popover-backdrop" onClick={onClose}>
      <div
        className="token-popover-card"
        style={{ width: "min(620px, 94vw)", maxHeight: "86vh", overflowY: "auto" }}
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
        aria-label="Subscription Quotas and Cluster Node Resources"
      >
        <div className="token-popover-head">
          <div>
            <div className="token-popover-kicker">READ-ONLY TELEMETRY · ZERO AUTO-THROTTLING</div>
            <div className="token-popover-total" style={{ fontSize: 18 }}>
              Subscription Quotas &amp; Cluster Nodes
            </div>
          </div>
          <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
            <button
              type="button"
              className="mini-btn"
              disabled={loading}
              onClick={onRefresh}
            >
              {loading ? "Refreshing…" : "↻ Refresh"}
            </button>
            <button
              type="button"
              className="mini-btn"
              aria-label="Close Subscription Quotas and Cluster Node Resources"
              title="Close (Esc)"
              onClick={onClose}
            >
              ✕
            </button>
          </div>
        </div>

        {(error || loginError) && (
          <div
            style={{
              marginBottom: 10,
              padding: "8px 10px",
              borderRadius: 8,
              background: "#fef2f2",
              border: "1px solid #fecaca",
              color: "#991b1b",
              fontSize: 12,
            }}
          >
            {loginError || error}
          </div>
        )}

        <div
          style={{
            marginBottom: 12,
            padding: "8px 10px",
            borderRadius: 10,
            border: "1px solid #e2e8f0",
            background: "#f8fafc",
            display: "flex",
            flexWrap: "wrap",
            gap: 6,
            alignItems: "center",
          }}
        >
          <span style={{ fontSize: 11, fontWeight: 700, color: "#334155", marginRight: 2 }}>
            Sign in harness:
          </span>
          <select
            className="mini-btn"
            value={quickHarness}
            onChange={(e) => setQuickHarness(e.target.value)}
            aria-label="Select harness to sign in"
          >
            <option value="codex">codex</option>
            <option value="claude">claude</option>
            <option value="pi">pi (google-ai-ultra)</option>
            <option value="gemini">gemini</option>
            <option value="agy">agy</option>
          </select>
          <select
            className="mini-btn"
            value={quickNode}
            onChange={(e) => setQuickNode(e.target.value)}
            aria-label="Select target node for sign in"
          >
            <option value="">local (leader)</option>
            {(resources?.nodes ?? []).map((n) => (
              <option key={n.node_id} value={n.node_label}>
                {n.node_label}{n.online ? "" : " (offline)"}
              </option>
            ))}
          </select>
          <label style={{ fontSize: 11, color: "#475569", display: "inline-flex", gap: 4, alignItems: "center" }}>
            <input
              type="checkbox"
              checked={quickDeviceAuth}
              onChange={(e) => setQuickDeviceAuth(e.target.checked)}
            />
            device code
          </label>
          <button
            type="button"
            className="primary-btn brw-sm-btn"
            disabled={loginBusyKey !== null}
            onClick={() =>
              void startLogin("quick", {
                harness: quickHarness,
                target_node: quickNode || null,
                provider: quickHarness === "pi" ? "google-ai-ultra" : null,
                device_auth: quickDeviceAuth,
              })
            }
          >
            {loginBusyKey === "quick" ? "Starting…" : "Sign in"}
          </button>
        </div>

        <div style={{ marginBottom: 14 }}>
          <div
            style={{
              fontSize: 11,
              fontWeight: 700,
              letterSpacing: "0.06em",
              color: "#475569",
              textTransform: "uppercase",
              marginBottom: 8,
            }}
          >
            AI Subscription Quotas (% Left)
          </div>
          {!quotas || quotas.subscriptions.length === 0 ? (
            <div style={{ fontSize: 12, color: "#64748b", padding: "6px 0" }}>
              {loading ? "Probing signed-in subscriptions…" : "No subscription quota data yet."}
            </div>
          ) : (
            <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
              {quotas.subscriptions.map((sub) => (
                <div
                  key={`${sub.provider}:${sub.account ?? sub.source_node}`}
                  style={{
                    border: "1px solid #e2e8f0",
                    borderRadius: 10,
                    padding: "9px 11px",
                    background: "#f8fafc",
                  }}
                >
                  <div
                    style={{
                      display: "flex",
                      justifyContent: "space-between",
                      alignItems: "baseline",
                      gap: 8,
                      marginBottom: 6,
                    }}
                  >
                    <div style={{ fontWeight: 700, fontSize: 13, color: "#0f172a" }}>
                      {sub.display_name}
                      {sub.plan && (
                        <span
                          style={{
                            marginLeft: 6,
                            fontSize: 10,
                            fontWeight: 600,
                            padding: "1px 6px",
                            borderRadius: 999,
                            background: "#e0f2fe",
                            color: "#0369a1",
                          }}
                        >
                          {sub.plan}
                        </span>
                      )}
                    </div>
                    <div style={{ fontSize: 11, color: "#64748b" }}>
                      {sub.harnesses.join(" / ")} · via {sub.source_node}
                    </div>
                  </div>

                  {sub.status !== "ok" ? (
                    <div
                      style={{
                        display: "flex",
                        justifyContent: "space-between",
                        alignItems: "center",
                        gap: 8,
                      }}
                    >
                      <div style={{ fontSize: 11.5, color: "#94a3b8" }}>
                        {sub.status === "unconfigured" ? "Not signed in" : "Error"}
                        {sub.error ? ` — ${sub.error}` : ""}
                      </div>
                      {isQuotaAuthError(sub) && (() => {
                        const target = harnessLoginTargetForQuota(sub.provider);
                        if (!target) return null;
                        const key = `${sub.provider}:${sub.source_node}`;
                        return (
                          <button
                            type="button"
                            className="primary-btn brw-sm-btn"
                            disabled={loginBusyKey !== null}
                            onClick={() =>
                              void startLogin(key, {
                                harness: target.harness,
                                provider: target.provider ?? null,
                                target_node: sub.source_node || null,
                              })
                            }
                          >
                            {loginBusyKey === key
                              ? "Starting…"
                              : sub.status === "unconfigured"
                                ? "Sign in"
                                : "Re-auth"}
                          </button>
                        );
                      })()}
                    </div>
                  ) : (
                    <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                      {sub.pool_note && (
                        <div style={{ fontSize: 11, color: "#475569", lineHeight: 1.35 }}>
                          <InlineCodeText text={sub.pool_note} />
                        </div>
                      )}
                      {sub.windows.map((w) => {
                        const isMetered = w.metered !== false;
                        const isShortBurst = isMetered && isShortBurstQuotaWindow(w.window, w.id);
                        const isLowBurst = isShortBurst && w.remaining_percent < 20;
                        const tone = isMetered ? quotaTone(w.remaining_percent) : "#0284c7";
                        const resetStr = formatResetCountdown(w.reset_after_secs, w.resets_at);
                        return (
                          <div key={w.id}>
                            <div
                              style={{
                                display: "flex",
                                justifyContent: "space-between",
                                fontSize: 11.5,
                                marginBottom: 3,
                              }}
                            >
                              <span style={{ color: "#334155", fontWeight: 600 }}>
                                {w.label}
                                {isShortBurst && (
                                  <span
                                    style={{
                                      marginLeft: 6,
                                      fontSize: 9.5,
                                      fontWeight: 600,
                                      padding: "1px 5px",
                                      borderRadius: 999,
                                      background: isLowBurst ? "#fef2f2" : "#f1f5f9",
                                      color: isLowBurst ? "#b91c1c" : "#64748b",
                                    }}
                                    title="Short burst rate-limit guardrail — only switch away if running low; not a weekly pool to consume."
                                  >
                                    {isLowBurst ? "5h low · switch pool" : "burst guard"}
                                  </span>
                                )}
                              </span>
                              <span style={{ color: tone, fontWeight: 700 }}>
                                {isMetered ? `${w.remaining_percent.toFixed(1)}% left` : "Separate Pool · Active"}
                                {resetStr && (
                                  <span style={{ color: "#64748b", fontWeight: 400, marginLeft: 6 }}>
                                    ({resetStr})
                                  </span>
                                )}
                              </span>
                            </div>
                            {isMetered ? (
                              <div
                                style={{
                                  height: 6,
                                  borderRadius: 999,
                                  background: "#e2e8f0",
                                  overflow: "hidden",
                                }}
                              >
                                <div
                                  style={{
                                    width: `${Math.max(0, Math.min(100, w.remaining_percent))}%`,
                                    height: "100%",
                                    background: tone,
                                    borderRadius: 999,
                                  }}
                                />
                              </div>
                            ) : (
                              w.note && (
                                <div style={{ fontSize: 10.5, color: "#64748b", lineHeight: 1.35 }}>
                                  <InlineCodeText text={w.note} />
                                </div>
                              )
                            )}
                          </div>
                        );
                      })}
                      {sub.model_availability && Object.keys(sub.model_availability).length > 0 && (
                        <div
                          style={{
                            display: "flex",
                            flexWrap: "wrap",
                            gap: 4,
                            marginTop: 2,
                          }}
                        >
                          {quotaPoolModelLabels(
                            sub.provider,
                            Object.entries(sub.model_availability)
                              .filter(([, ok]) => ok)
                              .map(([modelName]) => modelName)
                          ).map((modelName) => (
                              <span
                                key={modelName}
                                style={{
                                  fontSize: 10,
                                  padding: "1px 6px",
                                  borderRadius: 999,
                                  background: "#e2e8f0",
                                  color: "#334155",
                                  fontFamily: "monospace",
                                }}
                              >
                                {modelName}
                              </span>
                            ))}
                        </div>
                      )}
                      {typeof sub.credits_balance === "number" && (
                        <div style={{ fontSize: 11, color: "#475569", marginTop: 2 }}>
                          Credits balance: <strong>{sub.credits_balance.toLocaleString()}</strong>
                        </div>
                      )}
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>

        <div>
          <div
            style={{
              fontSize: 11,
              fontWeight: 700,
              letterSpacing: "0.06em",
              color: "#475569",
              textTransform: "uppercase",
              marginBottom: 8,
            }}
          >
            Cluster Node Resources
          </div>
          {!resources || resources.nodes.length === 0 ? (
            <div style={{ fontSize: 12, color: "#64748b", padding: "6px 0" }}>
              {loading ? "Sampling cluster nodes…" : "No node resource data yet."}
            </div>
          ) : (
            <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
              {resources.nodes.map((n) => (
                <div
                  key={n.node_id}
                  style={{
                    border: "1px solid #e2e8f0",
                    borderRadius: 10,
                    padding: "9px 11px",
                    background: "#f8fafc",
                  }}
                >
                  <div
                    style={{
                      display: "flex",
                      justifyContent: "space-between",
                      alignItems: "center",
                      marginBottom: 6,
                    }}
                  >
                    <div style={{ fontWeight: 700, fontSize: 13, color: "#0f172a" }}>
                      {n.node_label}
                      <span
                        title={
                          n.role.toLowerCase() === "sandbox"
                            ? "Isolated Sandbox Node — explicit targeting only (excluded from automatic placement & cluster voting)"
                            : undefined
                        }
                        style={{
                          marginLeft: 6,
                          fontSize: 10,
                          fontWeight: 600,
                          padding: "1px 6px",
                          borderRadius: 999,
                          background: !n.online
                            ? "#fee2e2"
                            : n.role.toLowerCase() === "sandbox"
                              ? "#ede9fe"
                              : "#dcfce7",
                          color: !n.online
                            ? "#991b1b"
                            : n.role.toLowerCase() === "sandbox"
                              ? "#5b21b6"
                              : "#166534",
                        }}
                      >
                        {n.online ? n.role.toUpperCase() : "OFFLINE"}
                      </span>
                    </div>
                    <div style={{ fontSize: 11, color: "#475569" }}>
                      {n.online
                        ? `${n.logical_cpus} vCPU · ${
                            n.active_builders_known === false || n.error
                              ? "builders telemetry unavailable"
                              : `${n.active_builders} active builder${n.active_builders === 1 ? "" : "s"}${
                                  n.active_harnesses.length ? ` (${n.active_harnesses.join(", ")})` : ""
                                }`
                          }${
                            n.shared_hardware_peers && n.shared_hardware_peers.length > 0
                              ? ` · shared CPU/RAM w/ ${n.shared_hardware_peers.join(", ")}`
                              : ""
                          }`
                        : "Unreachable"}
                    </div>
                  </div>
                  {n.online && (
                    <div
                      style={{
                        display: "grid",
                        gridTemplateColumns: "repeat(3, minmax(0, 1fr))",
                        gap: 8,
                        fontSize: 11.5,
                      }}
                    >
                      <div>
                        <div style={{ color: "#64748b" }}>
                          CPU {n.cpu_usage_percent != null ? `${n.cpu_usage_percent.toFixed(1)}%` : "n/a"}
                        </div>
                        <div style={{ fontSize: 10.5, color: "#64748b" }}>
                          Load {n.load_avg_1m != null ? `${n.load_avg_1m.toFixed(2)}` : "n/a"}
                        </div>
                        <div style={{ height: 5, borderRadius: 999, background: "#e2e8f0", marginTop: 3 }}>
                          <div
                            style={{
                              width: `${Math.max(0, Math.min(100, n.cpu_usage_percent ?? 0))}%`,
                              height: "100%",
                              background: usageTone(n.cpu_usage_percent ?? 0),
                              borderRadius: 999,
                            }}
                          />
                        </div>
                      </div>
                      <div>
                        <div style={{ color: "#64748b" }}>
                          RAM {n.mem_used_percent.toFixed(0)}%
                        </div>
                        <div style={{ fontSize: 10.5, color: "#64748b" }}>
                          {(n.mem_used_mib / 1024).toFixed(1)}/{(n.mem_total_mib / 1024).toFixed(1)} GiB
                        </div>
                        <div style={{ height: 5, borderRadius: 999, background: "#e2e8f0", marginTop: 3 }}>
                          <div
                            style={{
                              width: `${Math.max(0, Math.min(100, n.mem_used_percent))}%`,
                              height: "100%",
                              background: usageTone(n.mem_used_percent),
                              borderRadius: 999,
                            }}
                          />
                        </div>
                      </div>
                      <div>
                        {(() => {
                          const hasDisk = n.disk_total_gib > 0;
                          const availPct = hasDisk
                            ? (n.disk_available_percent ?? Math.max(0, 100 - n.disk_used_percent))
                            : null;
                          const reservedGib = (n.disk_reserved_bytes ?? 0) / (1024 * 1024 * 1024);
                          const fillPct = availPct != null ? Math.max(0, Math.min(100, 100 - availPct)) : 0;
                          return (
                            <>
                              <div
                                style={{
                                  color: availPct != null && availPct < 10 ? "#dc2626" : "#64748b",
                                  fontWeight: availPct != null && availPct < 10 ? 700 : 400,
                                }}
                              >
                                Disk {availPct != null ? `${availPct.toFixed(1)}% free` : "n/a"}
                              </div>
                              <div style={{ fontSize: 10.5, color: "#64748b" }}>
                                {hasDisk
                                  ? `${n.disk_available_gib.toFixed(1)}/${n.disk_total_gib.toFixed(1)} GiB avail${
                                      reservedGib >= 0.5
                                        ? ` · ${n.disk_used_gib.toFixed(1)} GiB used (${reservedGib.toFixed(1)} GiB resv)`
                                        : ""
                                    }`
                                  : "disk telemetry unavailable"}
                              </div>
                              <div style={{ height: 5, borderRadius: 999, background: "#e2e8f0", marginTop: 3 }}>
                                <div
                                  style={{
                                    width: `${fillPct}%`,
                                    height: "100%",
                                    background: hasDisk ? usageTone(fillPct) : "#94a3b8",
                                    borderRadius: 999,
                                  }}
                                />
                              </div>
                            </>
                          );
                        })()}
                      </div>
                    </div>
                  )}
                  {n.online &&
                    n.active_builder_entries &&
                    n.active_builder_entries.some((e) => e.status === "waiting" || e.provider_backoff) && (
                      <div style={{ marginTop: 6, display: "flex", flexDirection: "column", gap: 4 }}>
                        {n.active_builder_entries
                          .filter((e) => e.status === "waiting" || e.provider_backoff)
                          .map((e, i) => {
                            const b = e.provider_backoff;
                            const att =
                              b?.attempt != null
                                ? b.max_attempts != null
                                  ? `attempt ${b.attempt}/${b.max_attempts}`
                                  : `attempt ${b.attempt}`
                                : null;
                            const nextRetry = b?.next_retry_at
                              ? `next retry ${new Date(b.next_retry_at).toLocaleTimeString()}`
                              : "next retry unknown";
                            return (
                              <div
                                key={`${e.project_id}:${e.harness}:${i}`}
                                style={{
                                  fontSize: 11,
                                  padding: "4px 8px",
                                  borderRadius: 6,
                                  background: "#fef3c7",
                                  color: "#92400e",
                                  border: "1px solid #fcd34d",
                                }}
                              >
                                <strong>WAIT</strong> · {e.project_id} ({e.harness})
                                {att ? ` · ${att}` : ""} · {nextRetry}
                                {b?.reason ? ` — ${b.reason}` : ""}
                              </div>
                            );
                          })}
                      </div>
                    )}
                </div>
              ))}
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
