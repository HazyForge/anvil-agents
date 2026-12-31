/**
 * Persistent per-user Studio workspace layout preferences (ANV-17).
 * Remembers active workspace view, resizable side dock width, open state,
 * factory split/mini-view mode & split pane width, detached floating windows + z-order,
 * automation sub-tab, and canvas toggles.
 */

export type StudioWorkspaceView =
  | "factory"
  | "inbox"
  | "work"
  | "resources"
  | "context"
  | "automation"
  | "time_travel";

export type StudioDockTab =
  | "chat"
  | "debugger"
  | "trace"
  | "stacks"
  | "builder"
  | "ops"
  | "events"
  | "behaviors";

export type DetachedPanelId =
  | "chat"
  | "debugger"
  | "trace"
  | "stacks"
  | "builder"
  | "ops"
  | "events"
  | "time_travel";

export type AutomationSubTab = "contexts" | "schedules" | "goals" | "agents";

export interface FloatingPanelRect {
  open: boolean;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface StudioLayoutPrefs {
  activeView: StudioWorkspaceView;
  automationSubTab: AutomationSubTab;
  dockOpen: boolean;
  dockWidth: number;
  dockTab: StudioDockTab;
  factorySplitMode: boolean;
  splitFactoryWidth: number;
  detachedPanels: Record<DetachedPanelId, FloatingPanelRect>;
  floatingZOrder: DetachedPanelId[];
  showGrid: boolean;
  showFsTree: boolean;
  hiddenProjects: string[];
  conveyorMotion: "on" | "fast" | "off";
  stackBuilderEvents: boolean;
  showParallelTracks: boolean;
}

const STORAGE_PREFIX = "anvil_studio_layout_v2:";

export function defaultStudioLayoutPrefs(): StudioLayoutPrefs {
  return {
    activeView: "factory",
    automationSubTab: "contexts",
    dockOpen: true,
    dockWidth: 440,
    dockTab: "chat",
    factorySplitMode: false,
    splitFactoryWidth: 460,
    detachedPanels: {
      chat: { open: false, x: 24, y: 64, w: 430, h: 580 },
      debugger: { open: false, x: 64, y: 80, w: 500, h: 600 },
      trace: { open: false, x: 96, y: 92, w: 480, h: 580 },
      stacks: { open: false, x: 112, y: 76, w: 460, h: 560 },
      builder: { open: false, x: 132, y: 88, w: 480, h: 560 },
      ops: { open: false, x: 148, y: 96, w: 460, h: 540 },
      events: { open: false, x: 164, y: 104, w: 480, h: 540 },
      time_travel: { open: false, x: 120, y: 84, w: 560, h: 540 },
    },
    floatingZOrder: ["chat", "debugger", "trace", "stacks", "builder", "ops", "events", "time_travel"],
    showGrid: true,
    showFsTree: true,
    hiddenProjects: [],
    conveyorMotion: "on",
    stackBuilderEvents: true,
    showParallelTracks: false,
  };
}

function clampFloatingRect(rect: FloatingPanelRect): FloatingPanelRect {
  const vw = typeof window !== "undefined" ? window.innerWidth : 1680;
  const vh = typeof window !== "undefined" ? window.innerHeight : 960;
  const w = Math.max(320, Math.min(Math.max(340, vw - 24), Math.round(rect.w)));
  const h = Math.max(260, Math.min(Math.max(300, vh - 64), Math.round(rect.h)));
  const x = Math.max(8, Math.min(Math.max(8, vw - 160), Math.round(rect.x)));
  const y = Math.max(48, Math.min(Math.max(48, vh - 96), Math.round(rect.y)));
  return { open: Boolean(rect.open), x, y, w, h };
}

export function loadStudioLayoutPrefs(userScope = "default"): StudioLayoutPrefs {
  const base = defaultStudioLayoutPrefs();
  try {
    const raw =
      window.localStorage.getItem(`${STORAGE_PREFIX}${userScope}`) ??
      (userScope !== "default" ? window.localStorage.getItem(`${STORAGE_PREFIX}default`) : null);
    if (!raw) return base;
    const parsed = JSON.parse(raw) as Partial<StudioLayoutPrefs>;
    const panelIds: DetachedPanelId[] = [
      "chat",
      "debugger",
      "trace",
      "stacks",
      "builder",
      "ops",
      "events",
      "time_travel",
    ];
    const mergedPanels = {} as Record<DetachedPanelId, FloatingPanelRect>;
    for (const id of panelIds) {
      mergedPanels[id] = clampFloatingRect({
        ...base.detachedPanels[id],
        ...(parsed.detachedPanels?.[id] ?? {}),
      });
    }
    const zOrder = Array.isArray(parsed.floatingZOrder)
      ? ([
          ...parsed.floatingZOrder.filter((x): x is DetachedPanelId =>
            panelIds.includes(x as DetachedPanelId)
          ),
          ...panelIds.filter((x) => !parsed.floatingZOrder?.includes(x)),
        ] as DetachedPanelId[])
      : base.floatingZOrder;
    return {
      ...base,
      ...parsed,
      // Bounded, but not to this window: loading on a phone must not shrink the saved desktop widths.
      dockWidth: boundWidth(
        typeof parsed.dockWidth === "number" ? parsed.dockWidth : base.dockWidth,
        DOCK_WIDTH
      ),
      splitFactoryWidth: boundWidth(
        typeof parsed.splitFactoryWidth === "number"
          ? parsed.splitFactoryWidth
          : base.splitFactoryWidth,
        SPLIT_FACTORY_WIDTH
      ),
      detachedPanels: mergedPanels,
      floatingZOrder: zOrder,
      hiddenProjects: Array.isArray(parsed.hiddenProjects)
        ? parsed.hiddenProjects
            .filter((x): x is string => typeof x === "string" && x.trim().length > 0)
        : base.hiddenProjects,
    };
  } catch {
    return base;
  }
}

export function saveStudioLayoutPrefs(prefs: StudioLayoutPrefs, userScope = "default"): void {
  try {
    window.localStorage.setItem(`${STORAGE_PREFIX}${userScope}`, JSON.stringify(prefs));
  } catch {
    // Ignore storage quota errors in restricted browser environments.
  }
}

const DOCK_WIDTH = { min: 320, max: 820, share: 0.52, floor: 460 };
const SPLIT_FACTORY_WIDTH = { min: 300, max: 920, share: 0.62, floor: 420 };
type PaneLimits = typeof DOCK_WIDTH;

const boundWidth = (px: number, { min, max }: PaneLimits) =>
  Math.max(min, Math.min(max, Math.round(px)));

function fitWidth(px: number, limits: PaneLimits, vw: number): number {
  const max = Math.max(limits.floor, Math.floor(vw * limits.share));
  return boundWidth(Math.min(px, max), limits);
}

const viewportWidth = () => (typeof window !== "undefined" ? window.innerWidth : 1680);

/** Widths that fit the current window: for drawing and dragging, never for restoring a saved width. */
export function clampDockWidth(px: number, vw = viewportWidth()): number {
  return fitWidth(px, DOCK_WIDTH, vw);
}

export function clampSplitFactoryWidth(px: number, vw = viewportWidth()): number {
  return fitWidth(px, SPLIT_FACTORY_WIDTH, vw);
}

/**
 * At or below this width panes stack instead of sitting side by side: the Execution Dock is a sheet
 * over the Factory, and Split Factory puts the canvas above the view. Keep in step with `styles.css`.
 */
export const DOCK_SHEET_MAX_WIDTH = 768;

/** At or below this width the canvas controls and Split Factory chrome are compact. Keep in step with `styles.css`. */
export const PHONE_MAX_WIDTH = 480;

/** The engine renders at most this many project mats (`MAX_RENDERED_PROJECTS` in `anvil-iso`). */
const MAX_FACTORY_MATS = 8;

/**
 * Whether a mat filter restored on page load should be dropped because it leaves the floor empty:
 * - `"wait"` until the scene holds the projects the server reported,
 * - `"reset"` when every mat is hidden,
 * - `"keep"` when at least one mat is showing.
 */
export function restoredMatFilterVerdict(
  mats: readonly { id: string; hidden: boolean }[],
  projectIds: readonly string[]
): "wait" | "reset" | "keep" {
  if (mats.length === 0) return "wait";
  const known = new Set(mats.map((mat) => mat.id));
  if (mats.length < MAX_FACTORY_MATS && projectIds.some((id) => !known.has(id))) return "wait";
  return mats.every((mat) => mat.hidden) ? "reset" : "keep";
}

/** Moves the inspected project to the front, leaving the other projects in order. */
export function inspectedFirst<T extends { project: { id: string } }>(
  projects: readonly T[],
  inspectedId: string | null
): T[] {
  const isInspected = (entry: T) => entry.project.id === inspectedId;
  return [...projects.filter(isInspected), ...projects.filter((entry) => !isInspected(entry))];
}
