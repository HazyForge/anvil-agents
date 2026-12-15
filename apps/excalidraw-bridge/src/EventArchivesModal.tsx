import React, { useCallback, useEffect, useMemo, useState } from "react";
import { bridgeApi } from "./client";
import type {
  EventArchiveMetaDto,
  EventArchiveOverviewDto,
  ProfileArchiveStateDto,
  RecordedSimulation,
} from "./types";

interface EventArchivesModalProps {
  connected: boolean;
  readOnly?: boolean;
  liveEventCount: number;
  baselineEventCount: number;
  activeArchiveId?: string | null;
  onReplayArchive: (
    rec: RecordedSimulation,
    opts?: { autoPlay?: boolean; startAtEnd?: boolean }
  ) => void;
  onExitReplay?: () => void;
  onArchiveStateChanged?: (state: ProfileArchiveStateDto | null) => void;
  onNotify: (msg: string) => void;
  onClose: () => void;
}

function formatBytes(bytes: number): string {
  if (!bytes || bytes < 1024) return `${bytes || 0} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function formatAge(tsMs: number): string {
  if (!tsMs) return "unknown";
  const diffSec = Math.max(0, Math.round((Date.now() - tsMs) / 1000));
  if (diffSec < 10) return "just now";
  if (diffSec < 60) return `${diffSec}s ago`;
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h ago`;
  return `${Math.floor(diffSec / 86400)}d ago`;
}

function formatCompactTokens(tokens: number): string {
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(2)}M`;
  if (tokens >= 1_000) return `${(tokens / 1_000).toFixed(1)}k`;
  return String(tokens);
}

const KEEP_RECENT_OPTIONS: { value: number; label: string; hint: string }[] = [
  {
    value: 0,
    label: "Archive all up to now",
    hint: "Smallest refresh payload — keeps only a compact live-floor baseline",
  },
  {
    value: 100,
    label: "Keep last 100",
    hint: "Archive older history while keeping the latest 100 events scrubbable",
  },
  {
    value: 500,
    label: "Keep last 500",
    hint: "Archive older history while keeping the latest 500 events scrubbable",
  },
];

export const EventArchivesModal: React.FC<EventArchivesModalProps> = ({
  connected,
  readOnly = false,
  liveEventCount,
  baselineEventCount,
  activeArchiveId = null,
  onReplayArchive,
  onExitReplay,
  onArchiveStateChanged,
  onNotify,
  onClose,
}) => {
  const [overview, setOverview] = useState<EventArchiveOverviewDto | null>(null);
  const [loading, setLoading] = useState(true);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [nameDraft, setNameDraft] = useState("");
  const [noteDraft, setNoteDraft] = useState("");
  const [keepRecent, setKeepRecent] = useState<number>(0);
  const [searchQuery, setSearchQuery] = useState("");
  const [armedDeleteId, setArmedDeleteId] = useState<string | null>(null);
  const [confirmClearWatermark, setConfirmClearWatermark] = useState(false);

  const refreshOverview = useCallback(async () => {
    if (!connected) {
      setLoading(false);
      return;
    }
    try {
      const res = await bridgeApi.listEventArchives();
      setOverview(res.overview);
      onArchiveStateChanged?.(res.overview.archive_state ?? null);
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [connected, onArchiveStateChanged]);

  useEffect(() => {
    void refreshOverview();
  }, [refreshOverview]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const activeCount = overview?.active_event_count ?? liveEventCount;
  const baseCount = overview?.baseline_event_count ?? baselineEventCount;
  const newEventsCount = Math.max(0, activeCount - baseCount);
  const activeBytes = overview?.active_approx_bytes ?? 0;
  const archiveState = overview?.archive_state ?? null;
  const archives = overview?.archives ?? [];

  const filteredArchives = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return archives;
    return archives.filter(
      (a) =>
        a.name.toLowerCase().includes(q) ||
        a.note.toLowerCase().includes(q) ||
        a.profile_name.toLowerCase().includes(q) ||
        a.project_ids.some((p) => p.toLowerCase().includes(q))
    );
  }, [archives, searchQuery]);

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

  const handleArchiveNow = async () => {
    await runAction("archive-now", async () => {
      const res = await bridgeApi.archiveEvents({
        name: nameDraft.trim() || undefined,
        note: noteDraft.trim() || undefined,
        keep_recent: keepRecent,
      });
      setNameDraft("");
      setNoteDraft("");
      setConfirmClearWatermark(false);
      onArchiveStateChanged?.(res.result.archive_state);
      await refreshOverview();
      onNotify(
        `Archived ${res.result.archive.archived_event_count.toLocaleString()} events → live floor now ${res.result.active_event_count} events (${formatBytes(res.result.archive.size_bytes)} gz on disk)`
      );
    });
  };

  const handleClearWatermark = async () => {
    await runAction("clear-watermark", async () => {
      await bridgeApi.clearEventArchiveWatermark();
      setConfirmClearWatermark(false);
      onArchiveStateChanged?.(null);
      await refreshOverview();
      onNotify("Cleared archive watermark and reloaded full daemon event history");
    });
  };

  const handleReplay = async (
    item: EventArchiveMetaDto,
    opts?: { autoPlay?: boolean; startAtEnd?: boolean }
  ) => {
    await runAction(`replay:${item.id}`, async () => {
      const rec = await bridgeApi.getEventArchive(item.id);
      onReplayArchive(rec, opts);
      onClose();
    });
  };

  const handleDownloadJson = async (item: EventArchiveMetaDto) => {
    await runAction(`dl:${item.id}`, async () => {
      const rec = await bridgeApi.getEventArchive(item.id);
      const blob = new Blob([JSON.stringify(rec, null, 2)], {
        type: "application/json",
      });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `${item.id}.json`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
      onNotify(`Downloaded archive "${item.name}" as JSON`);
    });
  };

  const handleDeleteArchive = async (item: EventArchiveMetaDto) => {
    await runAction(`del:${item.id}`, async () => {
      await bridgeApi.deleteEventArchive(item.id);
      setArmedDeleteId(null);
      await refreshOverview();
      onNotify(`Deleted event archive "${item.name}"`);
    });
  };

  const canArchive =
    connected &&
    !readOnly &&
    busyKey === null &&
    newEventsCount > 0 &&
    (keepRecent === 0 || activeCount - keepRecent > baseCount);

  const isHeavyStream = activeCount >= 1000 || activeBytes >= 1024 * 1024;

  return (
    <div
      className="diff-modal-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="diff-modal-card profiles-modal-card archive-modal-card"
        role="dialog"
        aria-label="Iso Event Archive"
      >
        <div className="diff-modal-header">
          <div className="diff-modal-title-group">
            <span
              className={`profile-header-badge ${isHeavyStream ? "archive-badge-warn" : "is-main"}`}
            >
              {isHeavyStream ? "HEAVY EVENT STREAM" : "EVENT ARCHIVE"}
            </span>
            <strong className="diff-file-path">
              Iso Event Archive · {overview?.profile_name ?? "Live"}
            </strong>
          </div>
          <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
            <button
              className="mini-btn"
              disabled={!connected || busyKey !== null}
              onClick={() => void refreshOverview()}
            >
              Refresh
            </button>
            <button className="mini-btn" onClick={onClose} title="Close (Esc)">
              ✕
            </button>
          </div>
        </div>

        <div className="profiles-modal-banner">
          <span>
            Put older Iso events safely to the side as compressed, replayable archive bundles so
            refreshing Iso and restarting <code>anvil-viz-server</code> stay instant.{" "}
            <strong>
              Live projects, FS trees, work items, builders, chat history, and daemon SQLite logs
              remain intact.
            </strong>
          </span>
        </div>

        {activeArchiveId && onExitReplay && (
          <div className="profiles-modal-warn" style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 10 }}>
            <span>
              Currently inspecting an offline archive/recording in read-only Replay mode. Return to
              Live mode to archive current events.
            </span>
            <button
              className="mini-btn green"
              onClick={() => {
                onExitReplay();
                onClose();
              }}
            >
              Back to Live
            </button>
          </div>
        )}

        {error && <div className="profiles-modal-error">{error}</div>}

        {/* Live Stream Health Strip */}
        <div className="archive-metrics-strip">
          <div className="archive-metric-box">
            <span className="archive-metric-label">Live Refresh Events</span>
            <strong className={`archive-metric-value ${isHeavyStream ? "warn" : "ok"}`}>
              {activeCount.toLocaleString()}
            </strong>
            <span className="archive-metric-sub">
              {baseCount > 0
                ? `${baseCount} baseline + ${newEventsCount.toLocaleString()} live`
                : `${newEventsCount.toLocaleString()} uncompacted`}
            </span>
          </div>
          <div className="archive-metric-box">
            <span className="archive-metric-label">Refresh Payload</span>
            <strong className={`archive-metric-value ${activeBytes >= 1024 * 1024 ? "warn" : "ok"}`}>
              {loading ? "…" : formatBytes(activeBytes)}
            </strong>
            <span className="archive-metric-sub">Sent on browser reload</span>
          </div>
          <div className="archive-metric-box">
            <span className="archive-metric-label">Put Aside (This Profile)</span>
            <strong className="archive-metric-value">
              {(archiveState?.total_archived_events ?? 0).toLocaleString()}
            </strong>
            <span className="archive-metric-sub">
              {archiveState && archiveState.cutoff_seq > 0
                ? `Skipped ≤ #${archiveState.cutoff_seq.toLocaleString()} on restart`
                : "No active watermark"}
            </span>
          </div>
          <div className="archive-metric-box">
            <span className="archive-metric-label">Saved Bundles</span>
            <strong className="archive-metric-value">{archives.length}</strong>
            <span className="archive-metric-sub">
              {formatBytes(archives.reduce((acc, a) => acc + a.size_bytes, 0))} gzipped on disk
            </span>
          </div>
        </div>

        <div className="profiles-modal-columns">
          {/* LEFT COLUMN: ARCHIVE NOW CONTROLS */}
          <section className="profiles-col">
            <div className="profiles-col-head">
              <div>
                <span className="seed-kicker">PUT EVENTS ASIDE</span>
                <h4>Compact Live Iso Floor</h4>
              </div>
            </div>

            <div className="archive-action-card">
              <div className="archive-preset-list" role="radiogroup" aria-label="Archive retention">
                {KEEP_RECENT_OPTIONS.map((opt) => (
                  <button
                    key={opt.value}
                    type="button"
                    className={`archive-preset-btn ${keepRecent === opt.value ? "active" : ""}`}
                    onClick={() => setKeepRecent(opt.value)}
                    disabled={busyKey !== null}
                  >
                    <div className="archive-preset-title">{opt.label}</div>
                    <div className="archive-preset-hint">{opt.hint}</div>
                  </button>
                ))}
              </div>

              <div className="archive-form-fields">
                <label className="archive-field-label">
                  Archive title (optional)
                  <input
                    type="text"
                    value={nameDraft}
                    onChange={(e) => setNameDraft(e.target.value)}
                    placeholder={`e.g. ${overview?.profile_name ?? "Main"} sprint archive…`}
                    disabled={busyKey !== null}
                  />
                </label>
                <label className="archive-field-label">
                  Note (optional)
                  <input
                    type="text"
                    value={noteDraft}
                    onChange={(e) => setNoteDraft(e.target.value)}
                    placeholder="What work happened in this slice?"
                    disabled={busyKey !== null}
                  />
                </label>
              </div>

              <button
                type="button"
                className="btn primary archive-submit-btn"
                disabled={!canArchive}
                onClick={() => void handleArchiveNow()}
              >
                {busyKey === "archive-now"
                  ? "Compressing & Compacting…"
                  : keepRecent === 0
                    ? `Archive ${newEventsCount.toLocaleString()} Events Now`
                    : `Archive Older Events (Keep Last ${keepRecent})`}
              </button>

              {!canArchive && !loading && !readOnly && connected && (
                <div className="archive-inline-note">
                  {newEventsCount === 0
                    ? "Your live timeline is already compacted to its baseline — nothing to archive yet."
                    : `Not enough new events (${newEventsCount}) to keep ${keepRecent}. Choose "Archive all up to now" instead.`}
                </div>
              )}
            </div>

            {/* Watermark recovery box */}
            {archiveState && archiveState.cutoff_seq > 0 && overview?.daemon_attached && (
              <div className="archive-watermark-card">
                <div className="archive-watermark-head">
                  <strong>Active Archive Watermark: seq #{archiveState.cutoff_seq.toLocaleString()}</strong>
                  <span className="badge">epoch {archiveState.state_epoch}</span>
                </div>
                <p className="archive-watermark-copy">
                  On startup and refresh, Iso loads your {archiveState.baseline_event_count}-event
                  live baseline plus only new events after #{archiveState.cutoff_seq.toLocaleString()}.
                  Saved bundles remain replayable on the right.
                </p>
                {!confirmClearWatermark ? (
                  <button
                    type="button"
                    className="mini-btn"
                    disabled={busyKey !== null || readOnly}
                    onClick={() => setConfirmClearWatermark(true)}
                  >
                    Clear Watermark &amp; Reload Full Daemon History…
                  </button>
                ) : (
                  <div className="archive-confirm-row">
                    <span>
                      Reload all ~{(overview.head_seq || archiveState.cutoff_seq).toLocaleString()}{" "}
                      daemon events into live Iso?
                    </span>
                    <div style={{ display: "flex", gap: 6 }}>
                      <button
                        type="button"
                        className="mini-btn"
                        disabled={busyKey !== null}
                        onClick={() => setConfirmClearWatermark(false)}
                      >
                        Cancel
                      </button>
                      <button
                        type="button"
                        className="mini-btn warn"
                        disabled={busyKey !== null}
                        onClick={() => void handleClearWatermark()}
                      >
                        {busyKey === "clear-watermark" ? "Reloading…" : "Yes, Reload All"}
                      </button>
                    </div>
                  </div>
                )}
              </div>
            )}
          </section>

          {/* RIGHT COLUMN: ARCHIVED BUNDLES LIBRARY */}
          <section className="profiles-col">
            <div className="profiles-col-head">
              <div>
                <span className="seed-kicker">ARCHIVED BUNDLES ({archives.length})</span>
                <h4>Saved Offline Event Slices</h4>
              </div>
              {archives.length > 0 && (
                <input
                  type="text"
                  className="archive-search-input"
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                  placeholder="Filter archives…"
                />
              )}
            </div>

            {loading ? (
              <div className="archive-empty-box">Loading archived event bundles…</div>
            ) : filteredArchives.length === 0 ? (
              <div className="archive-empty-box">
                {archives.length === 0
                  ? "No archived event bundles yet. Click Archive Events Now to put older history to the side."
                  : `No archived bundles matched "${searchQuery}".`}
              </div>
            ) : (
              <div className="archive-list">
                {filteredArchives.map((item) => {
                  const isReplaying = activeArchiveId === item.id;
                  const isArmed = armedDeleteId === item.id;
                  const exactDate = new Date(item.archived_at_unix_ms).toLocaleString();
                  return (
                    <div
                      key={item.id}
                      className={`archive-bundle-card ${isReplaying ? "replaying" : ""}`}
                    >
                      <div className="archive-bundle-head">
                        <div>
                          <div className="archive-bundle-name">{item.name}</div>
                          <div className="archive-bundle-meta" title={exactDate}>
                            {formatAge(item.archived_at_unix_ms)} · {exactDate}
                          </div>
                        </div>
                        <div className="archive-bundle-badges">
                          {isReplaying && (
                            <span className="badge" style={{ background: "#0891b2", color: "#fff" }}>
                              REPLAYING
                            </span>
                          )}
                          {item.profile_name && <span className="badge">{item.profile_name}</span>}
                          {item.from_seq > 0 && item.to_seq >= item.from_seq && (
                            <span className="badge">
                              #{item.from_seq.toLocaleString()}–#{item.to_seq.toLocaleString()}
                            </span>
                          )}
                        </div>
                      </div>

                      {item.note && <div className="archive-bundle-note">{item.note}</div>}

                      <div className="archive-bundle-stats">
                        <span className="badge">
                          {item.archived_event_count.toLocaleString()} archived ev
                        </span>
                        <span
                          className="badge"
                          title={`Compressed: ${formatBytes(item.size_bytes)} · Raw JSON: ${formatBytes(item.uncompressed_bytes)}`}
                        >
                          {formatBytes(item.size_bytes)} gz
                          {item.uncompressed_bytes > item.size_bytes
                            ? ` (from ${formatBytes(item.uncompressed_bytes)})`
                            : ""}
                        </span>
                        {(item.total_tokens ?? 0) > 0 && (
                          <span
                            className="badge"
                            style={{ background: "#e0f2fe", color: "#0369a1", fontWeight: 700 }}
                          >
                            Σ {formatCompactTokens(item.total_tokens ?? 0)} tok
                          </span>
                        )}
                        {item.project_ids.slice(0, 4).map((pid) => (
                          <span key={pid} className="badge archive-proj-chip">
                            {pid}
                          </span>
                        ))}
                        {item.project_ids.length > 4 && (
                          <span className="badge">+{item.project_ids.length - 4} more</span>
                        )}
                      </div>

                      <div className="archive-bundle-actions">
                        <button
                          type="button"
                          className="mini-btn green"
                          disabled={busyKey !== null}
                          onClick={() => void handleReplay(item, { autoPlay: false, startAtEnd: false })}
                          title="Open and scrub this archived event slice in read-only Iso Replay mode"
                        >
                          {busyKey === `replay:${item.id}` ? "Loading…" : "▶ Replay in Iso"}
                        </button>
                        <button
                          type="button"
                          className="mini-btn"
                          disabled={busyKey !== null}
                          onClick={() => void handleReplay(item, { autoPlay: false, startAtEnd: true })}
                          title="Jump straight to the final state of this archived bundle"
                        >
                          Final State
                        </button>
                        <button
                          type="button"
                          className="mini-btn"
                          disabled={busyKey !== null}
                          onClick={() => void handleDownloadJson(item)}
                          title="Download decompressed archive as JSON"
                        >
                          ⬇ JSON
                        </button>
                        {!isArmed ? (
                          <button
                            type="button"
                            className="mini-btn"
                            style={{ marginLeft: "auto", color: "#b91c1c" }}
                            disabled={busyKey !== null}
                            onClick={() => setArmedDeleteId(item.id)}
                          >
                            Delete
                          </button>
                        ) : (
                          <div style={{ marginLeft: "auto", display: "flex", gap: 4 }}>
                            <button
                              type="button"
                              className="mini-btn"
                              style={{
                                background: "#dc2626",
                                color: "#fff",
                                borderColor: "#b91c1c",
                              }}
                              disabled={busyKey !== null}
                              onClick={() => void handleDeleteArchive(item)}
                            >
                              {busyKey === `del:${item.id}` ? "Deleting…" : "Confirm"}
                            </button>
                            <button
                              type="button"
                              className="mini-btn"
                              disabled={busyKey !== null}
                              onClick={() => setArmedDeleteId(null)}
                            >
                              Cancel
                            </button>
                          </div>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </section>
        </div>
      </div>
    </div>
  );
};
