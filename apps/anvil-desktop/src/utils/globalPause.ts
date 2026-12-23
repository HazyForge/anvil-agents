import type { GlobalPauseStateDto } from "../types";

/** `9:14 PM` for today, `Dec 21, 9:14 PM` otherwise. */
export function formatPausedAt(iso: string | null | undefined, now = new Date()): string | null {
  if (!iso) return null;
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return null;
  const sameDay = at.toDateString() === now.toDateString();
  return at.toLocaleString([], {
    ...(sameDay ? {} : { month: "short", day: "numeric" }),
    hour: "numeric",
    minute: "2-digit",
  });
}

export interface ProjectPauseControl {
  label: string;
  nextPaused: boolean;
  title?: string;
}

/**
 * Per-project pause button. While everything is paused, the daemon keeps the project stopped and
 * only records whether it should run again after Resume All, so the button says exactly that.
 */
export function projectPauseControl(
  pause: GlobalPauseStateDto | null,
  projectId: string,
  builderPaused: boolean
): ProjectPauseControl {
  if (!pause?.global_paused) {
    return { label: builderPaused ? "Resume" : "Pause", nextPaused: !builderPaused };
  }
  const staysPaused = Boolean(pause.prior_project_paused?.[projectId]);
  return staysPaused
    ? {
        label: "Resume with all",
        nextPaused: false,
        title: "This project stays paused after Resume All. Click to let it resume with the others.",
      }
    : {
        label: "Keep paused",
        nextPaused: true,
        title: "This project resumes with Resume All. Click to keep it paused.",
      };
}
