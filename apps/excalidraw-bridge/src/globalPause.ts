import type { GlobalPauseActionResultDto, GlobalPauseStateDto } from "./types";

export function normalizeGlobalPause(raw: unknown): GlobalPauseStateDto | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  if (typeof obj.global_paused !== "boolean") return null;
  const text = (v: unknown) => (typeof v === "string" && v.trim() ? v.trim() : null);
  return {
    global_paused: obj.global_paused,
    paused_at: text(obj.paused_at),
    reason: text(obj.reason),
    paused_by: text(obj.paused_by),
    prior_project_paused:
      obj.prior_project_paused && typeof obj.prior_project_paused === "object"
        ? (obj.prior_project_paused as Record<string, boolean>)
        : {},
  };
}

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

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

export function describePauseResult(res: GlobalPauseActionResultDto): string {
  if (!res.changed) return "Everything was already paused.";
  const parts: string[] = [];
  if (res.active_builders_aborted > 0) {
    parts.push(`stopped ${plural(res.active_builders_aborted, "builder")}`);
  }
  if (res.work_items_requeued > 0) {
    parts.push(`returned ${plural(res.work_items_requeued, "work item")} to the queue`);
  }
  return parts.length > 0 ? `All work paused: ${parts.join(", ")}.` : "All work paused.";
}

export function describeResumeResult(res: GlobalPauseActionResultDto): string {
  if (!res.changed) return "Everything was already running.";
  return res.projects_kept_paused > 0
    ? `Resumed ${plural(res.projects_resumed, "project")}. ${plural(res.projects_kept_paused, "project")} stayed paused, as before.`
    : `Resumed ${plural(res.projects_resumed, "project")}.`;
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
