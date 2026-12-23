import React, { useCallback, useRef, useState } from "react";
import { bridgeApi } from "./client";
import {
  describePauseResult,
  describeResumeResult,
  formatPausedAt,
  normalizeGlobalPause,
} from "./globalPause";
import type { GlobalPauseStateDto } from "./types";

type PauseBusy = "pausing" | "resuming" | "reason" | null;

export interface GlobalPauseController {
  state: GlobalPauseStateDto | null;
  busy: PauseBusy;
  error: string | null;
  /** Adopt state pushed over `/ws` (snapshot or live update). */
  receive: (raw: unknown) => void;
  refresh: () => Promise<void>;
  pauseAll: () => Promise<void>;
  resumeAll: () => Promise<void>;
  saveReason: (reason: string) => Promise<boolean>;
  clearError: () => void;
}

/** One controller per Studio tab; the daemon stays the source of truth across all clients. */
export function useGlobalPause(onNotify: (msg: string) => void): GlobalPauseController {
  const [state, setState] = useState<GlobalPauseStateDto | null>(null);
  const [busy, setBusy] = useState<PauseBusy>(null);
  const [error, setError] = useState<string | null>(null);
  const inFlight = useRef(false);
  const revision = useRef(0);

  const receive = useCallback((raw: unknown) => {
    const next = normalizeGlobalPause(raw);
    if (!next) return;
    revision.current += 1;
    setState(next);
  }, []);

  const refresh = useCallback(async () => {
    const seen = revision.current;
    try {
      const fresh = await bridgeApi.getGlobalPause();
      // A live update that arrived meanwhile is newer than this read.
      if (revision.current === seen) receive(fresh);
    } catch {
      // The live stream still delivers the state.
    }
  }, [receive]);

  const run = async (
    kind: Exclude<PauseBusy, null>,
    action: () => Promise<string | null>
  ): Promise<boolean> => {
    if (inFlight.current) return false;
    inFlight.current = true;
    setBusy(kind);
    setError(null);
    let ok = true;
    try {
      const message = await action();
      if (message) onNotify(message);
    } catch (err) {
      ok = false;
      const detail = err instanceof Error ? err.message : String(err);
      setError(
        kind === "resuming"
          ? `Could not resume: ${detail}`
          : kind === "reason"
            ? `Could not save the reason: ${detail}`
            : `Could not finish pausing: ${detail}`
      );
    }
    // Read back current state instead of trusting the action's own response: pausing can take a
    // while, and another client may have resumed since.
    await refresh();
    inFlight.current = false;
    setBusy(null);
    return ok;
  };

  return {
    state,
    busy,
    error,
    receive,
    refresh,
    pauseAll: async () => {
      await run("pausing", async () => describePauseResult(await bridgeApi.pauseAll()));
    },
    resumeAll: async () => {
      await run("resuming", async () => describeResumeResult(await bridgeApi.resumeAll()));
    },
    saveReason: (reason) =>
      run("reason", async () => {
        // Re-sending Pause All only updates the reason; nothing running is touched.
        await bridgeApi.pauseAll(reason, false);
        return null;
      }),
    clearError: () => setError(null),
  };
}

const PauseGlyph: React.FC<{ paused: boolean }> = ({ paused }) => (
  <svg width="10" height="10" viewBox="0 0 10 10" fill="currentColor" aria-hidden="true">
    {paused ? (
      <path d="M2 1l7 4-7 4z" />
    ) : (
      <path d="M1.5 1h2.5v8H1.5zM6 1h2.5v8H6z" />
    )}
  </svg>
);

interface GlobalPauseProps {
  controller: GlobalPauseController;
  connected: boolean;
}

export const GlobalPauseButton: React.FC<GlobalPauseProps> = ({ controller, connected }) => {
  const { state, busy } = controller;
  const paused = Boolean(state?.global_paused);
  const label =
    busy === "pausing"
      ? "Pausing…"
      : busy === "resuming"
        ? "Resuming…"
        : paused
          ? "Resume All"
          : "Pause All";
  return (
    <button
      type="button"
      className={`pill-btn global-pause-btn ${paused ? "is-paused" : ""}`}
      disabled={!connected || busy !== null}
      aria-busy={busy !== null}
      onClick={() => void (paused ? controller.resumeAll() : controller.pauseAll())}
      title={
        paused
          ? "Resume All: each project returns to the pause setting it had before."
          : "Pause All: stops builders and background loops to free CPU and RAM. Work items stay in the queue."
      }
    >
      <PauseGlyph paused={paused} />
      {label}
    </button>
  );
};

export const GlobalPauseBanner: React.FC<GlobalPauseProps> = ({ controller, connected }) => {
  const { state, busy, error } = controller;
  const [reasonDraft, setReasonDraft] = useState<string | null>(null);
  const paused = Boolean(state?.global_paused);

  if (!paused) {
    if (!error) return null;
    return (
      <div className="global-pause-banner is-error" role="alert">
        <span>{error}</span>
        <button type="button" className="pill-btn" onClick={controller.clearError}>
          Dismiss
        </button>
      </div>
    );
  }

  const since = formatPausedAt(state?.paused_at);
  const staying = Object.values(state?.prior_project_paused ?? {}).filter(Boolean).length;

  const submitReason = async (e: React.FormEvent) => {
    e.preventDefault();
    const next = reasonDraft?.trim();
    if (!next) return;
    if (await controller.saveReason(next)) setReasonDraft(null);
  };

  return (
    <div className="global-pause-banner" role="status">
      <div className="global-pause-copy">
        <strong>
          All work paused{since ? ` since ${since}` : ""}
          {state?.reason ? `: ${state.reason}` : ""}
        </strong>
        <span>
          {busy === "pausing"
            ? "Stopping active builders…"
            : staying > 0
              ? `Work items stay in the queue. Resume All leaves ${staying} project${staying === 1 ? "" : "s"} paused, as before.`
              : "Work items stay in the queue. Resume All restores every project."}
        </span>
        {error && (
          <span className="global-pause-error" role="alert">
            {error}
          </span>
        )}
      </div>
      <div className="global-pause-actions">
        {reasonDraft === null ? (
          <button
            type="button"
            className="pill-btn"
            disabled={!connected || busy !== null}
            onClick={() => setReasonDraft(state?.reason ?? "")}
          >
            {state?.reason ? "Edit reason" : "Add reason"}
          </button>
        ) : (
          <form className="global-pause-reason" onSubmit={(e) => void submitReason(e)}>
            <input
              autoFocus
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
              className="pill-btn"
              disabled={!connected || busy !== null || !reasonDraft.trim()}
            >
              {busy === "reason" ? "Saving…" : "Save"}
            </button>
            <button type="button" className="pill-btn" onClick={() => setReasonDraft(null)}>
              Cancel
            </button>
          </form>
        )}
      </div>
    </div>
  );
};
