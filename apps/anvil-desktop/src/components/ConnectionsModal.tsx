import React, { useState } from "react";
import { desktopApi } from "../ipc";
import type {
  ConnectionKind,
  ConnectionProbeResult,
  DesktopPreferences,
  DesktopSnapshot,
  DiscoveredMeshPeer,
} from "../types";
import { RefreshIcon, XIcon } from "./AnvilIcon";

export type ConnectionsModalTab = "connections" | "pair" | "preferences";

interface ConnectionsModalProps {
  open: boolean;
  initialTab: ConnectionsModalTab;
  snapshot: DesktopSnapshot;
  onClose: () => void;
  onSnapshot: (snap: DesktopSnapshot) => void;
}

export const ConnectionsModal: React.FC<ConnectionsModalProps> = ({
  open,
  initialTab,
  snapshot,
  onClose,
  onSnapshot,
}) => {
  const [tab, setTab] = useState<ConnectionsModalTab>(initialTab);
  const [probes, setProbes] = useState<Record<string, ConnectionProbeResult>>({});
  const [probingId, setProbingId] = useState<string | null>(null);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  // Add / edit profile state
  const [showAddForm, setShowAddForm] = useState(false);
  const [newName, setNewName] = useState("");
  const [newUrl, setNewUrl] = useState("http://127.0.0.1:4180");
  const [newStudioUrl, setNewStudioUrl] = useState("");
  const [newKind, setNewKind] = useState<ConnectionKind>("remote");
  const [newToken, setNewToken] = useState("");

  // Mesh discovery
  const [meshPeers, setMeshPeers] = useState<DiscoveredMeshPeer[]>([]);
  const [discoveringMesh, setDiscoveringMesh] = useState(false);

  // Pairing state
  const activeProfile = snapshot.profiles.find((p) => p.id === snapshot.active_profile_id);
  const [pairUrl, setPairUrl] = useState(activeProfile?.base_url || "http://127.0.0.1:4180");
  const [pairCode, setPairCode] = useState("");
  const [pairName, setPairName] = useState("");
  const [pairLabel, setPairLabel] = useState("");
  const [pairing, setPairing] = useState(false);

  // Sync tab when reopened with a specific tab
  React.useEffect(() => {
    if (open) {
      setTab(initialTab);
      setErrorMsg(null);
      setStatusMsg(null);
      if (activeProfile?.base_url) {
        setPairUrl(activeProfile.base_url);
      }
    }
  }, [open, initialTab, activeProfile?.base_url]);

  if (!open) return null;

  const handleProbe = async (baseUrl: string, profileId?: string) => {
    const key = profileId ?? baseUrl;
    setProbingId(key);
    setErrorMsg(null);
    try {
      const res = await desktopApi.probeConnection(baseUrl, profileId);
      setProbes((prev) => ({ ...prev, [key]: res }));
    } catch (e) {
      setErrorMsg(String(e));
    } finally {
      setProbingId(null);
    }
  };

  const handleSwitch = async (profileId: string) => {
    setErrorMsg(null);
    try {
      const snap = await desktopApi.switchConnectionProfile(profileId);
      onSnapshot(snap);
      setStatusMsg("Switched active daemon connection.");
    } catch (e) {
      setErrorMsg(String(e));
    }
  };

  const handleDelete = async (profileId: string) => {
    setErrorMsg(null);
    try {
      const snap = await desktopApi.deleteConnectionProfile(profileId);
      onSnapshot(snap);
    } catch (e) {
      setErrorMsg(String(e));
    }
  };

  const handleSaveNew = async (switchImmediately: boolean) => {
    setErrorMsg(null);
    try {
      const snap = await desktopApi.upsertConnectionProfile({
        name: newName.trim() || newUrl.trim(),
        baseUrl: newUrl.trim(),
        studioUrl: newStudioUrl.trim() || null,
        kind: newKind,
        bearerToken: newToken.trim() || null,
        switchImmediately,
      });
      onSnapshot(snap);
      setShowAddForm(false);
      setNewName("");
      setNewStudioUrl("");
      setNewToken("");
      setStatusMsg(switchImmediately ? "Saved and connected." : "Connection saved.");
    } catch (e) {
      setErrorMsg(String(e));
    }
  };

  const handleQuickConnectPeer = async (name: string, baseUrl: string, kind: ConnectionKind) => {
    setErrorMsg(null);
    try {
      const existing = snapshot.profiles.find(
        (p) => p.base_url.replace(/\/+$/, "") === baseUrl.replace(/\/+$/, "")
      );
      if (existing) {
        const snap = await desktopApi.switchConnectionProfile(existing.id);
        onSnapshot(snap);
      } else {
        const snap = await desktopApi.upsertConnectionProfile({
          name,
          baseUrl,
          kind,
          switchImmediately: true,
        });
        onSnapshot(snap);
      }
      setStatusMsg(`Switched to ${name}.`);
    } catch (e) {
      setErrorMsg(String(e));
    }
  };

  const handleDiscoverMesh = async () => {
    setDiscoveringMesh(true);
    setErrorMsg(null);
    try {
      const list = await desktopApi.discoverMeshPeers();
      setMeshPeers(list);
      if (list.length === 0) {
        setStatusMsg("No additional NetBird/Tailscale peers reported by active daemon.");
      }
    } catch (e) {
      setErrorMsg(String(e));
    } finally {
      setDiscoveringMesh(false);
    }
  };

  const handlePair = async (e: React.FormEvent) => {
    e.preventDefault();
    setPairing(true);
    setErrorMsg(null);
    setStatusMsg(null);
    try {
      const snap = await desktopApi.pairConnection({
        baseUrl: pairUrl.trim(),
        code: pairCode.trim(),
        profileName: pairName.trim() || null,
        deviceLabel: pairLabel.trim() || null,
      });
      onSnapshot(snap);
      setPairCode("");
      setStatusMsg("Device paired and connected! Bearer token stored safely in native config.");
      setTab("connections");
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setPairing(false);
    }
  };

  const updatePrefs = async (next: DesktopPreferences) => {
    setErrorMsg(null);
    try {
      const snap = await desktopApi.updatePreferences(next);
      onSnapshot(snap);
    } catch (e) {
      setErrorMsg(String(e));
    }
  };

  const prefs = snapshot.preferences;

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card modal-lg"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-label="Connections, Pairing, and Preferences"
      >
        <div className="modal-head">
          <div>
            <h2 className="modal-title">Connections &amp; Desktop Settings</h2>
            <p className="modal-subtitle">
              Switch between local WSL prod, cluster peers, or NetBird remote daemons.
            </p>
          </div>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="Close modal">
            <XIcon size={16} />
          </button>
        </div>

        <div className="modal-tabs">
          <button
            type="button"
            className={`modal-tab ${tab === "connections" ? "active" : ""}`}
            onClick={() => setTab("connections")}
          >
            Connections &amp; Peers
          </button>
          <button
            type="button"
            className={`modal-tab ${tab === "pair" ? "active" : ""}`}
            onClick={() => setTab("pair")}
          >
            Pair with Code
          </button>
          <button
            type="button"
            className={`modal-tab ${tab === "preferences" ? "active" : ""}`}
            onClick={() => setTab("preferences")}
          >
            Tray &amp; Notifications
          </button>
        </div>

        {errorMsg && <div className="modal-alert error">{errorMsg}</div>}
        {statusMsg && <div className="modal-alert ok">{statusMsg}</div>}

        <div className="modal-body">
          {tab === "connections" && (
            <div className="modal-stack">
              <div className="section-head-row">
                <span className="section-label">Saved Connections</span>
                <button
                  type="button"
                  className="btn-ghost-xs"
                  onClick={() => setShowAddForm((v) => !v)}
                >
                  {showAddForm ? "Cancel" : "+ Add Endpoint"}
                </button>
              </div>

              {showAddForm && (
                <div className="inline-form-card">
                  <div className="form-grid-2">
                    <label className="field-label">
                      <span>Display Name</span>
                      <input
                        className="text-input"
                        placeholder="e.g. Office NetBird Leader"
                        value={newName}
                        onChange={(e) => setNewName(e.target.value)}
                      />
                    </label>
                    <label className="field-label">
                      <span>Kind</span>
                      <select
                        className="text-input"
                        value={newKind}
                        onChange={(e) => setNewKind(e.target.value as ConnectionKind)}
                      >
                        <option value="local">Local</option>
                        <option value="peer">Cluster Peer</option>
                        <option value="remote">NetBird / Remote</option>
                      </select>
                    </label>
                  </div>
                  <label className="field-label">
                    <span>Daemon HTTP URL</span>
                    <input
                      className="text-input mono-input"
                      placeholder="http://100.x.y.z:4180"
                      value={newUrl}
                      onChange={(e) => setNewUrl(e.target.value)}
                    />
                  </label>
                  <label className="field-label">
                    <span>Iso Studio URL (optional — defaults to port 4177 on daemon host)</span>
                    <input
                      className="text-input mono-input"
                      placeholder="Auto (http://<host>:4177)"
                      value={newStudioUrl}
                      onChange={(e) => setNewStudioUrl(e.target.value)}
                    />
                  </label>
                  <label className="field-label">
                    <span>Bearer Token (optional — or use Pair with Code)</span>
                    <input
                      type="password"
                      className="text-input mono-input"
                      placeholder="Leave empty for local open auth"
                      value={newToken}
                      onChange={(e) => setNewToken(e.target.value)}
                    />
                  </label>
                  <div className="form-actions">
                    <button
                      type="button"
                      className="btn-ghost-sm"
                      onClick={() => void handleSaveNew(false)}
                    >
                      Save Only
                    </button>
                    <button
                      type="button"
                      className="btn-primary-sm"
                      onClick={() => void handleSaveNew(true)}
                    >
                      Save &amp; Connect
                    </button>
                  </div>
                </div>
              )}

              <div className="profile-list">
                {snapshot.profiles.map((p) => {
                  const isActive = p.id === snapshot.active_profile_id;
                  const probe = probes[p.id];
                  return (
                    <div key={p.id} className={`profile-row ${isActive ? "active" : ""}`}>
                      <div className="profile-row-main">
                        <div className="profile-row-top">
                          <span className="profile-name">{p.name}</span>
                          {isActive && <span className="badge-pill emerald">Active</span>}
                          <span className="mono-chip">{p.kind}</span>
                          {p.has_token && <span className="mono-chip emerald">paired</span>}
                        </div>
                        <div className="profile-url">{p.base_url}</div>
                        {probe && (
                          <div className={`probe-line ${probe.reachable && probe.authorized ? "ok" : "warn"}`}>
                            {probe.reachable ? (
                              <>
                                {probe.health?.node.label || "Daemon"} ({probe.health?.role.role || "?"}) ·{" "}
                                {probe.latency_ms}ms ·{" "}
                                {probe.authorized ? "Authorized" : "Pairing required"}
                              </>
                            ) : (
                              probe.error || "Unreachable"
                            )}
                          </div>
                        )}
                      </div>
                      <div className="profile-row-actions">
                        {p.resolved_studio_url && (
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            title={`Open Iso Studio (${p.resolved_studio_url})`}
                            onClick={() => void desktopApi.openExternalUrl(p.resolved_studio_url!)}
                          >
                            Studio ↗
                          </button>
                        )}
                        <button
                          type="button"
                          className="btn-ghost-xs"
                          disabled={probingId === p.id}
                          onClick={() => void handleProbe(p.base_url, p.id)}
                        >
                          {probingId === p.id ? "Testing…" : "Test"}
                        </button>
                        {!isActive && (
                          <button
                            type="button"
                            className="btn-primary-xs"
                            onClick={() => void handleSwitch(p.id)}
                          >
                            Connect
                          </button>
                        )}
                        {snapshot.profiles.length > 1 && (
                          <button
                            type="button"
                            className="btn-ghost-xs danger"
                            onClick={() => void handleDelete(p.id)}
                          >
                            Remove
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>

              {snapshot.cluster && (
                <div className="cluster-section">
                  <div className="section-head-row">
                    <span className="section-label">
                      Active Cluster Topology (Term {snapshot.cluster.term})
                    </span>
                    <button
                      type="button"
                      className="btn-ghost-xs"
                      disabled={discoveringMesh}
                      onClick={() => void handleDiscoverMesh()}
                    >
                      <RefreshIcon size={12} />
                      <span>{discoveringMesh ? "Scanning…" : "Discover Mesh Peers"}</span>
                    </button>
                  </div>

                  <div className="peer-grid">
                    <div className="peer-tile">
                      <div className="peer-tile-head">
                        <span className="proj-dot online" />
                        <span className="peer-name">{snapshot.cluster.self_node.label}</span>
                        <span className="mono-chip emerald">{snapshot.cluster.role.role}</span>
                      </div>
                      <div className="peer-addr">{snapshot.cluster.self_advertise_addr}</div>
                    </div>

                    {(snapshot.cluster.peers ?? []).map((peer) => (
                      <div key={peer.node_id} className="peer-tile">
                        <div className="peer-tile-head">
                          <span className={`proj-dot ${peer.online ? "online" : "offline"}`} />
                          <span className="peer-name">{peer.label}</span>
                          <span className="mono-chip">{peer.role}</span>
                        </div>
                        <div className="peer-addr">{peer.advertise_addr}</div>
                        <div className="peer-tile-foot">
                          <span className="peer-seq">seq {peer.last_applied_seq}</span>
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            onClick={() =>
                              void handleQuickConnectPeer(
                                `${peer.label} Peer`,
                                peer.advertise_addr,
                                "peer"
                              )
                            }
                          >
                            Switch to Peer
                          </button>
                        </div>
                      </div>
                    ))}
                  </div>

                  {meshPeers.length > 0 && (
                    <div className="mesh-list">
                      <div className="drawer-subhead">Discovered Mesh Peers</div>
                      {meshPeers.map((mp) => (
                        <div key={`${mp.ip}-${mp.hostname}`} className="mesh-row">
                          <div>
                            <span className="peer-name">{mp.hostname}</span>{" "}
                            <span className="mono-chip">{mp.provider}</span>
                            <div className="peer-addr">{mp.suggested_url}</div>
                          </div>
                          <button
                            type="button"
                            className="btn-ghost-xs"
                            onClick={() =>
                              void handleQuickConnectPeer(mp.hostname, mp.suggested_url, "remote")
                            }
                          >
                            Connect
                          </button>
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              )}
            </div>
          )}

          {tab === "pair" && (
            <form className="modal-stack" onSubmit={(e) => void handlePair(e)}>
              <div className="pair-hint-box">
                Run this on your Leader or Peer machine to mint a one-time pairing code:
                <code className="pair-cmd">
                  anvil-agentd pair --label &quot;My Desktop&quot; --surface desktop
                </code>
              </div>

              <label className="field-label">
                <span>Daemon URL</span>
                <input
                  className="text-input mono-input"
                  value={pairUrl}
                  onChange={(e) => setPairUrl(e.target.value)}
                  placeholder="http://anvil-agents.hazyforge.private:4180"
                  required
                />
              </label>

              <div className="form-grid-2">
                <label className="field-label">
                  <span>One-Time Pairing Code</span>
                  <input
                    className="text-input mono-input"
                    value={pairCode}
                    onChange={(e) => setPairCode(e.target.value.toUpperCase())}
                    placeholder="XXXX-XXXX"
                    required
                  />
                </label>
                <label className="field-label">
                  <span>Connection Profile Name</span>
                  <input
                    className="text-input"
                    value={pairName}
                    onChange={(e) => setPairName(e.target.value)}
                    placeholder="e.g. Home WSL NetBird"
                  />
                </label>
              </div>

              <label className="field-label">
                <span>Device Label (shown in daemon paired devices)</span>
                <input
                  className="text-input"
                  value={pairLabel}
                  onChange={(e) => setPairLabel(e.target.value)}
                  placeholder="Anvil Desktop"
                />
              </label>

              <div className="form-actions">
                <button
                  type="submit"
                  className="btn-primary-sm"
                  disabled={pairing || !pairCode.trim() || !pairUrl.trim()}
                >
                  {pairing ? "Pairing…" : "Claim Code & Connect"}
                </button>
              </div>
            </form>
          )}

          {tab === "preferences" && (
            <div className="modal-stack">
              <div className="pref-group">
                <div className="section-label">Window &amp; System Tray</div>
                <label className="toggle-row">
                  <div>
                    <div className="toggle-title">Close to system tray</div>
                    <div className="toggle-desc">
                      Keep Anvil Agents running in the taskbar tray when closing the window so
                      notifications and status stay live.
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    checked={prefs.close_to_tray}
                    onChange={(e) =>
                      void updatePrefs({ ...prefs, close_to_tray: e.target.checked })
                    }
                  />
                </label>

                <label className="toggle-row">
                  <div>
                    <div className="toggle-title">Enter to send messages</div>
                    <div className="toggle-desc">
                      When disabled, use Ctrl+Enter to send and Enter for newlines.
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    checked={prefs.send_on_enter}
                    onChange={(e) =>
                      void updatePrefs({ ...prefs, send_on_enter: e.target.checked })
                    }
                  />
                </label>

                <div className="toggle-row">
                  <div>
                    <div className="toggle-title">Appearance</div>
                    <div className="toggle-desc">Anvil Obsidian dark theme or clean Light mode.</div>
                  </div>
                  <select
                    className="mini-select"
                    value={prefs.theme}
                    onChange={(e) =>
                      void updatePrefs({
                        ...prefs,
                        theme: e.target.value === "light" ? "light" : "dark",
                      })
                    }
                  >
                    <option value="dark">Obsidian Dark</option>
                    <option value="light">Clean Light</option>
                  </select>
                </div>
              </div>

              <div className="pref-group">
                <div className="section-head-row">
                  <span className="section-label">Native OS Notifications</span>
                  <button
                    type="button"
                    className="btn-ghost-xs"
                    onClick={() =>
                      void desktopApi
                        .testNotification()
                        .then(() => setStatusMsg("Test notification sent."))
                        .catch((e) => setErrorMsg(String(e)))
                    }
                  >
                    Send Test Notification
                  </button>
                </div>

                <label className="toggle-row">
                  <div>
                    <div className="toggle-title">Enable desktop notifications</div>
                    <div className="toggle-desc">
                      Deliver native Windows / Linux alerts for live agent events.
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    checked={prefs.notifications.enabled}
                    onChange={(e) =>
                      void updatePrefs({
                        ...prefs,
                        notifications: { ...prefs.notifications, enabled: e.target.checked },
                      })
                    }
                  />
                </label>

                <label className="toggle-row">
                  <div>
                    <div className="toggle-title">Pending replies &amp; approvals</div>
                    <div className="toggle-desc">Notify whenever an agent asks you a question.</div>
                  </div>
                  <input
                    type="checkbox"
                    disabled={!prefs.notifications.enabled}
                    checked={prefs.notifications.pending_replies}
                    onChange={(e) =>
                      void updatePrefs({
                        ...prefs,
                        notifications: {
                          ...prefs.notifications,
                          pending_replies: e.target.checked,
                        },
                      })
                    }
                  />
                </label>

                <label className="toggle-row">
                  <div>
                    <div className="toggle-title">Browser handoff requests</div>
                    <div className="toggle-desc">
                      Notify when a local or remote machine needs sign-in or 2FA takeover.
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    disabled={!prefs.notifications.enabled}
                    checked={prefs.notifications.browser_handoffs}
                    onChange={(e) =>
                      void updatePrefs({
                        ...prefs,
                        notifications: {
                          ...prefs.notifications,
                          browser_handoffs: e.target.checked,
                        },
                      })
                    }
                  />
                </label>

                <label className="toggle-row">
                  <div>
                    <div className="toggle-title">Finished &amp; failed builder runs</div>
                    <div className="toggle-desc">
                      Notify when a managed builder run finishes or fails.
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    disabled={!prefs.notifications.enabled}
                    checked={prefs.notifications.finished_runs}
                    onChange={(e) =>
                      void updatePrefs({
                        ...prefs,
                        notifications: {
                          ...prefs.notifications,
                          finished_runs: e.target.checked,
                        },
                      })
                    }
                  />
                </label>

                <label className="toggle-row">
                  <div>
                    <div className="toggle-title">Only notify when unfocused</div>
                    <div className="toggle-desc">
                      Suppress OS popups while you are actively looking at Anvil Agents.
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    disabled={!prefs.notifications.enabled}
                    checked={prefs.notifications.only_when_unfocused}
                    onChange={(e) =>
                      void updatePrefs({
                        ...prefs,
                        notifications: {
                          ...prefs.notifications,
                          only_when_unfocused: e.target.checked,
                        },
                      })
                    }
                  />
                </label>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
