/**
 * Persistent per-user Studio workspace layout preferences (ANV-17).
 * Remembers active workspace view, resizable side dock width, open state,
 * factory split/mini-view mode, detached floating windows, and canvas toggles.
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

export type DetachedPanelId = "chat" | "debugger" | "trace" | "time_travel";

export interface FloatingPanelRect {
  open: boolean;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface StudioLayoutPrefs {
  activeView: StudioWorkspaceView;
  dockOpen: boolean;
  dockWidth: number;
  dockTab: StudioDockTab;
  factorySplitMode: boolean;
  detachedPanels: Record<DetachedPanelId, FloatingPanelRect>;
  showGrid: boolean;
  showFsTree: boolean;
  conveyorMotion: "on" | "fast" | "off";
  stackBuilderEvents: boolean;
  showParallelTracks: boolean;
}

const STORAGE_PREFIX = "anvil_studio_layout_v2:";

export function defaultStudioLayoutPrefs(): StudioLayoutPrefs {
  return {
    activeView: "factory",
    dockOpen: true,
    dockWidth: 440,
    dockTab: "chat",
    factorySplitMode: false,
    detachedPanels: {
      chat: { open: false, x: 24, y: 64, w: 420, h: 560 },
      debugger: { open: false, x: 64, y: 80, w: 480, h: 580 },
      trace: { open: false, x: 96, y: 92, w: 460, h: 560 },
      time_travel: { open: false, x: 120, y: 84, w: 540, h: 520 },
    },
    showGrid: true,
    showFsTree: true,
    conveyorMotion: "on",
    stackBuilderEvents: true,
    showParallelTracks: false,
  };
}

export function loadStudioLayoutPrefs(userScope = "default"): StudioLayoutPrefs {
  const base = defaultStudioLayoutPrefs();
  try {
    const raw = window.localStorage.getItem(`${STORAGE_PREFIX}${userScope}`);
    if (!raw) return base;
    const parsed = JSON.parse(raw) as Partial<StudioLayoutPrefs>;
    return {
      ...base,
      ...parsed,
      dockWidth: clampDockWidth(
        typeof parsed.dockWidth === "number" ? parsed.dockWidth : base.dockWidth
      ),
      detachedPanels: {
        chat: { ...base.detachedPanels.chat, ...(parsed.detachedPanels?.chat ?? {}) },
        debugger: { ...base.detachedPanels.debugger, ...(parsed.detachedPanels?.debugger ?? {}) },
        trace: { ...base.detachedPanels.trace, ...(parsed.detachedPanels?.trace ?? {}) },
        time_travel: {
          ...base.detachedPanels.time_travel,
          ...(parsed.detachedPanels?.time_travel ?? {}),
        },
      },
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

export function clampDockWidth(px: number): number {
  const max = Math.min(820, Math.max(460, Math.floor(window.innerWidth * 0.52)));
  return Math.max(320, Math.min(max, Math.round(px)));
}
