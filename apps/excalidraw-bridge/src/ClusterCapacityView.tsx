import React, { useCallback, useEffect, useState } from "react";
import { bridgeApi } from "./client";
import { InlineCodeText } from "./InlineCodeText";
import { isShortBurstQuotaWindow, pickCompactQuotaWindow } from "./QuotasResourcesModal";
import { describeMachinePressure, peerUpdateDetail, quotaPillClass } from "./studioPolish";
import type {
  ClusterCapacityReportDto,
  ClusterUpdateStatusDto,
  MachineCapacityDto,
  NodeBuildInfoDto,
} from "./types";

interface ClusterCapacityViewProps {
  report: ClusterCapacityReportDto | null;
  loading: boolean;
  onRefresh: (force?: boolean) => void;
  onFocusIsoNode: (nodeId: string) => void;
  onInspectBuilding: (buildingId: string) => void;
  onOpenWorkItem?: (projectId: string, workItemId: string) => void;
}

function pct(val?: number | null): number {
  if (val === null || val === undefined || !Number.isFinite(val)) return 0;
  return Math.max(0, Math.min(100, Math.round(val)));
}

function pressureColor(p: MachineCapacityDto["pressure_level"]): string {
  switch (p) {
    case "critical":
      return "#dc2626";
    case "high":
      return "#ea580c";
    case "elevated":
      return "#d97706";
    case "offline":
      return "#64748b";
    default:
      return "#15803d";
  }
}

function fmtReset(secs?: number | null): string {
  if (!secs || secs <= 0) return "";
  if (secs < 3600) return `resets in ${Math.round(secs / 60)}m`;
  if (secs < 86400) return `resets in ${(secs / 3600).toFixed(1)}h`;
  return `resets in ${(secs / 86400).toFixed(1)}d`;
}

export const ClusterCapacityView: React.FC<ClusterCapacityViewProps> = ({
  report,
  loading,
  onRefresh,
  onFocusIsoNode,
  onInspectBuilding,
  onOpenWorkItem,
}) => {
  const [expandedPlacement, setExpandedPlacement] = useState<string | null>(null);
  const [updateStatus, setUpdateStatus] = useState<ClusterUpdateStatusDto | null>(null);
  const [updateBusy, setUpdateBusy] = useState(false);
  const [updateNotice, setUpdateNotice] = useState<string | null>(null);

  const loadUpdateStatus = useCallback(async () => {
    try {
      const resp = await bridgeApi.getClusterUpdateStatus();
      if (resp.ok && resp.status) {
        setUpdateStatus(resp.status);
      }
    } catch {
      // Ignore transient refresh errors when Studio is reconnecting.
    }
  }, []);

  useEffect(() => {
    void loadUpdateStatus();
    const timer = window.setInterval(() => {
      void loadUpdateStatus();
    }, 6000);
    return () => window.clearInterval(timer);
  }, [loadUpdateStatus]);

  const fmtBuild = (b?: NodeBuildInfoDto | null): string => {
    if (!b) return "pre-update binary";
    const sha8 = b.binary_sha256 ? b.binary_sha256.slice(0, 8) : "";
    return `v${b.version}@${b.git_sha}${b.git_dirty ? "*" : ""}${sha8 ? ` (${sha8})` : ""}`;
  };

  const handleToggleAutoUpdate = async () => {
    if (!updateStatus) return;
    setUpdateBusy(true);
    setUpdateNotice(null);
    try {
      const next = !updateStatus.policy.auto_update_enabled;
      const resp = await bridgeApi.updateClusterUpdatePolicy({ auto_update_enabled: next });
      if (resp.ok) {
        setUpdateNotice(
          next
            ? "Auto-update enabled: Leader will roll newer builds to peers one-by-one after draining active builders."
            : "Auto-update paused: peers will only update when triggered manually."
        );
        await loadUpdateStatus();
      }
    } catch (err) {
      setUpdateNotice(`Failed updating policy: ${String(err)}`);
    } finally {
      setUpdateBusy(false);
    }
  };

  const handleRollout = async (nodeId?: string) => {
    setUpdateBusy(true);
    setUpdateNotice(null);
    try {
      const resp = await bridgeApi.triggerClusterUpdateRollout({
        ...(nodeId ? { node_id: nodeId } : {}),
        force: false,
      });
      if (resp.ok && resp.result) {
        setUpdateNotice(resp.result.message);
        await loadUpdateStatus();
      }
    } catch (err) {
      setUpdateNotice(`Rollout failed: ${String(err)}`);
    } finally {
      setUpdateBusy(false);
    }
  };

  const handleRollback = async (nodeId: string, label: string) => {
    setUpdateBusy(true);
    setUpdateNotice(null);
    try {
      const resp = await bridgeApi.rollbackPeerUpdate({ node_id: nodeId, force: false });
      if (resp.ok && resp.result) {
        setUpdateNotice(`Rollback (${label}): ${resp.result.status} — ${resp.result.detail}`);
        await loadUpdateStatus();
      }
    } catch (err) {
      setUpdateNotice(`Rollback failed: ${String(err)}`);
    } finally {
      setUpdateBusy(false);
    }
  };

  const machines = report?.machines ?? [];
  const sharedPools = (report?.shared_host_pools ?? []).filter(
    (p) => p.member_node_ids.length > 1
  );
  const quotas = report?.provider_quotas ?? [];
  const placements = report?.recent_placements ?? [];
  // Zero machines is only a fact once a sample has arrived.
  const sampled = report != null && (machines.length > 0 || !loading);
  const countOf = (n: number) => (sampled ? n : "—");

  return (
    <div className="wb-fullscreen-view">
      <header className="wb-view-header">
        <div>
          <h2>Cluster Capacity &amp; Resource Allocation</h2>
          <p className="wb-muted">
            Live CPU, RAM, disk pressure, active/waiting agents, harnesses, provider quotas,
            and exact reasons each task was placed on Ubuntu, Arch, or Mac.
          </p>
        </div>
        <div className="wb-header-stats">
          <span className="wb-pill-muted">
            {sampled
              ? `${machines.filter((m) => m.online).length}/${machines.length} machines online`
              : "— machines online"}
          </span>
          <button
            type="button"
            className="btn-ghost-xs"
            onClick={() => onFocusIsoNode("cluster_mesh")}
          >
            Focus Mesh in Factory
          </button>
          <button
            type="button"
            className="btn-secondary-sm"
            onClick={() => onRefresh(true)}
            disabled={loading}
          >
            {loading ? "Sampling…" : "↻ Live Sample"}
          </button>
        </div>
      </header>

      <div className="wb-view-scroll">
        {/* Leader-Pushed Drain-Safe Fleet Auto-Update */}
        {updateStatus && (
          <section className="wb-section-block" data-testid="fleet-auto-update">
            <div
              style={{
                display: "flex",
                flexWrap: "wrap",
                alignItems: "center",
                justifyContent: "space-between",
                gap: 10,
                marginBottom: 8,
              }}
            >
              <div>
                <h3 className="wb-block-heading" style={{ marginBottom: 2 }}>
                  Fleet Auto-Update &amp; Binary Rollout
                </h3>
                <div className="wb-muted" style={{ fontSize: 12 }}>
                  Leader <strong>{updateStatus.leader_label}</strong>:{" "}
                  <code>{fmtBuild(updateStatus.leader_build)}</code> ·{" "}
                  <span>{updateStatus.leader_build.target_triple}</span> ·{" "}
                  <span>
                    {updateStatus.staged_releases.length} staged target
                    {updateStatus.staged_releases.length === 1 ? "" : "s"}
                  </span>
                </div>
              </div>
              <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
                <button
                  type="button"
                  className={
                    updateStatus.policy.auto_update_enabled
                      ? "btn-secondary-sm"
                      : "btn-ghost-xs"
                  }
                  onClick={() => void handleToggleAutoUpdate()}
                  disabled={updateBusy}
                  title="Automatically roll newer leader builds to matching peers after draining active builders"
                >
                  {updateStatus.policy.auto_update_enabled
                    ? "● Auto-Update: ON (Drain-Safe)"
                    : "○ Auto-Update: OFF"}
                </button>
                <button
                  type="button"
                  className="btn-secondary-sm"
                  onClick={() => void handleRollout()}
                  disabled={updateBusy || updateStatus.outdated_peer_count === 0}
                >
                  {updateStatus.outdated_peer_count > 0
                    ? `⬆ Roll Out (${updateStatus.outdated_peer_count} outdated)`
                    : "✓ Fleet Up to Date"}
                </button>
                <button
                  type="button"
                  className="btn-ghost-xs"
                  onClick={() => void loadUpdateStatus()}
                  disabled={updateBusy}
                  title="Refresh fleet update status"
                  aria-label="Refresh fleet update status"
                >
                  ↻
                </button>
              </div>
            </div>

            {updateNotice && (
              <div
                style={{
                  marginBottom: 8,
                  padding: "7px 10px",
                  borderRadius: 8,
                  background: "#f1f5f9",
                  border: "1px solid #cbd5e1",
                  fontSize: 12,
                }}
              >
                {updateNotice}
              </div>
            )}

            {updateStatus.peers.length === 0 ? (
              <div className="wb-empty-card">
                No remote peer daemons registered yet — peers that join over the mesh will
                automatically sync updates from {updateStatus.leader_label}.
              </div>
            ) : (
              <div style={{ display: "grid", gap: 8 }}>
                {updateStatus.peers.map((p) => {
                  const st = p.update_status;
                  const stateLabel = !p.online
                    ? "offline"
                    : st?.draining_for_update
                      ? `draining (${st.active_builders} active)`
                      : st?.state ?? (p.up_to_date ? "up_to_date" : "outdated");
                  const badgeColor = !p.online
                    ? "#64748b"
                    : st?.state === "failed" || st?.state === "rolled_back"
                      ? "#dc2626"
                      : st?.draining_for_update ||
                          st?.state === "downloading" ||
                          st?.state === "verifying" ||
                          st?.state === "swapping" ||
                          st?.state === "restarting"
                        ? "#d97706"
                        : p.up_to_date
                          ? "#15803d"
                          : "#0284c7";
                  const detail = peerUpdateDetail(p);
                  return (
                    <div
                      key={p.node_id}
                      style={{
                        border: "1px solid #cbd5e1",
                        borderLeft: `4px solid ${badgeColor}`,
                        borderRadius: 10,
                        padding: "9px 12px",
                        background: "#ffffff",
                        display: "flex",
                        flexWrap: "wrap",
                        justifyContent: "space-between",
                        alignItems: "center",
                        gap: 10,
                        fontSize: 12.5,
                      }}
                    >
                      <div>
                        <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
                          <strong>{p.label}</strong>
                          <span
                            style={{
                              fontSize: 11,
                              fontWeight: 600,
                              color: badgeColor,
                              background: `${badgeColor}18`,
                              padding: "1px 7px",
                              borderRadius: 999,
                            }}
                          >
                            {p.up_to_date && p.online && !st?.draining_for_update
                              ? "UP TO DATE"
                              : stateLabel.toUpperCase()}
                          </span>
                          <code style={{ fontSize: 11.5 }}>{fmtBuild(p.current_build)}</code>
                          {p.target_triple && (
                            <span className="wb-muted" style={{ fontSize: 11 }}>
                              [{p.target_triple}]
                            </span>
                          )}
                        </div>
                        {detail && (
                          <div className="wb-muted" style={{ fontSize: 11.5, marginTop: 3 }}>
                            {detail}
                          </div>
                        )}
                      </div>
                      <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                        {p.online && p.update_available && (
                          <button
                            type="button"
                            className="btn-secondary-sm"
                            onClick={() => void handleRollout(p.node_id)}
                            disabled={updateBusy}
                          >
                            ⬆ Update
                          </button>
                        )}
                        {p.online && st?.can_rollback && (
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            onClick={() => void handleRollback(p.node_id, p.label)}
                            disabled={updateBusy}
                            title={`Roll back to .prev (${st.rollback_sha256?.slice(0, 8) ?? "backup"})`}
                          >
                            ↩ Rollback (.prev)
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </section>
        )}

        {/* Shared Physical Hardware Pools (AA-011) */}
        {sharedPools.length > 0 && (
          <section className="wb-section-block" data-testid="shared-hardware-pools">
            <h3 className="wb-block-heading">
              Shared Physical Hardware Pools ({sharedPools.length})
            </h3>
            <div style={{ display: "grid", gap: 10 }}>
              {sharedPools.map((pool) => (
                <div
                  key={pool.physical_host_id}
                  style={{
                    border: "1px solid #cbd5e1",
                    borderLeft: "4px solid #0284c7",
                    borderRadius: 10,
                    padding: "10px 14px",
                    background: "#f8fafc",
                    display: "flex",
                    flexWrap: "wrap",
                    justifyContent: "space-between",
                    gap: 8,
                    fontSize: 12.5,
                  }}
                >
                  <div>
                    <strong>{pool.physical_host_label}</strong>{" "}
                    <span className="wb-muted">
                      ({pool.member_node_labels.join(" + ")} share physical CPU &amp; RAM;{" "}
                      {pool.independent_disks_count} independent filesystems)
                    </span>
                  </div>
                  <div style={{ display: "flex", gap: 12, flexWrap: "wrap" }}>
                    <span>
                      <strong>{pool.logical_cpus}</strong> shared vCPU
                      {pool.cpu_usage_percent != null
                        ? ` (${Math.round(pool.cpu_usage_percent)}%)`
                        : ""}
                    </span>
                    <span>
                      <strong>
                        {(pool.mem_used_mib / 1024).toFixed(1)}/
                        {(pool.mem_total_mib / 1024).toFixed(1)} GiB
                      </strong>{" "}
                      shared RAM
                    </span>
                    <span>
                      <strong>{pool.combined_active_builders}</strong> combined active builders
                    </span>
                  </div>
                </div>
              ))}
            </div>
          </section>
        )}

        {/* Machines Grid */}
        <section className="wb-section-block">
          <h3 className="wb-block-heading">Machines ({countOf(machines.length)})</h3>
          {machines.length === 0 ? (
            <div className="wb-empty-card" role="status">
              {sampled ? "No cluster machines reported yet." : "Waiting for the first machine sample…"}
            </div>
          ) : (
            <div className="wb-machine-grid">
              {machines.map((m) => {
                const cpuP = pct(m.cpu_usage_percent);
                const ramP = pct(m.mem_used_percent);
                const diskP = pct(m.disk_used_percent);
                const color = pressureColor(m.pressure_level);
                const pressure = describeMachinePressure(m);
                return (
                  <article
                    key={m.node_id}
                    className={`wb-machine-card ${m.online ? "" : "offline"}`}
                    style={{ borderTopColor: color }}
                  >
                    <div className="wb-machine-head">
                      <div className="wb-machine-title">
                        <h4>
                          <span className="wb-machine-name" title={m.node_label}>
                            {m.node_label}
                          </span>
                          {m.role.toLowerCase() === "sandbox" && (
                            <span
                              title="Isolated Sandbox Node — explicit targeting only (excluded from automatic placement & cluster voting)"
                              style={{
                                marginLeft: 6,
                                fontSize: 10,
                                fontWeight: 700,
                                letterSpacing: "0.04em",
                                padding: "1px 6px",
                                borderRadius: 999,
                                background: "rgba(139, 92, 246, 0.16)",
                                color: "#a78bfa",
                                border: "1px solid rgba(167, 139, 250, 0.45)",
                                verticalAlign: "middle",
                              }}
                            >
                              SANDBOX
                            </span>
                          )}
                        </h4>
                        <div className="wb-meta-xs">
                          {m.os} ({m.arch}) · {m.environment} · role: {m.role}
                          {m.shared_hardware_peers && m.shared_hardware_peers.length > 0 && (
                            <> · shared CPU/RAM with {m.shared_hardware_peers.join(", ")}</>
                          )}
                        </div>
                      </div>
                      <span
                        className="wb-pressure-badge"
                        style={{ background: color }}
                        title={pressure.title}
                      >
                        {pressure.label}
                      </span>
                    </div>

                    <div className="wb-availability-line">
                      <strong>Availability:</strong> {m.estimated_availability}
                    </div>

                    <div className="wb-meter-stack">
                      <div className="wb-meter-row">
                        <span>CPU ({m.logical_cpus} cores)</span>
                        <strong>
                          {m.cpu_usage_percent !== null && m.cpu_usage_percent !== undefined
                            ? `${cpuP}%`
                            : "—"}
                        </strong>
                      </div>
                      <div className="wb-meter-track">
                        <div
                          className="wb-meter-fill"
                          style={{
                            width: `${cpuP}%`,
                            background: cpuP > 85 ? "#dc2626" : cpuP > 65 ? "#d97706" : "#0284c7",
                          }}
                        />
                      </div>

                      <div className="wb-meter-row">
                        <span>
                          RAM ({Math.round(m.mem_used_mib / 1024 * 10) / 10}/
                          {Math.round(m.mem_total_mib / 1024 * 10) / 10} GiB)
                        </span>
                        <strong>{ramP}%</strong>
                      </div>
                      <div className="wb-meter-track">
                        <div
                          className="wb-meter-fill"
                          style={{
                            width: `${ramP}%`,
                            background: ramP > 85 ? "#dc2626" : ramP > 70 ? "#d97706" : "#7c3aed",
                          }}
                        />
                      </div>

                      <div className="wb-meter-row">
                        <span>
                          {m.disk_total_gib > 0 ? (
                            <>
                              Disk ({m.disk_available_gib.toFixed(1)}/{m.disk_total_gib.toFixed(1)} GiB avail
                              {m.disk_reserved_gib && m.disk_reserved_gib >= 0.5
                                ? `, ${m.disk_used_gib.toFixed(1)} GiB used, ${m.disk_reserved_gib.toFixed(1)} GiB resv`
                                : ""}
                              )
                            </>
                          ) : (
                            <>Disk (telemetry unavailable)</>
                          )}
                        </span>
                        <strong>
                          {m.disk_total_gib > 0 && m.disk_available_percent != null
                            ? `${m.disk_available_percent.toFixed(1)}% free`
                            : "n/a"}
                        </strong>
                      </div>
                      <div className="wb-meter-track">
                        <div
                          className="wb-meter-fill"
                          style={{
                            width: `${m.disk_total_gib > 0 ? diskP : 0}%`,
                            background:
                              m.disk_total_gib <= 0
                                ? "#94a3b8"
                                : diskP > 88
                                  ? "#dc2626"
                                  : diskP > 75
                                    ? "#d97706"
                                    : "#059669",
                          }}
                        />
                      </div>
                    </div>

                    <div className="wb-kv-row" style={{ marginTop: 10 }}>
                      <span>
                        Active Agents:{" "}
                        <strong>
                          {m.active_builders_known === false && m.active_agents.length === 0
                            ? "unavailable"
                            : Math.max(m.active_agents.length, m.active_builders ?? 0)}
                        </strong>
                      </span>
                      <span>
                        Waiting: <strong>{m.waiting_agents_count}</strong>
                      </span>
                    </div>

                    {m.active_agents.length > 0 && (
                      <div className="wb-list-compact" style={{ marginTop: 6 }}>
                        {m.active_agents.map((ag, idx) => {
                          const isWaiting = ag.status === "waiting" || Boolean(ag.provider_backoff);
                          const b = ag.provider_backoff;
                          const att =
                            b?.attempt != null
                              ? b.max_attempts != null
                                ? `${b.attempt}/${b.max_attempts}`
                                : `#${b.attempt}`
                              : null;
                          const retryLabel = b?.next_retry_at
                            ? `next retry ${new Date(b.next_retry_at).toLocaleTimeString()}`
                            : "next retry unknown";
                          return (
                            <article
                              key={`${ag.project_id}:${ag.harness}:${idx}`}
                              className="wb-active-agent-card"
                            >
                              <div className="wb-iv-head">
                                <button
                                  type="button"
                                  className="wb-agent-title-btn"
                                  onClick={() =>
                                    onInspectBuilding(`builder:${ag.project_id}:${ag.harness}`)
                                  }
                                  title={`Inspect ${ag.project_id} (${ag.harness}) builder`}
                                >
                                  {ag.project_id} ({ag.harness})
                                </button>
                                <div className="wb-chip-wrap">
                                  {ag.work_item_id && onOpenWorkItem && (
                                    <button
                                      type="button"
                                      className="btn-link-chip"
                                      onClick={() =>
                                        onOpenWorkItem(ag.project_id, ag.work_item_id!)
                                      }
                                    >
                                      Work {ag.work_item_id}
                                    </button>
                                  )}
                                  <span
                                    className="wb-pill-muted"
                                    style={
                                      isWaiting
                                        ? {
                                            background: "#fef3c7",
                                            color: "#92400e",
                                            border: "1px solid #f59e0b",
                                          }
                                        : undefined
                                    }
                                  >
                                    {isWaiting ? (att ? `WAIT ${att}` : "WAIT") : ag.status}
                                  </span>
                                </div>
                              </div>
                              <div className="wb-meta-xs">
                                {ag.model}
                                {ag.work_title ? ` · ${ag.work_title}` : ""}
                                {ag.turn_id ? ` · turn ${ag.turn_id.slice(0, 8)}` : ""}
                              </div>
                              {isWaiting && b && (
                                <div
                                  className="wb-meta-xs"
                                  style={{ color: "#92400e", marginTop: 2 }}
                                >
                                  Backoff: {b.reason} · {retryLabel}
                                </div>
                              )}
                            </article>
                          );
                        })}
                      </div>
                    )}

                    {/* ANV-22: Per-machine remaining provider quotas */}
                    {m.provider_quotas && m.provider_quotas.length > 0 && (
                      <div style={{ marginTop: 8, paddingTop: 6, borderTop: "1px dashed #e2e8f0" }}>
                        <div className="wb-meta-xs" style={{ fontWeight: 600, marginBottom: 4 }}>
                          Node Provider Quotas
                        </div>
                        <div className="wb-chip-wrap">
                          {m.provider_quotas.map((q) => {
                            const picked = pickCompactQuotaWindow(q.windows, 20);
                            const lowest = picked ? picked.window.remaining_percent : 100;
                            const unmeteredOnly = !picked && q.windows.some((w) => w.metered === false);
                            return (
                              <span
                                key={`${m.node_id}:${q.provider}`}
                                className={quotaPillClass(q.status, picked ? lowest : null)}
                                title={[
                                  q.error,
                                  ...q.windows.map((w) =>
                                    w.metered === false
                                      ? `${w.label}: Active pool`
                                      : `${w.label}: ${Math.round(w.remaining_percent)}% left`
                                  ),
                                ]
                                  .filter(Boolean)
                                  .join(" · ")}
                              >
                                {q.display_name}:{" "}
                                {q.status === "error" || q.status === "unconfigured"
                                  ? q.status
                                  : picked
                                  ? `${Math.round(lowest)}% left${picked.isLowBurst ? " (5h low)" : ""}`
                                  : unmeteredOnly
                                    ? "Active pool"
                                    : q.status}
                              </span>
                            );
                          })}
                        </div>
                      </div>
                    )}

                    <div className="wb-chip-wrap" style={{ marginTop: 8 }}>
                      {m.available_harnesses.map((h) => (
                        <span key={h} className="wb-pill-blue">
                          {h}
                        </span>
                      ))}
                      {m.capabilities.slice(0, 5).map((cap) => (
                        <span key={cap} className="wb-pill-muted">
                          {cap}
                        </span>
                      ))}
                    </div>

                    {m.error && <div className="wb-alert-error">{m.error}</div>}
                  </article>
                );
              })}
            </div>
          )}
        </section>

        {/* Provider Quotas */}
        <section className="wb-section-block">
          <h3 className="wb-block-heading">Remaining Provider Quotas ({countOf(quotas.length)})</h3>
          {quotas.length === 0 ? (
            <div className="wb-empty-xs">
              {sampled ? "No provider quota snapshots available." : "Loading provider quotas…"}
            </div>
          ) : (
            <div className="wb-quota-grid">
              {quotas.map((q) => (
                <div key={`${q.provider}:${q.source_node}`} className="wb-section-box">
                  <div className="wb-iv-head">
                    <strong>{q.display_name}</strong>
                    <span className={q.status === "error" ? "wb-pill-danger" : "wb-pill-muted"}>
                      {q.status === "error" ? "error" : q.plan || q.status} · {q.source_node}
                    </span>
                  </div>
                  <div className="wb-meta-xs">
                    Harnesses: {q.harnesses.join(", ") || "—"}
                    {q.credits_balance !== null && q.credits_balance !== undefined
                      ? ` · Credits $${q.credits_balance.toFixed(2)}`
                      : ""}
                  </div>
                  {q.windows.map((w) => {
                    const isMetered = w.metered !== false;
                    const isBurst = isMetered && isShortBurstQuotaWindow(w.window, w.id);
                    const isLowBurst = isBurst && w.remaining_percent < 20;
                    return (
                    <div key={w.id} style={{ marginTop: 8 }}>
                      <div className="wb-meter-row">
                        <span>
                          {w.label}
                          {isBurst && (
                            <span className="wb-meta-xs" style={{ marginLeft: 6, color: isLowBurst ? "#dc2626" : undefined }}>
                              ({isLowBurst ? "5h low · switch pool" : "burst guard"})
                            </span>
                          )}
                        </span>
                        <strong>
                          {isMetered ? `${Math.round(w.remaining_percent)}% left` : "Active pool"}{" "}
                          <span className="wb-meta-xs">{fmtReset(w.reset_after_secs)}</span>
                        </strong>
                      </div>
                      {isMetered && (
                        <div className="wb-meter-track">
                          <div
                            className="wb-meter-fill"
                            style={{
                              width: `${pct(w.remaining_percent)}%`,
                              background:
                                w.remaining_percent < 15
                                  ? "#dc2626"
                                  : w.remaining_percent < 35
                                    ? "#d97706"
                                    : "#15803d",
                            }}
                          />
                        </div>
                      )}
                    </div>
                    );
                  })}
                  {q.error && <div className="wb-meta-xs">{q.error}</div>}
                </div>
              ))}
            </div>
          )}
        </section>

        {/* Placement Decisions Audit */}
        <section className="wb-section-block">
          <h3 className="wb-block-heading">
            Why Tasks Were Placed Where ({countOf(placements.length)})
          </h3>
          {placements.length === 0 ? (
            <div className="wb-empty-card">
              {sampled
                ? "No placement decisions recorded yet. Dispatch a task or send a chat message to see candidate scoring across Ubuntu, Arch, and Mac nodes."
                : "Loading placement decisions…"}
            </div>
          ) : (
            <div className="wb-list-compact">
              {placements.map((pl) => {
                const isOpen = expandedPlacement === pl.decision_id;
                return (
                  <div key={pl.decision_id} className="wb-placement-card">
                    <div className="wb-iv-head">
                      <div>
                        <strong>
                          {pl.chosen_node_label || pl.chosen_node_id || "Unplaced"}
                        </strong>{" "}
                        <span className="wb-pill-blue">{pl.strategy}</span>
                        {pl.project_id && (
                          <span className="wb-pill-muted">{pl.project_id}</span>
                        )}
                      </div>
                      <button
                        type="button"
                        className="btn-ghost-xs"
                        aria-expanded={isOpen}
                        aria-label={
                          isOpen
                            ? `Hide candidate nodes for ${pl.chosen_node_label || pl.chosen_node_id || pl.decision_id}`
                            : `Show ${pl.candidates.length} candidate nodes for ${pl.chosen_node_label || pl.chosen_node_id || pl.decision_id}`
                        }
                        onClick={() =>
                          setExpandedPlacement(isOpen ? null : pl.decision_id)
                        }
                      >
                        {isOpen ? "Hide Candidates" : `Candidates (${pl.candidates.length})`}
                      </button>
                    </div>
                    <div className="wb-placement-summary">
                      <InlineCodeText text={pl.task_summary} />
                    </div>
                    <ul className="wb-reason-list">
                      {pl.reasons.map((r, i) => (
                        <li key={i}>
                          <InlineCodeText text={r} />
                        </li>
                      ))}
                    </ul>
                    {isOpen && pl.candidates.length > 0 && (
                      <div className="wb-candidate-table">
                        {pl.candidates.map((c) => (
                          <div
                            key={c.node_id}
                            className={`wb-candidate-row ${c.eligible ? "" : "rejected"}`}
                          >
                            <strong>{c.node_label}</strong>
                            <span>Score: {c.score}</span>
                            <span>
                              CPU {c.cpu_usage_percent != null ? `${Math.round(c.cpu_usage_percent)}%` : "—"} · RAM{" "}
                              {c.mem_used_percent != null ? `${Math.round(c.mem_used_percent)}%` : "—"}
                              {c.disk_available_gib != null
                                ? ` · Disk ${c.disk_available_gib.toFixed(1)} GiB${c.disk_available_percent != null ? ` (${c.disk_available_percent.toFixed(0)}%)` : ""}`
                                : ""}
                            </span>
                            <span>
                              Builders: {c.active_builders_known === false ? "?" : c.active_builders}
                              {c.combined_host_active_builders != null &&
                              c.combined_host_active_builders !== c.active_builders
                                ? ` (host ${c.combined_host_active_builders})`
                                : ""}
                              {c.has_existing_repo ? " · repo✓" : ""}
                              {c.has_warm_build_cache ? " · cache✓" : ""}
                            </span>
                            <span className="wb-meta-xs">
                              {c.rejection_reason || (c.eligible ? "eligible" : "ineligible")}
                            </span>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </section>
      </div>
    </div>
  );
};
