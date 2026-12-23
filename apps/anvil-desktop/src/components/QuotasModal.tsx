import React, { useState } from "react";
import type {
  ClusterResourcesSnapshot,
  QuotaWindowDto,
  StartHarnessLoginRequest,
  SubscriptionQuotasSnapshot,
} from "../types";
import { RefreshIcon, XIcon } from "./AnvilIcon";

export function harnessLoginTargetForQuota(
  provider: string
): { harness: string; provider?: string } | null {
  const lower = provider.trim().toLowerCase();
  if (lower === "openai-codex") return { harness: "codex" };
  if (lower === "anthropic-claude") return { harness: "claude" };
  if (lower === "google-ai-ultra-external") {
    return { harness: "pi", provider: "google-ai-ultra" };
  }
  if (lower === "google-ai-ultra" || lower.startsWith("antigravity-")) {
    return { harness: "agy" };
  }
  if (lower === "google-gemini-api") return { harness: "gemini" };
  return null;
}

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

  const weeklyMin = pickMin(
    metered.filter((w) => {
      const k = w.window.trim().toLowerCase();
      return k === "weekly" || k === "7d";
    })
  );
  const otherLongMin = pickMin(
    metered.filter((w) => {
      const k = w.window.trim().toLowerCase();
      return !isShortBurstQuotaWindow(w.window, w.id) && k !== "weekly" && k !== "7d";
    })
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

interface QuotasModalProps {
  open: boolean;
  quotas?: SubscriptionQuotasSnapshot | null;
  resources?: ClusterResourcesSnapshot | null;
  onRefresh: () => Promise<void>;
  onStartHarnessLogin?: (req: StartHarnessLoginRequest) => Promise<void>;
  onClose: () => void;
}

function formatReset(secs?: number | null, resetsAt?: string | null): string {
  if (typeof secs === "number" && secs > 0) {
    const d = Math.floor(secs / 86400);
    const h = Math.floor((secs % 86400) / 3600);
    const m = Math.floor((secs % 3600) / 60);
    if (d > 0) return `resets in ${d}d ${h}h`;
    if (h > 0) return `resets in ${h}h ${m}m`;
    return `resets in ${Math.max(1, m)}m`;
  }
  if (resetsAt) {
    const ts = Date.parse(resetsAt);
    if (!Number.isNaN(ts)) {
      const diff = Math.max(0, Math.floor((ts - Date.now()) / 1000));
      if (diff > 0) return formatReset(diff, null);
    }
  }
  return "";
}

function barTone(remainingPct: number): string {
  if (remainingPct <= 15) return "danger";
  if (remainingPct <= 35) return "amber";
  return "emerald";
}

function usageTone(usedPct: number): string {
  if (usedPct >= 90) return "danger";
  if (usedPct >= 75) return "amber";
  return "emerald";
}

export const QuotasModal: React.FC<QuotasModalProps> = ({
  open,
  quotas,
  resources,
  onRefresh,
  onStartHarnessLogin,
  onClose,
}) => {
  const [refreshing, setRefreshing] = useState(false);
  const [loginBusyKey, setLoginBusyKey] = useState<string | null>(null);
  const [loginError, setLoginError] = useState<string | null>(null);
  const [quickHarness, setQuickHarness] = useState("codex");
  const [quickNode, setQuickNode] = useState("");
  const [quickDeviceAuth, setQuickDeviceAuth] = useState(false);

  if (!open) return null;

  const triggerLogin = async (key: string, req: StartHarnessLoginRequest) => {
    if (!onStartHarnessLogin || loginBusyKey) return;
    setLoginBusyKey(key);
    setLoginError(null);
    try {
      await onStartHarnessLogin(req);
      onClose();
    } catch (e) {
      setLoginError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoginBusyKey(null);
    }
  };

  const handleRefresh = async () => {
    setRefreshing(true);
    try {
      await onRefresh();
    } finally {
      setRefreshing(false);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card modal-lg"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-label="Subscription Quotas and Cluster Resources"
      >
        <div className="modal-head">
          <div>
            <h2 className="modal-title">Quotas &amp; Cluster Resources</h2>
            <p className="modal-subtitle">Read-only telemetry across subscriptions and nodes.</p>
          </div>
          <div className="modal-head-actions">
            <button
              type="button"
              className="btn-ghost-sm"
              disabled={refreshing}
              onClick={() => void handleRefresh()}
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
            {loginError && <div className="modal-alert error">{loginError}</div>}
            {onStartHarnessLogin && (
              <div className="telemetry-card">
                <div className="telemetry-head">
                  <div>
                    <div className="telemetry-title">In-App Harness Sign-In</div>
                    <div className="telemetry-sub">
                      Authenticate any CLI on local or remote peer nodes without SSH.
                    </div>
                  </div>
                </div>
                <div className="handoff-input-bar">
                  <select
                    className="text-input"
                    value={quickHarness}
                    onChange={(e) => setQuickHarness(e.target.value)}
                    aria-label="Harness"
                  >
                    <option value="codex">codex</option>
                    <option value="claude">claude</option>
                    <option value="pi">pi (google-ai-ultra)</option>
                    <option value="gemini">gemini</option>
                    <option value="agy">agy</option>
                  </select>
                  <select
                    className="text-input"
                    value={quickNode}
                    onChange={(e) => setQuickNode(e.target.value)}
                    aria-label="Target node"
                  >
                    <option value="">local (leader)</option>
                    {(resources?.nodes ?? []).map((n) => (
                      <option key={n.node_id} value={n.node_label}>
                        {n.node_label} {n.online ? "" : "(offline)"}
                      </option>
                    ))}
                  </select>
                  <label className="telemetry-sub" style={{ display: "flex", alignItems: "center", gap: 4 }}>
                    <input
                      type="checkbox"
                      checked={quickDeviceAuth}
                      onChange={(e) => setQuickDeviceAuth(e.target.checked)}
                    />
                    Device code
                  </label>
                  <button
                    type="button"
                    className="btn-primary-sm"
                    disabled={loginBusyKey !== null}
                    onClick={() =>
                      void triggerLogin("quick", {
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
              </div>
            )}
            <div className="section-label">Subscription Quotas</div>
            {!quotas || (quotas.subscriptions ?? []).length === 0 ? (
              <div className="drawer-empty">No subscription telemetry reported yet.</div>
            ) : (
              <div className="quota-grid">
                {(quotas.subscriptions ?? []).map((sub) => {
                  const loginTarget = harnessLoginTargetForQuota(sub.provider);
                  const needsAuth =
                    sub.status === "unconfigured" ||
                    (sub.status === "error" &&
                      /auth|login|sign.?in|401|403|oauth|expired|token/i.test(
                        `${sub.error ?? ""} ${sub.pool_note ?? ""}`
                      ));
                  const cardKey = `${sub.provider}:${sub.source_node}`;
                  return (
                  <div key={sub.provider} className="telemetry-card">
                    <div className="telemetry-head">
                      <div>
                        <div className="telemetry-title">{sub.display_name}</div>
                        <div className="telemetry-sub">
                          {sub.plan || sub.provider}
                          {sub.account ? ` · ${sub.account}` : ""}
                        </div>
                      </div>
                      <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
                        {onStartHarnessLogin && loginTarget && needsAuth && (
                          <button
                            type="button"
                            className="btn-primary-sm"
                            disabled={loginBusyKey !== null}
                            onClick={() =>
                              void triggerLogin(cardKey, {
                                harness: loginTarget.harness,
                                provider: loginTarget.provider ?? null,
                                target_node: sub.source_node || null,
                              })
                            }
                          >
                            {loginBusyKey === cardKey
                              ? "Starting…"
                              : sub.status === "unconfigured"
                                ? "Sign in"
                                : "Re-auth"}
                          </button>
                        )}
                        <span className={`mono-chip ${sub.status === "ok" ? "emerald" : ""}`}>
                          {sub.status}
                        </span>
                      </div>
                    </div>
                    {sub.error && <div className="probe-line warn">{sub.error}</div>}
                    {(sub.windows ?? []).map((w) => {
                      const isMetered = w.metered !== false;
                      const isBurst = isMetered && isShortBurstQuotaWindow(w.window, w.id);
                      const isLowBurst = isBurst && w.remaining_percent < 20;
                      const rem = Math.max(0, Math.min(100, w.remaining_percent));
                      return (
                        <div key={w.id} className="meter-row">
                          <div className="meter-labels">
                            <span>
                              {w.label}
                              {isBurst ? (isLowBurst ? " · 5h low (switch)" : " · burst guard") : ""}
                            </span>
                            <span className="mono-val">
                              {isMetered ? `${Math.round(rem)}% left` : "Active Pool"}
                              {formatReset(w.reset_after_secs, w.resets_at)
                                ? ` · ${formatReset(w.reset_after_secs, w.resets_at)}`
                                : ""}
                            </span>
                          </div>
                          {isMetered && (
                            <div className="meter-track">
                              <div
                                className={`meter-fill tone-${barTone(rem)}`}
                                style={{ width: `${rem}%` }}
                              />
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                  );
                })}
              </div>
            )}

            <div className="section-label">Cluster Nodes</div>
            {!resources || (resources.nodes ?? []).length === 0 ? (
              <div className="drawer-empty">No cluster node telemetry reported yet.</div>
            ) : (
              <div className="quota-grid">
                {(resources.nodes ?? []).map((node) => (
                  <div key={node.node_id} className="telemetry-card">
                    <div className="telemetry-head">
                      <div className="peer-tile-head">
                        <span className={`proj-dot ${node.online ? "online" : "offline"}`} />
                        <span className="telemetry-title">{node.node_label}</span>
                      </div>
                      <span className="mono-chip">
                        {node.role} ·{" "}
                        {node.active_builders_known === false || node.error
                          ? "builders unavailable"
                          : `${node.active_builders} builders`}
                      </span>
                    </div>

                    <div className="meter-row">
                      <div className="meter-labels">
                        <span>CPU ({node.logical_cpus} cores)</span>
                        <span className="mono-val">
                          {node.cpu_usage_percent != null
                            ? `${Math.round(node.cpu_usage_percent)}%`
                            : node.load_avg_1m != null
                              ? `load ${node.load_avg_1m.toFixed(2)}`
                              : "n/a"}
                        </span>
                      </div>
                      {node.cpu_usage_percent != null && (
                        <div className="meter-track">
                          <div
                            className={`meter-fill tone-${usageTone(node.cpu_usage_percent)}`}
                            style={{ width: `${Math.min(100, node.cpu_usage_percent)}%` }}
                          />
                        </div>
                      )}
                    </div>

                    <div className="meter-row">
                      <div className="meter-labels">
                        <span>Memory</span>
                        <span className="mono-val">
                          {(node.mem_used_mib / 1024).toFixed(1)} /{" "}
                          {(node.mem_total_mib / 1024).toFixed(1)} GiB (
                          {Math.round(node.mem_used_percent)}%)
                        </span>
                      </div>
                      <div className="meter-track">
                        <div
                          className={`meter-fill tone-${usageTone(node.mem_used_percent)}`}
                          style={{ width: `${Math.min(100, node.mem_used_percent)}%` }}
                        />
                      </div>
                    </div>

                    <div className="meter-row">
                      <div className="meter-labels">
                        <span>Disk ({node.disk_path || "/"})</span>
                        <span className="mono-val">
                          {node.disk_total_gib > 0 ? (
                            <>
                              {(node.disk_available_gib ?? Math.max(0, node.disk_total_gib - node.disk_used_gib)).toFixed(1)}{" "}
                              / {node.disk_total_gib.toFixed(1)} GiB avail (
                              {(node.disk_available_percent ?? Math.max(0, 100 - node.disk_used_percent)).toFixed(1)}% free)
                            </>
                          ) : (
                            "n/a"
                          )}
                        </span>
                      </div>
                      <div className="meter-track">
                        <div
                          className={`meter-fill tone-${usageTone(node.disk_total_gib > 0 ? node.disk_used_percent : 0)}`}
                          style={{ width: `${node.disk_total_gib > 0 ? Math.min(100, node.disk_used_percent) : 0}%` }}
                        />
                      </div>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
