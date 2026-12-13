import React, { useCallback, useEffect, useState } from "react";
import { bridgeApi } from "./client";
import type { ActiveSessionDto, AuthScope, PairedDeviceDto, PairingCodeDto } from "./types";

interface DevicesSessionsModalProps {
  open: boolean;
  connected: boolean;
  readOnly?: boolean;
  onNotify: (msg: string) => void;
  onClose: () => void;
}

const ALL_SCOPES: { id: AuthScope; label: string; desc: string }[] = [
  { id: "view", label: "View", desc: "Read state, chats, projects, and live event streams" },
  { id: "execute", label: "Execute", desc: "Send chat messages, queue/cancel work, steer builders" },
  { id: "admin", label: "Admin", desc: "Manage devices, profiles, snapshots, reset, and cluster ops" },
];

export const DevicesSessionsModal: React.FC<DevicesSessionsModalProps> = ({
  open,
  connected,
  readOnly = false,
  onNotify,
  onClose,
}) => {
  const [devices, setDevices] = useState<PairedDeviceDto[]>([]);
  const [sessions, setSessions] = useState<ActiveSessionDto[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);

  // Pair new device form
  const [pairLabel, setPairLabel] = useState("");
  const [pairSurface, setPairSurface] = useState("mobile");
  const [pairScopes, setPairScopes] = useState<AuthScope[]>(["view", "execute"]);
  const [issuedCode, setIssuedCode] = useState<PairingCodeDto | null>(null);

  const refresh = useCallback(async () => {
    if (!connected) return;
    setLoading(true);
    setError(null);
    try {
      const [devRes, sessRes] = await Promise.all([
        bridgeApi.listDevices(),
        bridgeApi.listActiveSessions(),
      ]);
      setDevices(devRes.devices ?? []);
      setSessions(sessRes.sessions ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [connected]);

  useEffect(() => {
    if (open && connected) {
      void refresh();
    }
  }, [open, connected, refresh]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  if (!open) return null;

  const togglePairScope = (scope: AuthScope) => {
    setPairScopes((prev) => {
      if (prev.includes(scope)) {
        const next = prev.filter((s) => s !== scope);
        return next.length > 0 ? next : ["view"];
      }
      return [...prev, scope];
    });
  };

  const handleIssuePairing = async (e: React.FormEvent) => {
    e.preventDefault();
    if (readOnly) return;
    setBusyId("pair");
    setError(null);
    try {
      const res = await bridgeApi.createPairingCode({
        label: pairLabel.trim() || "Remote Client",
        surface: pairSurface,
        ttl_secs: 300,
        scopes: pairScopes,
      });
      setIssuedCode(res.pairing);
      setPairLabel("");
      onNotify(`Issued pairing code ${res.pairing.code} (${pairScopes.join(", ")})`);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleToggleDeviceScope = async (device: PairedDeviceDto, scope: AuthScope) => {
    if (readOnly) return;
    const current = new Set<AuthScope>(device.scopes ?? ["view"]);
    if (current.has(scope)) {
      current.delete(scope);
      if (current.size === 0) current.add("view");
    } else {
      current.add(scope);
    }
    const nextScopes = Array.from(current);
    setBusyId(device.device_id);
    setError(null);
    try {
      const res = await bridgeApi.updateDeviceScopes(device.device_id, nextScopes);
      setDevices((prev) =>
        prev.map((d) => (d.device_id === device.device_id ? res.device : d))
      );
      onNotify(`Updated ${device.label} permissions → ${nextScopes.join(", ")}`);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleRevokeDevice = async (device: PairedDeviceDto) => {
    if (readOnly) return;
    if (!window.confirm(`Revoke device "${device.label}" (${device.device_id}) and disconnect its active sessions?`)) {
      return;
    }
    setBusyId(device.device_id);
    setError(null);
    try {
      await bridgeApi.revokeDevice(device.device_id);
      onNotify(`Revoked device ${device.label}`);
      await refresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const handleDisconnectSession = async (session: ActiveSessionDto) => {
    if (readOnly) return;
    setBusyId(session.session_id);
    setError(null);
    try {
      await bridgeApi.disconnectSession(session.session_id);
      onNotify(`Disconnected session ${session.device_label} (${session.remote_addr ?? session.transport})`);
      await refresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div
      className="modal-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
      role="dialog"
      aria-modal="true"
      aria-label="Devices and Active Sessions"
      style={{
        position: "fixed",
        inset: 0,
        background: "rgba(15, 23, 42, 0.55)",
        zIndex: 90,
        display: "flex",
        alignItems: "center",
        justifyContent: "center",
        padding: 16,
      }}
    >
      <div
        style={{
          background: "#fff",
          borderRadius: 12,
          border: "1px solid #cbd5e1",
          boxShadow: "0 20px 50px rgba(15, 23, 42, 0.28)",
          width: "min(860px, 96vw)",
          maxHeight: "88vh",
          display: "flex",
          flexDirection: "column",
          overflow: "hidden",
        }}
      >
        <div
          style={{
            padding: "14px 18px",
            borderBottom: "1px solid #e2e8f0",
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 12,
          }}
        >
          <div>
            <h3 style={{ margin: 0, fontSize: 16 }}>Connected Devices &amp; Active Remote Sessions</h3>
            <div style={{ fontSize: 12, color: "#64748b", marginTop: 2 }}>
              Remote administration requires authentication. Manage View, Execute, and Admin scopes per paired device.
            </div>
          </div>
          <div style={{ display: "flex", gap: 8 }}>
            <button className="pill-btn" onClick={() => void refresh()} disabled={loading || !connected}>
              {loading ? "Refreshing…" : "Refresh"}
            </button>
            <button className="pill-btn" onClick={onClose}>
              Close
            </button>
          </div>
        </div>

        <div style={{ padding: 18, overflowY: "auto", display: "flex", flexDirection: "column", gap: 18 }}>
          {readOnly && (
            <div
              style={{
                padding: "8px 12px",
                borderRadius: 8,
                background: "#fef3c7",
                border: "1px solid #f59e0b",
                color: "#92400e",
                fontSize: 12,
              }}
            >
              Replay mode is read-only — exit recorded replay to modify paired devices or sessions.
            </div>
          )}

          {error && (
            <div
              style={{
                padding: "8px 12px",
                borderRadius: 8,
                background: "#fef2f2",
                border: "1px solid #fecaca",
                color: "#b91c1c",
                fontSize: 12,
              }}
            >
              {error}
            </div>
          )}

          {/* Active Remote Sessions */}
          <section>
            <h4 style={{ margin: "0 0 8px", fontSize: 13, color: "#0f172a" }}>
              Active Remote Sessions ({sessions.length})
            </h4>
            {sessions.length === 0 ? (
              <div style={{ fontSize: 12, color: "#64748b", padding: "10px 12px", background: "#f8fafc", borderRadius: 8 }}>
                No active remote client sessions right now.
              </div>
            ) : (
              <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                {sessions.map((s) => (
                  <div
                    key={s.session_id}
                    style={{
                      border: "1px solid #e2e8f0",
                      borderRadius: 8,
                      padding: "10px 12px",
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 12,
                      background: "#f8fafc",
                    }}
                  >
                    <div style={{ fontSize: 12 }}>
                      <div style={{ fontWeight: 600, color: "#0f172a" }}>
                        {s.device_label}{" "}
                        <span style={{ fontWeight: 400, color: "#64748b" }}>
                          ({s.surface} · {s.transport} · {s.remote_addr ?? "unknown"})
                        </span>
                      </div>
                      <div style={{ marginTop: 4, display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                        {(s.scopes ?? []).map((sc) => (
                          <span
                            key={sc}
                            style={{
                              fontSize: 10,
                              fontWeight: 700,
                              padding: "2px 6px",
                              borderRadius: 999,
                              background:
                                sc === "admin" ? "#fee2e2" : sc === "execute" ? "#dbeafe" : "#e2e8f0",
                              color:
                                sc === "admin" ? "#991b1b" : sc === "execute" ? "#1e40af" : "#334155",
                            }}
                          >
                            {sc.toUpperCase()}
                          </span>
                        ))}
                        <span style={{ fontSize: 11, color: "#64748b" }}>
                          connected {new Date(s.connected_at).toLocaleTimeString()}
                        </span>
                      </div>
                    </div>
                    <button
                      className="mini-btn"
                      disabled={readOnly || busyId === s.session_id}
                      onClick={() => void handleDisconnectSession(s)}
                      style={{ color: "#b91c1c", borderColor: "#fca5a5" }}
                    >
                      {busyId === s.session_id ? "Disconnecting…" : "Disconnect"}
                    </button>
                  </div>
                ))}
              </div>
            )}
          </section>

          {/* Paired Devices */}
          <section>
            <h4 style={{ margin: "0 0 8px", fontSize: 13, color: "#0f172a" }}>
              Paired Devices ({devices.length})
            </h4>
            {devices.length === 0 ? (
              <div style={{ fontSize: 12, color: "#64748b", padding: "10px 12px", background: "#f8fafc", borderRadius: 8 }}>
                No paired remote devices yet. Issue a scoped pairing code below to connect a mobile or remote client.
              </div>
            ) : (
              <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                {devices.map((d) => (
                  <div
                    key={d.device_id}
                    style={{
                      border: "1px solid #e2e8f0",
                      borderRadius: 8,
                      padding: "10px 12px",
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 12,
                      flexWrap: "wrap",
                    }}
                  >
                    <div style={{ fontSize: 12 }}>
                      <div style={{ fontWeight: 600, color: "#0f172a" }}>
                        {d.label}{" "}
                        <span style={{ fontWeight: 400, color: "#64748b" }}>
                          · {d.surface} · <code>{d.device_id.slice(0, 12)}</code>
                        </span>
                      </div>
                      <div style={{ fontSize: 11, color: "#64748b", marginTop: 2 }}>
                        Last seen: {d.last_seen_at ? new Date(d.last_seen_at).toLocaleString() : "never"}
                      </div>
                    </div>

                    <div style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap" }}>
                      {ALL_SCOPES.map((sc) => {
                        const checked = (d.scopes ?? []).includes(sc.id);
                        return (
                          <label
                            key={sc.id}
                            title={sc.desc}
                            style={{
                              display: "inline-flex",
                              alignItems: "center",
                              gap: 4,
                              fontSize: 12,
                              cursor: readOnly ? "not-allowed" : "pointer",
                            }}
                          >
                            <input
                              type="checkbox"
                              checked={checked}
                              disabled={readOnly || busyId === d.device_id}
                              onChange={() => void handleToggleDeviceScope(d, sc.id)}
                            />
                            {sc.label}
                          </label>
                        );
                      })}
                      <button
                        className="mini-btn"
                        disabled={readOnly || busyId === d.device_id}
                        onClick={() => void handleRevokeDevice(d)}
                        style={{ color: "#b91c1c", borderColor: "#fca5a5" }}
                      >
                        Revoke
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </section>

          {/* Pair New Device */}
          <section
            style={{
              border: "1px solid #e2e8f0",
              borderRadius: 8,
              padding: 12,
              background: "#f8fafc",
            }}
          >
            <h4 style={{ margin: "0 0 8px", fontSize: 13, color: "#0f172a" }}>
              Issue Scoped Pairing Code
            </h4>
            <form onSubmit={(e) => void handleIssuePairing(e)} style={{ display: "flex", flexDirection: "column", gap: 10 }}>
              <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                <input
                  type="text"
                  placeholder="Device label (e.g. iPhone, Work Laptop)"
                  value={pairLabel}
                  onChange={(e) => setPairLabel(e.target.value)}
                  disabled={readOnly}
                  style={{ flex: 1, minWidth: 180 }}
                />
                <select
                  value={pairSurface}
                  onChange={(e) => setPairSurface(e.target.value)}
                  disabled={readOnly}
                >
                  <option value="mobile">Mobile</option>
                  <option value="desktop">Desktop</option>
                  <option value="studio">Studio</option>
                  <option value="cli">CLI</option>
                </select>
                <button
                  type="submit"
                  className="btn primary"
                  disabled={readOnly || !connected || busyId === "pair"}
                >
                  {busyId === "pair" ? "Issuing…" : "Generate Code"}
                </button>
              </div>
              <div style={{ display: "flex", gap: 14, flexWrap: "wrap", fontSize: 12 }}>
                {ALL_SCOPES.map((sc) => (
                  <label key={sc.id} title={sc.desc} style={{ display: "inline-flex", alignItems: "center", gap: 4 }}>
                    <input
                      type="checkbox"
                      checked={pairScopes.includes(sc.id)}
                      disabled={readOnly}
                      onChange={() => togglePairScope(sc.id)}
                    />
                    <strong>{sc.label}</strong>
                    <span style={{ color: "#64748b", fontSize: 11 }}>({sc.desc})</span>
                  </label>
                ))}
              </div>
            </form>
            {issuedCode && (
              <div
                style={{
                  marginTop: 10,
                  padding: "10px 12px",
                  borderRadius: 8,
                  background: "#ecfdf5",
                  border: "1px solid #6ee7b7",
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 12,
                }}
              >
                <div style={{ fontSize: 12 }}>
                  <div>
                    Pairing Code:{" "}
                    <code style={{ fontSize: 15, fontWeight: 700, letterSpacing: 1 }}>
                      {issuedCode.code}
                    </code>
                  </div>
                  <div style={{ color: "#065f46", fontSize: 11, marginTop: 2 }}>
                    Label: {issuedCode.label} · Scopes: {(issuedCode.scopes ?? []).join(", ")} · Expires{" "}
                    {new Date(issuedCode.expires_at).toLocaleTimeString()}
                  </div>
                </div>
                <button
                  className="mini-btn"
                  onClick={() => {
                    void navigator.clipboard?.writeText(issuedCode.code);
                    onNotify("Copied pairing code to clipboard");
                  }}
                >
                  Copy
                </button>
              </div>
            )}
          </section>
        </div>
      </div>
    </div>
  );
};
