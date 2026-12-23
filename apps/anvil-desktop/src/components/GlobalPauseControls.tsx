import React, { useRef, useState } from "react";
import { desktopApi } from "../ipc";
import type { DesktopSnapshot, GlobalPauseStateDto } from "../types";
import { formatPausedAt } from "../utils/globalPause";

type PauseBusy = "pausing" | "resuming" | "reason" | null;

export interface GlobalPauseController {
  state: GlobalPauseStateDto | null;
  connected: boolean;
  busy: PauseBusy;
  error: string | null;
  pauseAll: () => Promise<boolean>;
  resumeAll: () => Promise<boolean>;
  saveReason: (reason: string) => Promise<boolean>;
  clearError: () => void;
}

/** Pause state always comes from the native snapshot, which follows the daemon's live events. */
export function useGlobalPause(snapshot: DesktopSnapshot): GlobalPauseController {
  const [busy, setBusy] = useState<PauseBusy>(null);
  const [error, setError] = useState<string | null>(null);
  const inFlight = useRef(false);

  const run = async (
    kind: Exclude<PauseBusy, null>,
    failure: string,
    action: () => Promise<unknown>
  ): Promise<boolean> => {
    if (inFlight.current) return false;
    inFlight.current = true;
    setBusy(kind);
    setError(null);
    try {
      await action();
      return true;
    } catch (err) {
      setError(`${failure}: ${err instanceof Error ? err.message : String(err)}`);
      return false;
    } finally {
      inFlight.current = false;
      setBusy(null);
    }
  };

  return {
    state: snapshot.health?.global_pause ?? null,
    connected: snapshot.connection_phase === "connected",
    busy,
    error,
    pauseAll: () => run("pausing", "Could not finish pausing", () => desktopApi.pauseAll()),
    resumeAll: () => run("resuming", "Could not resume", () => desktopApi.resumeAll()),
    // Re-sending Pause All only updates the reason; nothing running is touched.
    saveReason: (reason) =>
      run("reason", "Could not save the reason", () => desktopApi.pauseAll(reason, false)),
    clearError: () => setError(null),
  };
}

export const GlobalPauseButton: React.FC<{ controller: GlobalPauseController }> = ({
  controller,
}) => {
  const { state, busy, connected } = controller;
  const paused = Boolean(state?.global_paused);
  return (
    <button
      type="button"
      className={`global-pause-btn ${paused ? "is-paused" : ""}`}
      disabled={!connected || busy !== null}
      aria-busy={busy !== null}
      onClick={() => void (paused ? controller.resumeAll() : controller.pauseAll())}
      title={
        paused
          ? "Resume All: each project returns to the pause setting it had before."
          : "Pause All: stops builders and background loops to free CPU and RAM. Work items stay in the queue."
      }
    >
      <svg width="10" height="10" viewBox="0 0 10 10" fill="currentColor" aria-hidden="true">
        <path d={paused ? "M2 1l7 4-7 4z" : "M1.5 1h2.5v8H1.5zM6 1h2.5v8H6z"} />
      </svg>
      <span>
        {busy === "pausing"
          ? "Pausing…"
          : busy === "resuming"
            ? "Resuming…"
            : paused
              ? "Resume All"
              : "Pause All"}
      </span>
    </button>
  );
};

export const GlobalPauseBanner: React.FC<{ controller: GlobalPauseController }> = ({
  controller,
}) => {
  const { state, busy, error, connected } = controller;
  const [reasonDraft, setReasonDraft] = useState<string | null>(null);

  if (!state?.global_paused) {
    if (!error) return null;
    return (
      <div className="connection-banner phase-disconnected" role="alert">
        <span>{error}</span>
        <button type="button" className="btn-ghost-xs" onClick={controller.clearError}>
          Dismiss
        </button>
      </div>
    );
  }

  const since = formatPausedAt(state.paused_at);
  const staying = Object.values(state.prior_project_paused ?? {}).filter(Boolean).length;

  const submitReason = async (e: React.FormEvent) => {
    e.preventDefault();
    const next = reasonDraft?.trim();
    if (!next) return;
    if (await controller.saveReason(next)) setReasonDraft(null);
  };

  return (
    <div className="connection-banner global-pause-banner" role="status">
      <div className="connection-banner-text">
        <strong>
          All work paused{since ? ` since ${since}` : ""}
          {state.reason ? `: ${state.reason}` : ""}
        </strong>{" "}
        <span>
          {busy === "pausing"
            ? "Stopping active builders…"
            : staying > 0
              ? `Work items stay in the queue. Resume All leaves ${staying} project${staying === 1 ? "" : "s"} paused, as before.`
              : "Work items stay in the queue. Resume All restores every project."}
        </span>
        {error && (
          <div className="global-pause-error" role="alert">
            {error}
          </div>
        )}
      </div>
      {reasonDraft === null ? (
        <div className="connection-banner-actions">
          <button
            type="button"
            className="btn-ghost-xs"
            disabled={!connected || busy !== null}
            onClick={() => setReasonDraft(state.reason ?? "")}
          >
            {state.reason ? "Edit reason" : "Add reason"}
          </button>
        </div>
      ) : (
        <form className="connection-banner-actions" onSubmit={(e) => void submitReason(e)}>
          <input
            autoFocus
            className="mini-input"
            aria-label="Reason for pausing"
            maxLength={200}
            value={reasonDraft}
            disabled={busy !== null}
            onChange={(e) => setReasonDraft(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") setReasonDraft(null);
            }}
          />
          <button
            type="submit"
            className="btn-ghost-xs"
            disabled={!connected || busy !== null || !reasonDraft.trim()}
          >
            {busy === "reason" ? "Saving…" : "Save"}
          </button>
          <button type="button" className="btn-ghost-xs" onClick={() => setReasonDraft(null)}>
            Cancel
          </button>
        </form>
      )}
    </div>
  );
};
