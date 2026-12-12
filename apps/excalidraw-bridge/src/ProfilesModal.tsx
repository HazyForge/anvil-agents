import React, { useEffect, useMemo, useState } from "react";
import { bridgeApi } from "./client";
import type {
  ProfileCatalogDto,
  ProfileSeedMode,
  ProfileStateSummary,
  RuntimeProfileDto,
  RuntimeSnapshotDto,
} from "./types";

interface ProfilesModalProps {
  connected: boolean;
  daemonAttached: boolean;
  readOnly?: boolean;
  catalog: ProfileCatalogDto | null;
  onCatalogUpdated: (catalog: ProfileCatalogDto) => void;
  onNotify: (msg: string) => void;
  onClose: () => void;
}

function formatBytes(bytes: number): string {
  if (!bytes || bytes < 1024) return `${bytes || 0} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function formatWhen(iso?: string | null): string {
  if (!iso) return "never";
  const dt = new Date(iso);
  if (Number.isNaN(dt.getTime())) return iso;
  const diffSec = Math.round((Date.now() - dt.getTime()) / 1000);
  if (diffSec < 10) return "just now";
  if (diffSec < 60) return `${diffSec}s ago`;
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h ago`;
  return dt.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function parseTagInput(raw: string): string[] {
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

function SummaryChips({ summary }: { summary: ProfileStateSummary }) {
  return (
    <div className="profile-summary-chips">
      <span className="profile-stat-chip" title="Tracked projects">
        {summary.project_count} proj
      </span>
      <span className="profile-stat-chip" title="Work items (open / total)">
        {summary.open_work_item_count}/{summary.work_item_count} todos
      </span>
      <span className="profile-stat-chip" title="Chat messages across all stacks">
        {summary.message_count} msgs
      </span>
      <span className="profile-stat-chip" title="Composable contexts & laws">
        {summary.context_count} ctx
      </span>
      <span className="profile-stat-chip" title="Markdown KB documents">
        {summary.kb_doc_count} kb
      </span>
      <span className="profile-stat-chip" title="Timeline events">
        {summary.event_count} ev
      </span>
    </div>
  );
}

export const ProfilesModal: React.FC<ProfilesModalProps> = ({
  connected,
  daemonAttached,
  readOnly = false,
  catalog,
  onCatalogUpdated,
  onNotify,
  onClose,
}) => {
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Create Profile form state
  const [newName, setNewName] = useState("");
  const [newDesc, setNewDesc] = useState("");
  const [newSeedMode, setNewSeedMode] = useState<ProfileSeedMode>("blank");
  const [newSourceSnapId, setNewSourceSnapId] = useState("");
  const [switchOnCreate, setSwitchOnCreate] = useState(true);

  // Capture Snapshot form state
  const [snapName, setSnapName] = useState("");
  const [snapDesc, setSnapDesc] = useState("");
  const [snapTags, setSnapTags] = useState("");
  const [snapIncremental, setSnapIncremental] = useState(false);

  // Snapshot filters & safety toggle
  const [snapFilterScope, setSnapFilterScope] = useState<"all" | "active">("all");
  const [snapSearch, setSnapSearch] = useState("");
  const activeIsMain = (catalog?.active_profile_id ?? "main") === "main";
  const [backupBeforeRestore, setBackupBeforeRestore] = useState(activeIsMain);

  useEffect(() => {
    setBackupBeforeRestore(activeIsMain);
  }, [activeIsMain]);

  // Inline edit state for profile or snapshot
  const [editingProfileId, setEditingProfileId] = useState<string | null>(null);
  const [editProfileName, setEditProfileName] = useState("");
  const [editProfileDesc, setEditProfileDesc] = useState("");
  const [editProfileTags, setEditProfileTags] = useState("");

  const [editingSnapId, setEditingSnapId] = useState<string | null>(null);
  const [editSnapName, setEditSnapName] = useState("");
  const [editSnapDesc, setEditSnapDesc] = useState("");
  const [editSnapTags, setEditSnapTags] = useState("");

  // Delete inline confirmation
  const [confirmDeleteProfileId, setConfirmDeleteProfileId] = useState<string | null>(null);
  const [confirmDeleteSnapId, setConfirmDeleteSnapId] = useState<string | null>(null);

  // Refresh catalog on open
  useEffect(() => {
    if (!connected) return;
    void bridgeApi
      .listProfiles()
      .then((res) => {
        if (res.catalog) onCatalogUpdated(res.catalog);
      })
      .catch((err) => {
        setError(err instanceof Error ? err.message : String(err));
      });
  }, [connected, onCatalogUpdated]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const profiles = catalog?.profiles ?? [];
  const snapshots = catalog?.snapshots ?? [];
  const activeProfile = profiles.find((p) => p.is_active) ?? profiles[0] ?? null;

  useEffect(() => {
    if (newSeedMode === "from_snapshot" && !newSourceSnapId && snapshots.length > 0) {
      setNewSourceSnapId(snapshots[0].id);
    }
  }, [newSeedMode, newSourceSnapId, snapshots]);

  const filteredSnapshots = useMemo(() => {
    const q = snapSearch.trim().toLowerCase();
    return snapshots.filter((s) => {
      if (snapFilterScope === "active" && activeProfile && s.source_profile_id !== activeProfile.id) {
        return false;
      }
      if (!q) return true;
      return (
        s.name.toLowerCase().includes(q) ||
        s.id.toLowerCase().includes(q) ||
        s.description.toLowerCase().includes(q) ||
        s.source_profile_name.toLowerCase().includes(q) ||
        s.tags.some((t) => t.toLowerCase().includes(q))
      );
    });
  }, [snapshots, snapFilterScope, snapSearch, activeProfile]);

  const runAction = async (key: string, fn: () => Promise<void>) => {
    setBusyKey(key);
    setError(null);
    try {
      await fn();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleCreateProfile = async (e: React.FormEvent) => {
    e.preventDefault();
    const cleanName = newName.trim();
    if (!cleanName) {
      setError("Enter a name for the new profile.");
      return;
    }
    if (newSeedMode === "from_snapshot" && !newSourceSnapId) {
      setError("Select a snapshot to fork from.");
      return;
    }
    await runAction("create-profile", async () => {
      const res = await bridgeApi.createProfile({
        name: cleanName,
        description: newDesc.trim() || undefined,
        seed_mode: newSeedMode,
        source_snapshot_id: newSeedMode === "from_snapshot" ? newSourceSnapId : undefined,
        switch_immediately: switchOnCreate,
      });
      onCatalogUpdated(res.catalog);
      setNewName("");
      setNewDesc("");
      onNotify(
        switchOnCreate
          ? `Created & switched to profile "${cleanName}"`
          : `Created profile "${cleanName}"`
      );
    });
  };

  const handleSwitchProfile = async (profile: RuntimeProfileDto) => {
    await runAction(`switch:${profile.id}`, async () => {
      const res = await bridgeApi.switchProfile(profile.id);
      onCatalogUpdated(res.catalog);
      onNotify(`Switched active profile → ${profile.name}`);
    });
  };

  const handleCloneProfile = async (profile: RuntimeProfileDto) => {
    await runAction(`clone:${profile.id}`, async () => {
      const cloneName = `${profile.name} Copy`;
      const res = await bridgeApi.createProfile({
        name: cloneName,
        description: `Cloned from ${profile.name}`,
        seed_mode: "clone_profile",
        source_profile_id: profile.id,
        switch_immediately: true,
      });
      onCatalogUpdated(res.catalog);
      onNotify(`Cloned "${profile.name}" → switched to "${cloneName}"`);
    });
  };

  const handleSaveProfileEdit = async (profileId: string) => {
    await runAction(`edit-profile:${profileId}`, async () => {
      await bridgeApi.updateProfile({
        profile_id: profileId,
        name: editProfileName.trim(),
        description: editProfileDesc.trim(),
        tags: parseTagInput(editProfileTags),
      });
      const latest = await bridgeApi.listProfiles();
      onCatalogUpdated(latest.catalog);
      setEditingProfileId(null);
      onNotify("Updated profile metadata");
    });
  };

  const handleDeleteProfile = async (profile: RuntimeProfileDto) => {
    await runAction(`del-profile:${profile.id}`, async () => {
      const res = await bridgeApi.deleteProfile(profile.id);
      onCatalogUpdated(res.catalog);
      setConfirmDeleteProfileId(null);
      onNotify(`Deleted profile "${profile.name}"`);
    });
  };

  const handleCaptureSnapshot = async (e?: React.FormEvent) => {
    e?.preventDefault();
    await runAction("capture-snap", async () => {
      const res = await bridgeApi.captureSnapshot({
        name: snapName.trim() || undefined,
        description: snapDesc.trim() || undefined,
        tags: parseTagInput(snapTags),
        incremental: snapIncremental,
      });
      const latest = await bridgeApi.listProfiles();
      onCatalogUpdated(latest.catalog);
      setSnapName("");
      setSnapDesc("");
      setSnapTags("");
      onNotify(
        `Captured ${snapIncremental ? "incremental " : ""}snapshot "${res.snapshot.name}"`
      );
    });
  };

  const handleRestoreSnapshot = async (snap: RuntimeSnapshotDto) => {
    await runAction(`restore:${snap.id}`, async () => {
      const res = await bridgeApi.restoreSnapshot(snap.id, backupBeforeRestore);
      onCatalogUpdated(res.catalog);
      onNotify(
        backupBeforeRestore
          ? `Backed up "${activeProfile?.name ?? "active"}" & restored snapshot "${snap.name}"`
          : `Revisited snapshot "${snap.name}" in "${activeProfile?.name ?? "active"}"`
      );
    });
  };

  const handleForkSnapshotAsProfile = async (snap: RuntimeSnapshotDto) => {
    await runAction(`fork:${snap.id}`, async () => {
      const forkName = `Debug · ${snap.name}`.slice(0, 56);
      const res = await bridgeApi.createProfile({
        name: forkName,
        description: `Forked from snapshot "${snap.name}" (${snap.source_profile_name})`,
        tags: [...snap.tags, "from-snapshot"],
        seed_mode: "from_snapshot",
        source_snapshot_id: snap.id,
        switch_immediately: true,
      });
      onCatalogUpdated(res.catalog);
      onNotify(`Forked snapshot "${snap.name}" into new profile "${forkName}"`);
    });
  };

  const handleSaveSnapEdit = async (snapId: string) => {
    await runAction(`edit-snap:${snapId}`, async () => {
      await bridgeApi.updateSnapshot({
        snapshot_id: snapId,
        name: editSnapName.trim(),
        description: editSnapDesc.trim(),
        tags: parseTagInput(editSnapTags),
      });
      const latest = await bridgeApi.listProfiles();
      onCatalogUpdated(latest.catalog);
      setEditingSnapId(null);
      onNotify("Updated snapshot notes");
    });
  };

  const handleDeleteSnapshot = async (snap: RuntimeSnapshotDto) => {
    await runAction(`del-snap:${snap.id}`, async () => {
      const res = await bridgeApi.deleteSnapshot(snap.id);
      onCatalogUpdated(res.catalog);
      setConfirmDeleteSnapId(null);
      onNotify(`Deleted snapshot "${snap.name}"`);
    });
  };

  const disabled = !connected || !daemonAttached || readOnly || busyKey !== null;

  return (
    <div
      className="diff-modal-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="diff-modal-card profiles-modal-card"
        role="dialog"
        aria-label="Anvil Runtime Profiles and Snapshots"
      >
        <div className="diff-modal-header">
          <div className="diff-modal-title-group">
            <span
              className={`profile-header-badge ${activeIsMain ? "is-main" : "is-alt"}`}
            >
              {activeIsMain ? "MAIN BUILDING PROFILE" : "DEBUG / ALT PROFILE"}
            </span>
            <strong className="diff-file-path">
              Profiles &amp; Snapshots · Active: {activeProfile?.name ?? "Main"}
            </strong>
          </div>
          <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
            <button
              className="btn seed-btn"
              disabled={disabled}
              onClick={() => void handleCaptureSnapshot()}
              title="Immediately capture an immutable snapshot of the active profile"
            >
              {busyKey === "capture-snap" ? "Capturing…" : "Snapshot Now"}
            </button>
            <button className="mini-btn" onClick={onClose} title="Close (Esc)">
              ✕
            </button>
          </div>
        </div>

        <div className="profiles-modal-banner">
          <span>
            Captures &amp; switches <strong>Anvil runtime state only</strong> (projects, work
            stacks, chats, Markdown KB, Laws &amp; Contexts, specialist agents, schedules, building
            models, and timeline). <strong>Never modifies git repo files on disk.</strong> Switching
            profiles auto-saves the outgoing profile.
          </span>
        </div>

        {!daemonAttached && (
          <div className="profiles-modal-warn">
            Studio is running standalone without <code>anvil-agentd</code> attached — profile
            switching and snapshots require the background daemon.
          </div>
        )}

        {error && <div className="profiles-modal-error">{error}</div>}

        <div className="profiles-modal-columns">
          {/* LEFT COLUMN: SWITCHABLE PROFILES */}
          <section className="profiles-col">
            <div className="profiles-col-head">
              <div>
                <span className="seed-kicker">PROFILES ({profiles.length})</span>
                <h4>Switchable Runtime Workspaces</h4>
              </div>
            </div>

            <form className="profiles-create-card" onSubmit={(e) => void handleCreateProfile(e)}>
              <div className="profiles-create-row">
                <input
                  type="text"
                  className="adopt-input"
                  value={newName}
                  onChange={(e) => setNewName(e.target.value)}
                  placeholder="New profile name (e.g. Debug PM, 3-Project Fixtures)"
                  aria-label="New profile name"
                  disabled={disabled}
                />
                <button type="submit" className="btn seed-btn" disabled={disabled || !newName.trim()}>
                  {busyKey === "create-profile" ? "Creating…" : "+ Create"}
                </button>
              </div>
              <input
                type="text"
                className="adopt-input compact"
                value={newDesc}
                onChange={(e) => setNewDesc(e.target.value)}
                placeholder="Optional purpose / notes"
                aria-label="New profile description"
                disabled={disabled}
              />
              <div className="profile-seed-modes" role="radiogroup" aria-label="Initial profile state">
                {(
                  [
                    { id: "blank", label: "Blank (Clean Slate)" },
                    { id: "seeded_fixtures", label: "3 Fixtures" },
                    { id: "clone_current", label: "Clone Active" },
                    { id: "from_snapshot", label: "From Snapshot" },
                  ] as const
                ).map((mode) => (
                  <button
                    key={mode.id}
                    type="button"
                    className={`profile-mode-chip ${newSeedMode === mode.id ? "active" : ""}`}
                    disabled={disabled || (mode.id === "from_snapshot" && snapshots.length === 0)}
                    onClick={() => setNewSeedMode(mode.id)}
                  >
                    {mode.label}
                  </button>
                ))}
              </div>
              {newSeedMode === "from_snapshot" && (
                <select
                  className="scenario-select"
                  value={newSourceSnapId}
                  onChange={(e) => setNewSourceSnapId(e.target.value)}
                  disabled={disabled || snapshots.length === 0}
                  aria-label="Snapshot to fork from"
                >
                  {snapshots.map((s) => (
                    <option key={s.id} value={s.id}>
                      {s.name} ({s.source_profile_name} · {s.summary.project_count}p /{" "}
                      {s.summary.event_count}ev)
                    </option>
                  ))}
                </select>
              )}
              <label className="profile-checkbox-row">
                <input
                  type="checkbox"
                  checked={switchOnCreate}
                  onChange={(e) => setSwitchOnCreate(e.target.checked)}
                  disabled={disabled}
                />
                <span>Switch into new profile immediately (auto-saves current profile)</span>
              </label>
            </form>

            <div className="profiles-list">
              {profiles.map((p) => {
                const isEditing = editingProfileId === p.id;
                const isConfirmingDelete = confirmDeleteProfileId === p.id;
                return (
                  <div
                    key={p.id}
                    className={`profile-card ${p.is_active ? "is-active" : ""} ${
                      p.is_default ? "is-default" : ""
                    }`}
                  >
                    {isEditing ? (
                      <div className="profile-edit-form">
                        <input
                          type="text"
                          className="adopt-input compact"
                          value={editProfileName}
                          onChange={(e) => setEditProfileName(e.target.value)}
                          placeholder="Profile name"
                        />
                        <input
                          type="text"
                          className="adopt-input compact"
                          value={editProfileDesc}
                          onChange={(e) => setEditProfileDesc(e.target.value)}
                          placeholder="Description"
                        />
                        <input
                          type="text"
                          className="adopt-input compact"
                          value={editProfileTags}
                          onChange={(e) => setEditProfileTags(e.target.value)}
                          placeholder="Tags (comma-separated)"
                        />
                        <div className="profile-card-actions">
                          <button
                            className="btn seed-btn"
                            disabled={disabled || !editProfileName.trim()}
                            onClick={() => void handleSaveProfileEdit(p.id)}
                          >
                            Save
                          </button>
                          <button className="btn" onClick={() => setEditingProfileId(null)}>
                            Cancel
                          </button>
                        </div>
                      </div>
                    ) : (
                      <>
                        <div className="profile-card-head">
                          <div className="profile-card-title">
                            <strong>{p.name}</strong>
                            <code className="profile-slug">{p.id}</code>
                            {p.is_default && (
                              <span className="profile-tag default">DEFAULT</span>
                            )}
                            {p.is_active && <span className="profile-tag active">ACTIVE</span>}
                          </div>
                          <span className="profile-when" title={p.updated_at}>
                            {formatWhen(p.updated_at)}
                          </span>
                        </div>
                        {p.description && <p className="profile-desc">{p.description}</p>}
                        {(p.tags.length > 0 || p.origin_snapshot_id) && (
                          <div className="profile-tag-row">
                            {p.origin_snapshot_id && (
                              <span className="profile-tag origin">
                                snap:{p.origin_snapshot_id}
                              </span>
                            )}
                            {p.tags.map((t) => (
                              <span key={t} className="profile-tag">
                                #{t}
                              </span>
                            ))}
                          </div>
                        )}
                        <SummaryChips summary={p.summary} />
                        <div className="profile-card-actions">
                          {p.is_active ? (
                            <button
                              className="btn seed-btn"
                              disabled={disabled}
                              onClick={() => void handleCaptureSnapshot()}
                            >
                              {busyKey === "capture-snap" ? "Capturing…" : "Snapshot"}
                            </button>
                          ) : (
                            <button
                              className="btn seed-btn"
                              disabled={disabled}
                              onClick={() => void handleSwitchProfile(p)}
                            >
                              {busyKey === `switch:${p.id}` ? "Switching…" : "Switch"}
                            </button>
                          )}
                          <button
                            className="btn"
                            disabled={disabled}
                            onClick={() => void handleCloneProfile(p)}
                            title="Clone this profile into a new separate profile and switch into it"
                          >
                            {busyKey === `clone:${p.id}` ? "Cloning…" : "Clone"}
                          </button>
                          <button
                            className="btn"
                            disabled={disabled}
                            onClick={() => {
                              setEditingProfileId(p.id);
                              setEditProfileName(p.name);
                              setEditProfileDesc(p.description);
                              setEditProfileTags(p.tags.join(", "));
                            }}
                          >
                            Edit
                          </button>
                          {!p.is_default && !p.is_active && (
                            isConfirmingDelete ? (
                              <>
                                <button
                                  className="btn danger-btn"
                                  disabled={disabled}
                                  onClick={() => void handleDeleteProfile(p)}
                                >
                                  Confirm Delete
                                </button>
                                <button
                                  className="btn"
                                  onClick={() => setConfirmDeleteProfileId(null)}
                                >
                                  Cancel
                                </button>
                              </>
                            ) : (
                              <button
                                className="btn"
                                disabled={disabled}
                                onClick={() => setConfirmDeleteProfileId(p.id)}
                              >
                                Delete
                              </button>
                            )
                          )}
                        </div>
                      </>
                    )}
                  </div>
                );
              })}
            </div>
          </section>

          {/* RIGHT COLUMN: IMMUTABLE SNAPSHOTS */}
          <section className="profiles-col">
            <div className="profiles-col-head">
              <div>
                <span className="seed-kicker">SNAPSHOTS ({snapshots.length})</span>
                <h4>Reusable Restore Points</h4>
              </div>
            </div>

            <form className="profiles-create-card" onSubmit={(e) => void handleCaptureSnapshot(e)}>
              <div className="profiles-create-row">
                <input
                  type="text"
                  className="adopt-input"
                  value={snapName}
                  onChange={(e) => setSnapName(e.target.value)}
                  placeholder={`Snapshot name (optional · captures ${activeProfile?.name ?? "active"})`}
                  aria-label="Snapshot name"
                  disabled={disabled}
                />
                <button type="submit" className="btn seed-btn" disabled={disabled}>
                  {busyKey === "capture-snap" ? "Saving…" : "Capture"}
                </button>
              </div>
              <div className="profiles-create-row">
                <input
                  type="text"
                  className="adopt-input compact"
                  value={snapDesc}
                  onChange={(e) => setSnapDesc(e.target.value)}
                  placeholder="Situation / debug notes (optional)"
                  aria-label="Snapshot description"
                  disabled={disabled}
                />
                <input
                  type="text"
                  className="adopt-input compact"
                  style={{ maxWidth: 165 }}
                  value={snapTags}
                  onChange={(e) => setSnapTags(e.target.value)}
                  placeholder="tags, comma, sep"
                  aria-label="Snapshot tags"
                  disabled={disabled}
                />
              </div>
              <label className="profile-checkbox-row" style={{ marginTop: 4 }}>
                <input
                  type="checkbox"
                  checked={snapIncremental}
                  onChange={(e) => setSnapIncremental(e.target.checked)}
                  disabled={disabled}
                />
                <span>Incremental snapshot (store delta from latest parent snapshot when available)</span>
              </label>
            </form>

            <div className="snapshots-toolbar">
              <div className="profile-seed-modes">
                <button
                  type="button"
                  className={`profile-mode-chip ${snapFilterScope === "all" ? "active" : ""}`}
                  onClick={() => setSnapFilterScope("all")}
                >
                  All ({snapshots.length})
                </button>
                <button
                  type="button"
                  className={`profile-mode-chip ${snapFilterScope === "active" ? "active" : ""}`}
                  onClick={() => setSnapFilterScope("active")}
                >
                  From {activeProfile?.name ?? "Active"}
                </button>
              </div>
              <input
                type="text"
                className="adopt-input compact"
                style={{ flex: 1 }}
                value={snapSearch}
                onChange={(e) => setSnapSearch(e.target.value)}
                placeholder="Filter snapshots…"
                aria-label="Filter snapshots"
              />
            </div>

            <label className="profile-checkbox-row safety-row">
              <input
                type="checkbox"
                checked={backupBeforeRestore}
                onChange={(e) => setBackupBeforeRestore(e.target.checked)}
                disabled={disabled}
              />
              <span>
                Auto-backup <strong>{activeProfile?.name ?? "active profile"}</strong> before
                revisiting a snapshot in place
              </span>
            </label>

            <div className="profiles-list">
              {filteredSnapshots.length === 0 ? (
                <div className="profiles-empty">
                  {snapshots.length === 0
                    ? "No snapshots yet. Capture a snapshot of your current situation to revisit or fork it anytime."
                    : "No snapshots match your filter."}
                </div>
              ) : (
                filteredSnapshots.map((s) => {
                  const isEditing = editingSnapId === s.id;
                  const isConfirmingDelete = confirmDeleteSnapId === s.id;
                  return (
                    <div key={s.id} className="profile-card snapshot-card">
                      {isEditing ? (
                        <div className="profile-edit-form">
                          <input
                            type="text"
                            className="adopt-input compact"
                            value={editSnapName}
                            onChange={(e) => setEditSnapName(e.target.value)}
                            placeholder="Snapshot name"
                          />
                          <input
                            type="text"
                            className="adopt-input compact"
                            value={editSnapDesc}
                            onChange={(e) => setEditSnapDesc(e.target.value)}
                            placeholder="Notes"
                          />
                          <input
                            type="text"
                            className="adopt-input compact"
                            value={editSnapTags}
                            onChange={(e) => setEditSnapTags(e.target.value)}
                            placeholder="Tags (comma-separated)"
                          />
                          <div className="profile-card-actions">
                            <button
                              className="btn seed-btn"
                              disabled={disabled || !editSnapName.trim()}
                              onClick={() => void handleSaveSnapEdit(s.id)}
                            >
                              Save
                            </button>
                            <button className="btn" onClick={() => setEditingSnapId(null)}>
                              Cancel
                            </button>
                          </div>
                        </div>
                      ) : (
                        <>
                          <div className="profile-card-head">
                            <div className="profile-card-title">
                              <strong>{s.name}</strong>
                              <span className="profile-tag origin">
                                from {s.source_profile_name}
                              </span>
                            </div>
                            <span className="profile-when" title={s.captured_at}>
                              {formatWhen(s.captured_at)} · {formatBytes(s.size_bytes)}
                            </span>
                          </div>
                          {s.description && <p className="profile-desc">{s.description}</p>}
                          {s.tags.length > 0 && (
                            <div className="profile-tag-row">
                              {s.tags.map((t) => (
                                <span key={t} className="profile-tag">
                                  #{t}
                                </span>
                              ))}
                            </div>
                          )}
                          <SummaryChips summary={s.summary} />
                          <div className="profile-card-actions">
                            <button
                              className="btn seed-btn"
                              disabled={disabled}
                              onClick={() => void handleRestoreSnapshot(s)}
                              title={`Rewind "${activeProfile?.name ?? "active"}" back to this snapshot (snapshot stays saved)`}
                            >
                              {busyKey === `restore:${s.id}` ? "Restoring…" : "↺ Revisit"}
                            </button>
                            <button
                              className="btn"
                              disabled={disabled}
                              onClick={() => void handleForkSnapshotAsProfile(s)}
                              title="Create a brand-new profile from this snapshot and switch to it without touching Main"
                            >
                              {busyKey === `fork:${s.id}` ? "Forking…" : "Fork as Profile"}
                            </button>
                            <button
                              className="btn"
                              disabled={disabled}
                              onClick={() => {
                                setEditingSnapId(s.id);
                                setEditSnapName(s.name);
                                setEditSnapDesc(s.description);
                                setEditSnapTags(s.tags.join(", "));
                              }}
                            >
                              Edit
                            </button>
                            {isConfirmingDelete ? (
                              <>
                                <button
                                  className="btn danger-btn"
                                  disabled={disabled}
                                  onClick={() => void handleDeleteSnapshot(s)}
                                >
                                  Confirm
                                </button>
                                <button
                                  className="btn"
                                  onClick={() => setConfirmDeleteSnapId(null)}
                                >
                                  Cancel
                                </button>
                              </>
                            ) : (
                              <button
                                className="btn"
                                disabled={disabled}
                                onClick={() => setConfirmDeleteSnapId(s.id)}
                              >
                                Delete
                              </button>
                            )}
                          </div>
                        </>
                      )}
                    </div>
                  );
                })
              )}
            </div>
          </section>
        </div>
      </div>
    </div>
  );
};
