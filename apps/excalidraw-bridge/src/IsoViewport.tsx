import React, { useCallback, useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  FALLBACK_BUILDER_DEFAULT_MODEL_BY_HARNESS,
  resolveBuilderDefaultModels,
  resolveBuilderModelPresets,
  resolveLlmBuildingModelPresets,
  type ModelCatalogSnapshot,
} from "@anvil/ui";
import type {
  BuildingModelTarget,
  ContextCompositionReportDto,
  ContextSelectionItemDto,
  DraggableNodeInfo,
  EditorOption,
  InspectInfo,
  IsoPalette,
  IsoTraceHighlight,
  RenderPrimitive,
  RenderScene,
  RouteDecisionViz,
  WorktreeHoverMeta,
} from "./types";
import { bridgeApi } from "./client";
import { DOCK_SHEET_MAX_WIDTH, PHONE_MAX_WIDTH } from "./layoutPrefs";
import { useMediaQuery } from "./useMediaQuery";
import { InlineCodeText } from "./InlineCodeText";
import {
  flattenContextPieces,
  getContextOriginStyle,
  isSystemPromptPiece,
  resolveIsoBuildingContextQuery,
  resolveSourceIsoNodeId,
} from "./contextProvenance";
import {
  drawConveyorParcel,
  drawIsoBeltRun,
  drawPortDock,
  drawSplitterHub,
  evaluateParcelMotion,
  type ConveyorMotionMode,
  type EvaluatedParcel,
  type ShowcaseConveyorState,
} from "./conveyorRender";
import {
  drawLiveCourierSprite,
  evaluateCourierMission,
  getLoadedCourierAtlasSync,
  loadCourierAtlas,
} from "./courierRenderer";
import { drawRoadsideBanner } from "./roadsideBanner";
import { containChipLeft, placeCanvasBadge } from "./studioPolish";

const CELL_X_DX = 10.4;
const CELL_X_DY = 6.0;
const CELL_Y_DX = -10.4;
const CELL_Y_DY = 6.0;
const CELL_Z_DY = -12.0;

interface PaletteStyle {
  stroke: string;
  top: string;
  left: string;
  right: string;
  text: string;
  glow: string;
}

const PALETTES: Record<IsoPalette, PaletteStyle> = {
  grey: {
    stroke: "#475569",
    top: "#f8fafc",
    left: "#cbd5e1",
    right: "#e2e8f0",
    text: "#334155",
    glow: "rgba(71, 85, 105, 0.22)",
  },
  dark: {
    stroke: "#1e293b",
    top: "#475569",
    left: "#1e293b",
    right: "#334155",
    text: "#f8fafc",
    glow: "rgba(30, 41, 59, 0.25)",
  },
  orange: {
    stroke: "#c2410c",
    top: "#fff7ed",
    left: "#fb923c",
    right: "#fed7aa",
    text: "#9a3412",
    glow: "rgba(234, 88, 12, 0.35)",
  },
  blue: {
    stroke: "#1d4ed8",
    top: "#eff6ff",
    left: "#60a5fa",
    right: "#bfdbfe",
    text: "#1e40af",
    glow: "rgba(37, 99, 235, 0.3)",
  },
  purple: {
    stroke: "#7e22ce",
    top: "#faf5ff",
    left: "#c084fc",
    right: "#e9d5ff",
    text: "#6b21a8",
    glow: "rgba(147, 51, 234, 0.28)",
  },
  green: {
    stroke: "#15803d",
    top: "#f0fdf4",
    left: "#4ade80",
    right: "#bbf7d0",
    text: "#166534",
    glow: "rgba(22, 163, 74, 0.3)",
  },
  red: {
    stroke: "#b91c1c",
    top: "#fef2f2",
    left: "#f87171",
    right: "#fecaca",
    text: "#991b1b",
    glow: "rgba(220, 38, 38, 0.35)",
  },
  yellow: {
    stroke: "#b45309",
    top: "#fffbeb",
    left: "#fbbf24",
    right: "#fde68a",
    text: "#92400e",
    glow: "rgba(217, 119, 6, 0.3)",
  },
  cyan: {
    stroke: "#0e7490",
    top: "#ecfeff",
    left: "#22d3ee",
    right: "#a5f3fc",
    text: "#155e75",
    glow: "rgba(8, 145, 178, 0.3)",
  },
  pink: {
    stroke: "#a21caf",
    top: "#fdf4ff",
    left: "#e879f9",
    right: "#f5d0fe",
    text: "#86198f",
    glow: "rgba(192, 38, 211, 0.3)",
  },
};

function isoToWorld(x: number, y: number, z: number): { x: number; y: number } {
  return {
    x: x * CELL_X_DX + y * CELL_Y_DX,
    y: x * CELL_X_DY + y * CELL_Y_DY + z * CELL_Z_DY,
  };
}

function worldDeltaToIso(dx: number, dy: number): { x: number; y: number } {
  const diff = dx / CELL_X_DX;
  const sum = dy / CELL_X_DY;
  return {
    x: 0.5 * (sum + diff),
    y: 0.5 * (sum - diff),
  };
}

interface Pt {
  x: number;
  y: number;
}

interface HitRegion {
  id: string;
  nodeId: string;
  polygon: Pt[];
  inspect?: InspectInfo;
  accent: string;
  routeId?: string;
  contextId?: string;
  isoAction?: {
    action: string;
    projectId: string;
    workerId?: string;
    path?: string;
    worktreePath?: string;
    disabled?: boolean;
    noDrag?: boolean;
  };
  fsMeta?: {
    projectId: string;
    workerId?: string;
    path: string;
    worktreePath?: string;
    isDir: boolean;
    folded: boolean;
  };
  wtMeta?: WorktreeHoverMeta;
}

interface DragState {
  mode: "pan" | "node";
  startClientX: number;
  startClientY: number;
  startPanX: number;
  startPanY: number;
  nodeId?: string;
  nodeInfo?: DraggableNodeInfo;
  worldDx: number;
  worldDy: number;
  moved: boolean;
}

/** Canvas camera: pan in CSS px, zoom as a world-to-screen multiplier. */
export interface IsoCamera {
  panX: number;
  panY: number;
  zoom: number;
}

export interface IsoScreenRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface IsoViewportHandle {
  fitView: () => void;
  zoomBy: (factor: number) => void;
  focusNode: (nodeId: string) => void;
  getCamera: () => IsoCamera;
  /** Apply a camera immediately (scripted showcase camera moves tween through this). */
  setCamera: (cam: IsoCamera) => void;
  /** Camera that frames every node, without applying it. */
  computeFitCamera: () => IsoCamera | null;
  /** Camera centring `nodeId` at viewport fraction (fx, fy) at `zoom`, without applying it. */
  computeNodeCamera: (nodeId: string, zoom: number, fx?: number, fy?: number) => IsoCamera | null;
  /** Screen rect of a node's footprint under the current camera, relative to the viewport. */
  getNodeScreenRect: (nodeId: string) => IsoScreenRect | null;
  /** Screen point (top-face centre) of one file/folder block in a project's FS island. */
  getFsNodeScreenPoint: (projectId: string, path: string) => { x: number; y: number } | null;
  /** Ids of every node in the current scene (authoring aid for showcase targets). */
  listNodeIds: () => string[];
  /** Drive deterministic Showcase conveyor/parcel playback from iso-motion script clock `t` (`null` returns to Live clock). */
  setShowcaseConveyor: (state: ShowcaseConveyorState | null) => void;
}

interface BuildingModelPreset {
  label: string;
  model: string;
}

const BUILDER_HARNESS_OPTIONS = ["pi", "codex", "claude", "agy", "master"] as const;

type MasterAccessChoice = "hands_off" | "rw" | "ro";

const MASTER_ACCESS_CHOICES: { value: MasterAccessChoice; label: string; title: string }[] = [
  {
    value: "hands_off",
    label: "Hands-Off Supervisor",
    title: "Master inspects files, runs tests, and drives Subordinate via anvil-drive; Subordinate makes all code edits.",
  },
  {
    value: "rw",
    label: "Turn-Locked RW",
    title: "Master may also directly edit workspace files when Subordinate is idle.",
  },
  {
    value: "ro",
    label: "Read-Only",
    title: "Master runs strictly read-only alongside the anvil-drive bridge.",
  },
];

function stripMasterAccessSuffix(spec: string): string {
  const pipeIdx = spec.indexOf("|");
  return (pipeIdx >= 0 ? spec.slice(0, pipeIdx) : spec).trim();
}

function extractMasterAccessChoice(spec: string): MasterAccessChoice {
  const pipeIdx = spec.indexOf("|");
  if (pipeIdx < 0) return "hands_off";
  const tail = spec.slice(pipeIdx + 1).trim().toLowerCase();
  if (tail === "rw" || tail === "read-write" || tail === "turn_locked_rw" || tail === "turn-locked-rw") {
    return "rw";
  }
  if (tail === "ro" || tail === "read-only" || tail === "read_only") {
    return "ro";
  }
  return "hands_off";
}

function applyMasterAccessChoice(
  spec: string,
  mode: MasterAccessChoice,
  fallbackMasterSpec = FALLBACK_BUILDER_DEFAULT_MODEL_BY_HARNESS.master
): string {
  const base = stripMasterAccessSuffix(spec) || fallbackMasterSpec;
  if (mode === "rw") return `${base} | rw`;
  if (mode === "ro") return `${base} | ro`;
  return base;
}

interface IsoViewportProps {
  scene: RenderScene | null;
  onSnapNode: (nodeId: string, worldDx: number, worldDy: number) => void;
  selectedRouteId?: string | null;
  previewRouteId?: string | null;
  highlightedContextId?: string | null;
  traceHighlight?: IsoTraceHighlight | null;
  onClearTraceHighlight?: () => void;
  onInspectBuilding?: (nodeId: string, primId: string, inspect: InspectInfo) => void;
  onInspectBuildingContext?: (nodeId: string, primId: string, inspect: InspectInfo) => void;
  onOpenAgentCockpit?: (nodeId: string) => void;
  onOpenIntervention?: (nodeId: string, inspect?: InspectInfo) => void;
  onOpenCapacity?: () => void;
  replayNonce?: number;
  conveyorMotion?: ConveyorMotionMode;
  onSelectRoute?: (routeId: string | null) => void;
  onSelectContext?: (contextId: string | null) => void;
  onOpenScheduler?: () => void;
  onOpenGoals?: () => void;
  onIsoAction?: (action: {
    action: string;
    projectId: string;
    workerId?: string;
    path?: string;
    worktreePath?: string;
    editor?: string;
    wtMeta?: WorktreeHoverMeta;
  }) => void;
  onUpdateBuildingModel?: (req: {
    target: BuildingModelTarget;
    model: string | null;
    harness?: string;
  }) => Promise<void>;
  canEditBuildingModels?: boolean;
  modelCatalog?: ModelCatalogSnapshot | null;
  editors?: EditorOption[];
  preferredEditor?: string;
  onChangePreferredEditor?: (editorId: string) => void;
  /** Always-on scrollable Live Iso mode: dragging anywhere pans, scroll wheel pans, pinch zooms. */
  panOnly?: boolean;
  /** Changes when the active runtime profile or state epoch switches; clears stale pinned inspectors. */
  profileResetKey?: string;
  /** Visual-only project mat visibility controls (hidden mats still track all live state). */
  onToggleProjectHidden?: (projectId: string) => void;
  onFocusOnlyProject?: (projectId: string, nodeId?: string) => void;
  onShowAllProjects?: () => void;
  /**
   * Opens a project in the Execution Dock, or picks it in the canvas when `splitPane` is set;
   * omitted where neither applies (Live Iso, showcase).
   */
  onInspectProject?: (projectId: string, nodeId: string) => void;
  /** The canvas sits beside another view, so its controls say they belong to the Factory. */
  splitPane?: boolean;
  /** Project whose details are on screen, marked in the Mats bar. */
  inspectedProjectId?: string | null;
}

const EyeIcon: React.FC<{ off: boolean }> = ({ off }) => (
  <svg
    width="13"
    height="13"
    viewBox="0 0 16 16"
    fill="none"
    stroke="currentColor"
    strokeWidth="1.5"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <path d="M1.5 8S4 3.5 8 3.5 14.5 8 14.5 8 12 12.5 8 12.5 1.5 8 1.5 8Z" />
    <circle cx="8" cy="8" r="2" />
    {off && <path d="M2.5 13.5 13.5 2.5" />}
  </svg>
);

function findSceneNode(nodes: DraggableNodeInfo[], nodeId: string): DraggableNodeInfo | undefined {
  return nodes.find(
    (n) =>
      n.node_id === nodeId ||
      (nodeId.startsWith("fs:") && !nodeId.includes("@") && n.node_id.startsWith(`${nodeId}@`))
  );
}

function pointInPoly(px: number, py: number, poly: Pt[]): boolean {
  let inside = false;
  for (let i = 0, j = poly.length - 1; i < poly.length; j = i++) {
    const xi = poly[i].x;
    const yi = poly[i].y;
    const xj = poly[j].x;
    const yj = poly[j].y;
    const intersect =
      yi > py !== yj > py && px < ((xj - xi) * (py - yi)) / (yj - yi + 1e-9) + xi;
    if (intersect) inside = !inside;
  }
  return inside;
}

const textWidthCache = new Map<string, number>();

function measureTextCached(ctx: CanvasRenderingContext2D, font: string, text: string): number {
  const key = `${font}\0${text}`;
  const hit = textWidthCache.get(key);
  if (hit !== undefined) return hit;
  ctx.font = font;
  const width = ctx.measureText(text).width;
  if (textWidthCache.size > 1500) {
    textWidthCache.clear();
  }
  textWidthCache.set(key, width);
  return width;
}

function easeOutBack(t: number): number {
  const c1 = 1.70158;
  const c3 = c1 + 1;
  return 1 + c3 * Math.pow(t - 1, 3) + c1 * Math.pow(t - 1, 2);
}

export const IsoViewport = React.forwardRef<IsoViewportHandle, IsoViewportProps>(
  function IsoViewport(
    {
      scene,
      onSnapNode,
      selectedRouteId = null,
      previewRouteId = null,
      highlightedContextId = null,
      traceHighlight = null,
      onClearTraceHighlight,
      onInspectBuilding,
      onInspectBuildingContext,
      onOpenAgentCockpit,
      onOpenIntervention,
      onOpenCapacity,
      replayNonce = 0,
      conveyorMotion = "on",
      onSelectRoute,
      onSelectContext,
      onOpenScheduler,
      onOpenGoals,
      onIsoAction,
      onUpdateBuildingModel,
      canEditBuildingModels = false,
      modelCatalog = null,
      editors = [],
      preferredEditor = "auto",
      onChangePreferredEditor,
      panOnly = false,
      profileResetKey,
      onToggleProjectHidden,
      onFocusOnlyProject,
      onShowAllProjects,
      onInspectProject,
      inspectedProjectId = null,
      splitPane = false,
    },
    ref
  ) {
    // On a small canvas the Mats list floats above its toggle and starts folded, so it does not cover
    // the scene. Each layout remembers its own state.
    const matsFloat = useMediaQuery(
      `(max-width: ${splitPane ? DOCK_SHEET_MAX_WIDTH : PHONE_MAX_WIDTH}px)`
    );
    const [matsRowCollapsed, setMatsRowCollapsed] = useState(false);
    const [matsFloatCollapsed, setMatsFloatCollapsed] = useState(true);
    const matsBarCollapsed = matsFloat ? matsFloatCollapsed : matsRowCollapsed;
    const setMatsBarCollapsed = matsFloat ? setMatsFloatCollapsed : setMatsRowCollapsed;
    const builderDefaultModelByHarness = useMemo(
      () => resolveBuilderDefaultModels(modelCatalog),
      [modelCatalog]
    );
    const builderModelPresets = useMemo(
      () => resolveBuilderModelPresets(modelCatalog),
      [modelCatalog]
    );
    const llmBuildingModelPresets = useMemo(
      () => resolveLlmBuildingModelPresets(modelCatalog),
      [modelCatalog]
    );
    const containerRef = useRef<HTMLDivElement | null>(null);
    const canvasRef = useRef<HTMLCanvasElement | null>(null);
    const viewportSizeRef = useRef<{ width: number; height: number }>({ width: 0, height: 0 });
    const requestRenderRef = useRef<() => void>(() => {});
    const activePointersRef = useRef<Map<number, { x: number; y: number }>>(new Map());
    const pinchRef = useRef<{
      startDist: number;
      startZoom: number;
      startMidX: number;
      startMidY: number;
      startPanX: number;
      startPanY: number;
    } | null>(null);

    type SceneRenderCache = {
      scene: RenderScene;
      connectors: Extract<RenderPrimitive, { kind: "connector" }>[];
      contextWires: Extract<RenderPrimitive, { kind: "context_wire" }>[];
      externalCables: Extract<RenderPrimitive, { kind: "external_cable" }>[];
      beltRuns: Extract<RenderPrimitive, { kind: "belt_run" }>[];
      conveyorParcels: Extract<RenderPrimitive, { kind: "conveyor_parcel" }>[];
      captions: Extract<RenderPrimitive, { kind: "floor_caption" }>[];
      modelTags: Extract<RenderPrimitive, { kind: "model_tag" }>[];
      actionChips: Extract<RenderPrimitive, { kind: "iso_action_chip" }>[];
      badges: Extract<RenderPrimitive, { kind: "iso_badge" }>[];
      fileEditBeams: Extract<RenderPrimitive, { kind: "file_edit_beam" }>[];
      byNode: Map<string, RenderPrimitive[]>;
      nodeMap: Map<string, DraggableNodeInfo>;
      sortedNodes: DraggableNodeInfo[];
      knownAgentFocusIds: string[];
      hasAnimatedPrimitives: boolean;
    };
    const sceneCacheRef = useRef<SceneRenderCache | null>(null);
    type StaticLayerCache = {
      canvas: HTMLCanvasElement;
      scene: RenderScene;
      targetW: number;
      targetH: number;
      dpr: number;
      panX: number;
      panY: number;
      zoom: number;
      hoveredId: string | null;
      activeRouteId: string | null;
      traceHighlight: IsoTraceHighlight | null;
      hitRegions: HitRegion[];
    };
    const staticLayerRef = useRef<StaticLayerCache | null>(null);
    const beamLaunchAtRef = useRef<Map<string, number>>(new Map());
    const courierLaunchAtRef = useRef<Map<string, number>>(new Map());
    const fsEditPulseAtRef = useRef<Map<string, { seq: number; at: number }>>(new Map());
    const conveyorMotionRef = useRef<ConveyorMotionMode>(conveyorMotion);
    conveyorMotionRef.current = conveyorMotion;
    const showcaseConveyorRef = useRef<ShowcaseConveyorState | null>(null);
    const parcelLaunchAtRef = useRef<Map<string, number>>(new Map());
    const parcelConsumedAtRef = useRef<Map<string, number>>(new Map());
    const initialParcelHydratedRef = useRef(false);

    const sceneRef = useRef<RenderScene | null>(scene);
    sceneRef.current = scene;

    const selectedRouteIdRef = useRef<string | null>(selectedRouteId);
    selectedRouteIdRef.current = selectedRouteId;

    const previewRouteIdRef = useRef<string | null>(previewRouteId);
    previewRouteIdRef.current = previewRouteId;

    const highlightedContextIdRef = useRef<string | null>(highlightedContextId);
    highlightedContextIdRef.current = highlightedContextId;

    const traceHighlightRef = useRef<IsoTraceHighlight | null>(traceHighlight);
    traceHighlightRef.current = traceHighlight;

    const hoveredRouteIdRef = useRef<string | null>(null);
    const hoveredContextIdRef = useRef<string | null>(null);
    const hoveredNodeIdRef = useRef<string | null>(null);
    const routeLaunchAtRef = useRef<Map<string, number>>(new Map());
    const lastReplayRef = useRef<number>(replayNonce);

    useEffect(() => {
      if (replayNonce !== lastReplayRef.current) {
        lastReplayRef.current = replayNonce;
        if (selectedRouteId) {
          const nowTs = performance.now();
          routeLaunchAtRef.current.set(selectedRouteId, nowTs);
          const scNow = sceneRef.current;
          if (scNow) {
            for (const prim of scNow.primitives) {
              if (prim.kind === "conveyor_parcel" && prim.route_id === selectedRouteId) {
                parcelLaunchAtRef.current.set(prim.id, nowTs);
              }
            }
          }
        }
      }
      requestRenderRef.current();
    }, [replayNonce, selectedRouteId, previewRouteId, highlightedContextId, traceHighlight, scene, conveyorMotion]);

    useEffect(() => {
      if (selectedRouteId) {
        setPinned(null);
        setPinnedNodeId(null);
        setPinnedPrimId(null);
        setPinnedModelTargetId(null);
      }
    }, [selectedRouteId]);

    useEffect(() => {
      setPinned(null);
      setPinnedNodeId(null);
      setPinnedPrimId(null);
      setPinnedModelTargetId(null);
      setHovered(null);
    }, [profileResetKey]);

    // Preload the Anvil Packet Courier Bot 8-dir sprite atlas once and redraw when ready.
    useEffect(() => {
      let alive = true;
      loadCourierAtlas()
        .then(() => {
          if (alive) requestRenderRef.current();
        })
        .catch(() => {
          // Graceful fallback if atlas image is unavailable in a minimal test environment.
        });
      return () => {
        alive = false;
      };
    }, []);

    const cameraRef = useRef({ panX: 0, panY: 0, zoom: 1.15 });
    const [zoomPct, setZoomPct] = useState(115);

    const hitRegionsRef = useRef<HitRegion[]>([]);
    const firstSeenRef = useRef<Map<string, number>>(new Map());
    const dragRef = useRef<DragState | null>(null);
    const spaceHeldRef = useRef(false);
    const initialFittedRef = useRef(false);

    const hoveredIdRef = useRef<string | null>(null);
    const hoverCardEnteredRef = useRef(false);
    const footerControlsRef = useRef<HTMLDivElement | null>(null);
    const hoverCloseTimerRef = useRef<number | null>(null);
    const [hovered, setHovered] = useState<{
      id: string;
      info: InspectInfo;
      clientX: number;
      clientY: number;
      anchorX?: number;
      anchorY?: number;
      fsMeta?: {
        projectId: string;
        workerId?: string;
        path: string;
        worktreePath?: string;
        isDir: boolean;
        folded: boolean;
      };
      wtMeta?: WorktreeHoverMeta;
    } | null>(null);
    const hoveredRef = useRef(hovered);
    hoveredRef.current = hovered;
    const [pinned, setPinned] = useState<InspectInfo | null>(null);
    const [pinnedNodeId, setPinnedNodeId] = useState<string | null>(null);
    const pinnedNodeIdRef = useRef<string | null>(null);
    pinnedNodeIdRef.current = pinnedNodeId;
    const [pinnedPrimId, setPinnedPrimId] = useState<string | null>(null);
    const pinnedPrimIdRef = useRef<string | null>(null);
    pinnedPrimIdRef.current = pinnedPrimId;
    useEffect(() => {
      requestRenderRef.current();
    }, [pinnedNodeId, pinnedPrimId]);
    const [pinnedModelTargetId, setPinnedModelTargetId] = useState<string | null>(null);
    const [pinnedContextReport, setPinnedContextReport] =
      useState<ContextCompositionReportDto | null>(null);
    const [pinnedContextLoading, setPinnedContextLoading] = useState(false);
    const [hoveredContextPiece, setHoveredContextPiece] =
      useState<ContextSelectionItemDto | null>(null);
    const [lockedContextPiece, setLockedContextPiece] =
      useState<ContextSelectionItemDto | null>(null);
    const [copiedContextPieceId, setCopiedContextPieceId] = useState<string | null>(null);
    const activeContextPiece = hoveredContextPiece ?? lockedContextPiece;
    const activeContextPieceRef = useRef<ContextSelectionItemDto | null>(null);
    activeContextPieceRef.current = activeContextPiece;
    useEffect(() => {
      requestRenderRef.current();
    }, [activeContextPiece]);

    const pinnedContextQuery = useMemo(
      () => resolveIsoBuildingContextQuery(pinnedNodeId, pinnedPrimId, scene),
      [pinnedNodeId, pinnedPrimId, scene]
    );

    useEffect(() => {
      setHoveredContextPiece(null);
      setLockedContextPiece(null);
      if (!pinnedContextQuery) {
        setPinnedContextReport(null);
        setPinnedContextLoading(false);
        return;
      }
      let cancelled = false;
      setPinnedContextLoading(true);
      bridgeApi
        .inspectContextComposition({
          project_id: pinnedContextQuery.project_id,
          target_role: pinnedContextQuery.target_role,
          harness: pinnedContextQuery.harness,
        })
        .then((res) => {
          if (!cancelled) {
            setPinnedContextReport(res.report);
          }
        })
        .catch(() => {
          if (!cancelled) {
            setPinnedContextReport(null);
          }
        })
        .finally(() => {
          if (!cancelled) {
            setPinnedContextLoading(false);
          }
        });
      return () => {
        cancelled = true;
      };
    }, [
      pinnedContextQuery?.project_id,
      pinnedContextQuery?.target_role,
      pinnedContextQuery?.harness,
    ]);

    const pinnedContextPieces = useMemo(
      () => (pinnedContextReport ? flattenContextPieces(pinnedContextReport) : []),
      [pinnedContextReport]
    );
    const [draftHarness, setDraftHarness] = useState<string>("pi");
    const [draftModel, setDraftModel] = useState<string>("");
    const [savingBuildingModel, setSavingBuildingModel] = useState<boolean>(false);
    const [cursorStyle, setCursorStyle] = useState<string>("grab");

    const buildingModelIndex = useMemo(() => {
      const byPrim = new Map<string, BuildingModelTarget>();
      const byId = new Map<string, BuildingModelTarget>();
      for (const bm of scene?.building_models ?? []) {
        byId.set(bm.id, bm);
        for (const pid of bm.linked_prim_ids ?? []) {
          byPrim.set(pid, bm);
        }
      }
      return { byPrim, byId };
    }, [scene?.building_models]);

    const buildingModelIndexRef = useRef(buildingModelIndex);
    buildingModelIndexRef.current = buildingModelIndex;

    const activeBuildingModelTarget = pinnedModelTargetId
      ? buildingModelIndex.byId.get(pinnedModelTargetId) ?? null
      : null;

    useEffect(() => {
      if (!activeBuildingModelTarget) return;
      if (activeBuildingModelTarget.kind === "builder") {
        setDraftHarness(activeBuildingModelTarget.harness ?? "pi");
      }
      setDraftModel(
        activeBuildingModelTarget.current_model === "unknown"
          ? ""
          : activeBuildingModelTarget.current_model
      );
    }, [
      activeBuildingModelTarget?.id,
      activeBuildingModelTarget?.harness,
      activeBuildingModelTarget?.current_model,
    ]);

    const projectSlotToIdMap = useMemo(() => {
      const m = new Map<string, string>();
      if (!scene) return m;
      for (const prim of scene.primitives) {
        if (prim.kind === "box" && prim.node_id.startsWith("project:")) {
          if (prim.id.startsWith("pbadge_")) {
            m.set(prim.node_id, prim.id.slice("pbadge_".length));
          } else if (prim.id.startsWith("pprop_git_") && !m.has(prim.node_id)) {
            m.set(prim.node_id, prim.id.slice("pprop_git_".length));
          }
        }
      }
      return m;
    }, [scene]);
    const projectSlotToIdRef = useRef(projectSlotToIdMap);
    projectSlotToIdRef.current = projectSlotToIdMap;

    const pinHitInspect = useCallback(
      (hit: HitRegion | null) => {
        if (!hit?.inspect) {
          setPinned(null);
          setPinnedNodeId(null);
          setPinnedPrimId(null);
          setPinnedModelTargetId(null);
          return;
        }
        setPinned(hit.inspect);
        setPinnedNodeId(hit.nodeId || null);
        setPinnedPrimId(hit.id || null);
        const bm = buildingModelIndexRef.current.byPrim.get(hit.id) ?? null;
        setPinnedModelTargetId(bm ? bm.id : null);
        if (onInspectBuilding) {
          const explicitBuilding = hit.inspect.fields?.find(
            ([k]) => k === "Debug Building"
          )?.[1];
          let resolvedTarget = explicitBuilding || hit.nodeId;
          if (!explicitBuilding && resolvedTarget && resolvedTarget.startsWith("project:")) {
            const realPid = projectSlotToIdRef.current.get(resolvedTarget);
            if (realPid) resolvedTarget = `project:${realPid}`;
          }
          if (resolvedTarget) {
            onInspectBuilding(resolvedTarget, hit.id, hit.inspect);
          }
        }
      },
      [onInspectBuilding]
    );

    const submitBuildingModelUpdate = useCallback(
      async (target: BuildingModelTarget, nextModel: string | null, nextHarness?: string) => {
        if (!onUpdateBuildingModel || !canEditBuildingModels) return;
        setSavingBuildingModel(true);
        try {
          await onUpdateBuildingModel({
            target,
            model: nextModel,
            harness: nextHarness,
          });
        } finally {
          setSavingBuildingModel(false);
        }
      },
      [onUpdateBuildingModel, canEditBuildingModels]
    );

    const cancelHoverClose = useCallback(() => {
      if (hoverCloseTimerRef.current !== null) {
        window.clearTimeout(hoverCloseTimerRef.current);
        hoverCloseTimerRef.current = null;
      }
    }, []);

    const scheduleHoverClose = useCallback(
      (delayMs = 260) => {
        cancelHoverClose();
        hoverCloseTimerRef.current = window.setTimeout(() => {
          hoverCloseTimerRef.current = null;
          if (!hoverCardEnteredRef.current) {
            setHovered(null);
          }
        }, delayMs);
      },
      [cancelHoverClose]
    );

    useEffect(() => {
      return () => cancelHoverClose();
    }, [cancelHoverClose]);

    const clearHover = useCallback(() => {
      const wasLit =
        hoveredIdRef.current ||
        hoveredRouteIdRef.current ||
        hoveredContextIdRef.current ||
        hoveredNodeIdRef.current;
      hoveredIdRef.current = null;
      hoveredRouteIdRef.current = null;
      hoveredContextIdRef.current = null;
      hoveredNodeIdRef.current = null;
      hoverCardEnteredRef.current = false;
      cancelHoverClose();
      setHovered(null);
      if (wasLit) requestRenderRef.current();
    }, [cancelHoverClose]);

    const computeFitCamera = useCallback((): IsoCamera | null => {
      const el = containerRef.current;
      const sc = sceneRef.current;
      if (!el || !sc || sc.nodes.length === 0) return null;

      const rect = el.getBoundingClientRect();
      let minX = Infinity;
      let maxX = -Infinity;
      let minY = Infinity;
      let maxY = -Infinity;

      for (const n of sc.nodes) {
        const b = n.bounds ?? {
          min_x: n.anchor.x,
          min_y: n.anchor.y,
          min_z: 0,
          max_x: n.anchor.x + n.width,
          max_y: n.anchor.y + n.depth,
          max_z: 9,
        };
        const corners = [
          isoToWorld(b.min_x, b.min_y, 0),
          isoToWorld(b.max_x, b.min_y, 0),
          isoToWorld(b.max_x, b.max_y, 0),
          isoToWorld(b.min_x, b.max_y, 0),
          isoToWorld(b.min_x, b.min_y, Math.max(9, b.max_z)),
        ];
        for (const c of corners) {
          minX = Math.min(minX, c.x);
          maxX = Math.max(maxX, c.x);
          minY = Math.min(minY, c.y);
          maxY = Math.max(maxY, c.y);
        }
      }

      const sidePad = 64;
      const topPad = 60;
      const bottomPad = 104;
      const worldW = Math.max(200, maxX - minX);
      const worldH = Math.max(200, maxY - minY);
      const availW = Math.max(200, rect.width - sidePad * 2);
      const availH = Math.max(200, rect.height - topPad - bottomPad);
      const scaleX = availW / worldW;
      const scaleY = availH / worldH;
      const zoom = Math.max(0.12, Math.min(1.65, Math.min(scaleX, scaleY)));
      const cx = (minX + maxX) * 0.5;
      const cy = (minY + maxY) * 0.5;

      return {
        zoom,
        panX: rect.width * 0.5 - cx * zoom,
        panY: topPad + availH * 0.5 - cy * zoom,
      };
    }, []);

    // Comfortable initial camera on load: fits small factories outright, and for large growing
    // multi-project campuses opens at a crisp, readable working zoom centered on the core hub +
    // front project boulevard so the user can pan naturally (while `Fit` always shows 100%).
    const computeInitialCamera = useCallback((): IsoCamera | null => {
      const fit = computeFitCamera();
      if (!fit || fit.zoom >= 0.48) return fit;
      const el = containerRef.current;
      const sc = sceneRef.current;
      if (!el || !sc) return fit;

      const anchorIds = new Set(["belt", "router_splitter", "global", "scheduler", "project:0"]);
      const hubNodes = sc.nodes.filter((n) => anchorIds.has(n.node_id));
      if (hubNodes.length === 0) return fit;

      const rect = el.getBoundingClientRect();
      let minX = Infinity;
      let maxX = -Infinity;
      let minY = Infinity;
      let maxY = -Infinity;
      for (const n of hubNodes) {
        const b = n.bounds ?? {
          min_x: n.anchor.x,
          min_y: n.anchor.y,
          min_z: 0,
          max_x: n.anchor.x + n.width,
          max_y: n.anchor.y + n.depth,
          max_z: 9,
        };
        for (const c of [
          isoToWorld(b.min_x, b.min_y, 0),
          isoToWorld(b.max_x, b.min_y, 0),
          isoToWorld(b.max_x, b.max_y, 0),
          isoToWorld(b.min_x, b.max_y, 0),
        ]) {
          minX = Math.min(minX, c.x);
          maxX = Math.max(maxX, c.x);
          minY = Math.min(minY, c.y);
          maxY = Math.max(maxY, c.y);
        }
      }
      const pad = 72;
      const hubZoom = Math.min(
        (rect.width - pad * 2) / Math.max(200, maxX - minX),
        (rect.height - pad * 2 - 48) / Math.max(200, maxY - minY)
      );
      const zoom = Math.max(0.46, Math.min(0.68, hubZoom));
      const cx = (minX + maxX) * 0.5;
      const cy = (minY + maxY) * 0.5;
      return {
        zoom,
        panX: rect.width * 0.5 - cx * zoom,
        panY: rect.height * 0.46 - cy * zoom,
      };
    }, [computeFitCamera]);

    const setCamera = useCallback((cam: IsoCamera) => {
      cameraRef.current = { panX: cam.panX, panY: cam.panY, zoom: cam.zoom };
      const pct = Math.round(cam.zoom * 100);
      setZoomPct((prev) => (prev === pct ? prev : pct));
      requestRenderRef.current();
    }, []);

    const fitView = useCallback(() => {
      const cam = computeFitCamera();
      if (cam) setCamera(cam);
    }, [computeFitCamera, setCamera]);

    const computeNodeCamera = useCallback(
      (nodeId: string, zoom: number, fx = 0.5, fy = 0.44): IsoCamera | null => {
        const el = containerRef.current;
        const sc = sceneRef.current;
        if (!el || !sc) return null;
        const target = findSceneNode(sc.nodes, nodeId);
        if (!target) return null;
        const rect = el.getBoundingClientRect();
        const center = isoToWorld(
          target.anchor.x + target.width * 0.5,
          target.anchor.y + target.depth * 0.5,
          1.5
        );
        return {
          zoom,
          panX: rect.width * fx - center.x * zoom,
          panY: rect.height * fy - center.y * zoom,
        };
      },
      []
    );

    const getNodeScreenRect = useCallback((nodeId: string): IsoScreenRect | null => {
      const sc = sceneRef.current;
      if (!sc) return null;
      const n = findSceneNode(sc.nodes, nodeId);
      if (!n) return null;
      const cam = cameraRef.current;
      const corners = [
        isoToWorld(n.anchor.x, n.anchor.y, 0),
        isoToWorld(n.anchor.x + n.width, n.anchor.y, 0),
        isoToWorld(n.anchor.x + n.width, n.anchor.y + n.depth, 0),
        isoToWorld(n.anchor.x, n.anchor.y + n.depth, 0),
        isoToWorld(n.anchor.x + n.width * 0.5, n.anchor.y + n.depth * 0.5, 4),
      ];
      let minX = Infinity;
      let maxX = -Infinity;
      let minY = Infinity;
      let maxY = -Infinity;
      for (const c of corners) {
        const sx = c.x * cam.zoom + cam.panX;
        const sy = c.y * cam.zoom + cam.panY;
        minX = Math.min(minX, sx);
        maxX = Math.max(maxX, sx);
        minY = Math.min(minY, sy);
        maxY = Math.max(maxY, sy);
      }
      return { x: minX, y: minY, width: maxX - minX, height: maxY - minY };
    }, []);

    const getFsNodeScreenPoint = useCallback((projectId: string, path: string) => {
      const sc = sceneRef.current;
      if (!sc) return null;
      const prim = sc.primitives.find(
        (p) => p.kind === "fs_node" && p.project_id === projectId && p.path === path
      );
      if (!prim || prim.kind !== "fs_node") return null;
      const cam = cameraRef.current;
      const top = isoToWorld(prim.x + prim.w * 0.5, prim.y + prim.d * 0.5, prim.z + prim.h);
      return { x: top.x * cam.zoom + cam.panX, y: top.y * cam.zoom + cam.panY };
    }, []);

    const zoomBy = useCallback((factor: number) => {
      const el = containerRef.current;
      if (!el) return;
      const rect = el.getBoundingClientRect();
      const cx = rect.width * 0.5;
      const cy = rect.height * 0.5;
      const cam = cameraRef.current;
      const nextZoom = Math.max(0.12, Math.min(2.4, cam.zoom * factor));
      const worldX = (cx - cam.panX) / cam.zoom;
      const worldY = (cy - cam.panY) / cam.zoom;
      cameraRef.current = {
        zoom: nextZoom,
        panX: cx - worldX * nextZoom,
        panY: cy - worldY * nextZoom,
      };
      setZoomPct(Math.round(nextZoom * 100));
      requestRenderRef.current();
    }, []);

    const focusNode = useCallback((nodeId: string) => {
      const el = containerRef.current;
      const sc = sceneRef.current;
      if (!el || !sc) return;
      const target = findSceneNode(sc.nodes, nodeId);
      if (!target) return;
      const rect = el.getBoundingClientRect();
      const center = isoToWorld(
        target.anchor.x + target.width * 0.5,
        target.anchor.y + target.depth * 0.5,
        1.5
      );
      const nextZoom = Math.max(cameraRef.current.zoom, 0.92);
      cameraRef.current = {
        zoom: nextZoom,
        panX: rect.width * 0.5 - center.x * nextZoom,
        panY: rect.height * 0.44 - center.y * nextZoom,
      };
      setZoomPct(Math.round(nextZoom * 100));
      requestRenderRef.current();
    }, []);

    useImperativeHandle(
      ref,
      () => ({
        fitView,
        zoomBy,
        focusNode,
        getCamera: () => ({ ...cameraRef.current }),
        setCamera,
        computeFitCamera,
        computeNodeCamera,
        getNodeScreenRect,
        getFsNodeScreenPoint,
        listNodeIds: () => sceneRef.current?.nodes.map((n) => n.node_id) ?? [],
        setShowcaseConveyor: (state: ShowcaseConveyorState | null) => {
          showcaseConveyorRef.current = state;
          requestRenderRef.current();
        },
      }),
      [
        fitView,
        zoomBy,
        focusNode,
        setCamera,
        computeFitCamera,
        computeNodeCamera,
        getNodeScreenRect,
        getFsNodeScreenPoint,
      ]
    );

    // Frame once initial scene arrives (fits small factories; opens growing campuses at working zoom)
    useEffect(() => {
      if (scene && scene.nodes.length > 0 && !initialFittedRef.current) {
        initialFittedRef.current = true;
        window.requestAnimationFrame(() => {
          const cam = computeInitialCamera();
          if (cam) setCamera(cam);
        });
      }
    }, [scene, computeInitialCamera, setCamera]);

    // Track Spacebar for pan override & Escape to unpin inspector
    useEffect(() => {
      const onKeyDown = (e: KeyboardEvent) => {
        if (e.code === "Space" && document.activeElement?.tagName !== "INPUT") {
          spaceHeldRef.current = true;
        }
        if (e.code === "Escape") {
          setPinned(null);
          setPinnedNodeId(null);
          setPinnedPrimId(null);
          setPinnedModelTargetId(null);
        }
      };
      const onKeyUp = (e: KeyboardEvent) => {
        if (e.code === "Space") spaceHeldRef.current = false;
      };
      window.addEventListener("keydown", onKeyDown);
      window.addEventListener("keyup", onKeyUp);
      return () => {
        window.removeEventListener("keydown", onKeyDown);
        window.removeEventListener("keyup", onKeyUp);
      };
    }, []);

    // Demand-driven HiDPI Canvas2D render loop:
    // - Caches container size via ResizeObserver (zero per-frame layout reflow!)
    // - Pre-buckets & sorts scene primitives once per scene change
    // - Runs smoothly at 60fps during drag/pan/zoom, ~30fps during live pulses/arcs, and 0% CPU when idle!
    useEffect(() => {
      let rafId = 0;
      let lastDrawAt = 0;
      let forceImmediate = true;

      const scheduleDraw = (immediate = false) => {
        if (immediate) forceImmediate = true;
        if (rafId !== 0) return;
        rafId = window.requestAnimationFrame(draw);
      };

      requestRenderRef.current = () => scheduleDraw(true);

      const containerEl = containerRef.current;
      let ro: ResizeObserver | null = null;
      if (containerEl) {
        const initialRect = containerEl.getBoundingClientRect();
        viewportSizeRef.current = { width: initialRect.width, height: initialRect.height };
        ro = new ResizeObserver((entries) => {
          const entry = entries[0];
          if (!entry) return;
          viewportSizeRef.current = {
            width: entry.contentRect.width,
            height: entry.contentRect.height,
          };
          scheduleDraw(true);
        });
        ro.observe(containerEl);
      }

      let lastThrottleMs = 32;

      const draw = (now: number) => {
        rafId = 0;

        // Throttle ambient idle animations when not dragging or explicitly invalidated
        const isDraggingNow = dragRef.current !== null;
        if (!forceImmediate && !isDraggingNow && now - lastDrawAt < lastThrottleMs) {
          scheduleDraw(false);
          return;
        }
        forceImmediate = false;
        lastDrawAt = now;

        const canvas = canvasRef.current;
        const container = containerRef.current;
        if (!canvas || !container) return;

        let W = viewportSizeRef.current.width;
        let H = viewportSizeRef.current.height;
        if (W <= 0 || H <= 0) {
          const rect = container.getBoundingClientRect();
          W = rect.width;
          H = rect.height;
          viewportSizeRef.current = { width: W, height: H };
        }
        const dpr = Math.min(window.devicePixelRatio || 1, 2);
        const targetW = Math.max(1, Math.floor(W * dpr));
        const targetH = Math.max(1, Math.floor(H * dpr));
        if (canvas.width !== targetW || canvas.height !== targetH) {
          canvas.width = targetW;
          canvas.height = targetH;
        }

        const ctx = canvas.getContext("2d");
        if (!ctx) return;

        const sc = sceneRef.current;
        if (!sc) {
          ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
          ctx.fillStyle = "#fafaf9";
          ctx.fillRect(0, 0, W, H);
          return;
        }

        const cam = cameraRef.current;
        const toScreen = (ix: number, iy: number, iz: number): Pt => {
          const w = isoToWorld(ix, iy, iz);
          return {
            x: w.x * cam.zoom + cam.panX,
            y: w.y * cam.zoom + cam.panY,
          };
        };

        // Pre-bucket & sort scene primitives once whenever `sc` reference changes (zero per-frame Map churn!)
        let cache = sceneCacheRef.current;
        if (!cache || cache.scene !== sc) {
          const connectors: Extract<RenderPrimitive, { kind: "connector" }>[] = [];
          const contextWires: Extract<RenderPrimitive, { kind: "context_wire" }>[] = [];
          const externalCables: Extract<RenderPrimitive, { kind: "external_cable" }>[] = [];
          const beltRuns: Extract<RenderPrimitive, { kind: "belt_run" }>[] = [];
          const conveyorParcels: Extract<RenderPrimitive, { kind: "conveyor_parcel" }>[] = [];
          const captions: Extract<RenderPrimitive, { kind: "floor_caption" }>[] = [];
          const modelTags: Extract<RenderPrimitive, { kind: "model_tag" }>[] = [];
          const actionChips: Extract<RenderPrimitive, { kind: "iso_action_chip" }>[] = [];
          const badges: Extract<RenderPrimitive, { kind: "iso_badge" }>[] = [];
          const fileEditBeams: Extract<RenderPrimitive, { kind: "file_edit_beam" }>[] = [];
          const byNode = new Map<string, RenderPrimitive[]>();
          const agentFocusSet = new Set<string>();
          let hasAnimatedPrimitives = false;

          for (const prim of sc.primitives) {
            if (prim.kind === "connector") {
              if (prim.animated && (prim.visibility ?? "always") !== "hover") {
                hasAnimatedPrimitives = true;
              }
              if (prim.focus_id) {
                for (const tok of prim.focus_id.split("|")) {
                  if (tok.startsWith("agent:")) {
                    agentFocusSet.add(tok.slice("agent:".length));
                  }
                }
              }
              connectors.push(prim);
            } else if (prim.kind === "context_wire") {
              contextWires.push(prim);
            } else if (prim.kind === "external_cable") {
              if (prim.flow !== "idle") hasAnimatedPrimitives = true;
              externalCables.push(prim);
            } else if (prim.kind === "belt_run") {
              if (prim.active_flow) hasAnimatedPrimitives = true;
              beltRuns.push(prim);
            } else if (prim.kind === "conveyor_parcel") {
              conveyorParcels.push(prim);
            } else if (prim.kind === "floor_caption") {
              captions.push(prim);
            } else if (prim.kind === "model_tag") {
              if (prim.status === "calling") hasAnimatedPrimitives = true;
              modelTags.push(prim);
            } else if (prim.kind === "iso_action_chip") {
              actionChips.push(prim);
            } else if (prim.kind === "iso_badge") {
              if (prim.pulse) hasAnimatedPrimitives = true;
              badges.push(prim);
            } else if (prim.kind === "file_edit_beam") {
              fileEditBeams.push(prim);
            } else {
              if (
                (prim.kind === "box" && prim.anim === "pulse_active") ||
                (prim.kind === "roadside_banner" && prim.anim === "pulse_active") ||
                (prim.kind === "belt" && prim.active_flow) ||
                (prim.kind === "timer_dial" && prim.is_open)
              ) {
                hasAnimatedPrimitives = true;
              }
              const list = byNode.get(prim.node_id) ?? [];
              list.push(prim);
              byNode.set(prim.node_id, list);
            }
          }
          const nodeMap = new Map<string, DraggableNodeInfo>();
          for (const n of sc.nodes) {
            nodeMap.set(n.node_id, n);
          }
          const sortedNodes = [...sc.nodes].sort(
            (a, b) => a.anchor.x + a.anchor.y - (b.anchor.x + b.anchor.y)
          );
          const knownAgentFocusIds = Array.from(agentFocusSet).sort((a, b) => b.length - a.length);
          cache = {
            scene: sc,
            connectors,
            contextWires,
            externalCables,
            beltRuns,
            conveyorParcels,
            captions,
            modelTags,
            actionChips,
            badges,
            fileEditBeams,
            byNode,
            nodeMap,
            sortedNodes,
            knownAgentFocusIds,
            hasAnimatedPrimitives,
          };
          sceneCacheRef.current = cache;
        }

        const routes: RouteDecisionViz[] = sc.routes ?? [];
        const visibleRoutes = routes.slice(-12);
        const primToRoute = new Map<string, string>();
        let anyRouteTraveling = false;
        for (const r of visibleRoutes) {
          if (!routeLaunchAtRef.current.has(r.id)) {
            routeLaunchAtRef.current.set(r.id, now);
          }
          if (now - (routeLaunchAtRef.current.get(r.id) ?? now) < 1500) {
            anyRouteTraveling = true;
          }
          for (const pid of r.linked_prim_ids ?? []) {
            primToRoute.set(pid, r.id);
          }
        }
        const activeRouteId =
          previewRouteIdRef.current ??
          hoveredRouteIdRef.current ??
          selectedRouteIdRef.current;
        const activeRoute = activeRouteId
          ? visibleRoutes.find((r) => r.id === activeRouteId) ?? null
          : null;

        const activeTrace = traceHighlightRef.current;
        const traceNodeSet = activeTrace ? new Set(activeTrace.nodeIds) : null;
        const traceRouteSet = activeTrace ? new Set(activeTrace.routeIds) : null;
        const traceBeltSet = activeTrace ? new Set(activeTrace.beltKeys) : null;
        const traceProjectSet = activeTrace ? new Set(activeTrace.projectIds) : null;
        const traceFilePaths = activeTrace?.filePaths ?? [];
        const slotMap = projectSlotToIdRef.current;

        const isTraceFileHighlighted = (projectId: string, relPath: string): boolean => {
          if (!activeTrace || traceFilePaths.length === 0) return false;
          if (traceProjectSet && traceProjectSet.size > 0 && !traceProjectSet.has(projectId)) {
            return false;
          }
          const norm = relPath.replace(/^\/+/, "");
          return traceFilePaths.some((fp) => {
            const clean = fp.replace(/^\/+/, "");
            return clean === norm || clean.endsWith(`/${norm}`) || norm.endsWith(`/${clean}`);
          });
        };

        const isTraceNodeHighlighted = (nodeId: string): boolean => {
          if (!activeTrace || !traceNodeSet) return true;
          if (!nodeId) return false;
          if (traceNodeSet.has(nodeId)) return true;
          if (nodeId.startsWith("proj:")) {
            const pid = nodeId.slice("proj:".length);
            if (traceProjectSet?.has(pid) || traceNodeSet.has(`project:${pid}`)) return true;
          }
          if (nodeId.startsWith("project:")) {
            const rest = nodeId.slice("project:".length);
            if (traceProjectSet?.has(rest) || traceNodeSet.has(`project:${rest}`)) return true;
            const mappedPid = slotMap.get(nodeId);
            if (mappedPid && (traceProjectSet?.has(mappedPid) || traceNodeSet.has(`project:${mappedPid}`))) {
              return true;
            }
          }
          if (nodeId.startsWith("fs:")) {
            const pid = nodeId.slice("fs:".length).split("@")[0];
            if (traceProjectSet?.has(pid) || traceNodeSet.has(`project:${pid}`)) return true;
          }
          return false;
        };

        const isTraceBeltHighlighted = (routeKey: string): boolean => {
          if (!activeTrace || !traceBeltSet) return true;
          if (traceBeltSet.has(routeKey)) return true;
          if (routeKey.startsWith("project:")) {
            const rest = routeKey.slice("project:".length);
            if (traceProjectSet?.has(rest)) return true;
            const mappedPid = slotMap.get(routeKey);
            if (mappedPid && (traceProjectSet?.has(mappedPid) || traceBeltSet.has(`project:${mappedPid}`))) {
              return true;
            }
          }
          return false;
        };

        const isTraceRouteHighlighted = (route: RouteDecisionViz): boolean => {
          if (!activeTrace || !traceRouteSet) return true;
          if (traceRouteSet.has(route.id)) return true;
          if (isTraceNodeHighlighted(route.target_node_id)) return true;
          return false;
        };

        const drawTraceHalo = (
          hctx: CanvasRenderingContext2D,
          node: DraggableNodeInfo,
          ox: number,
          oy: number
        ) => {
          const pulse = 0.5 + 0.5 * Math.sin(now * 0.0055);
          const pad = 0.55 + pulse * 0.28;
          const h0 = toScreen(node.anchor.x + ox - pad, node.anchor.y + oy - pad, 0.07);
          const h1 = toScreen(node.anchor.x + ox + node.width + pad, node.anchor.y + oy - pad, 0.07);
          const h2 = toScreen(
            node.anchor.x + ox + node.width + pad,
            node.anchor.y + oy + node.depth + pad,
            0.07
          );
          const h3 = toScreen(
            node.anchor.x + ox - pad,
            node.anchor.y + oy + node.depth + pad,
            0.07
          );
          hctx.save();
          hctx.beginPath();
          hctx.moveTo(h0.x, h0.y);
          hctx.lineTo(h1.x, h1.y);
          hctx.lineTo(h2.x, h2.y);
          hctx.lineTo(h3.x, h3.y);
          hctx.closePath();
          hctx.globalAlpha = 0.12 + pulse * 0.1;
          hctx.fillStyle = "#f59e0b";
          hctx.fill();
          hctx.globalAlpha = 0.78 + pulse * 0.22;
          hctx.strokeStyle = "#d97706";
          hctx.lineWidth = 2.4;
          hctx.stroke();
          hctx.restore();
        };

        const {
          connectors,
          contextWires,
          externalCables,
          beltRuns,
          conveyorParcels,
          captions,
          modelTags,
          actionChips,
          badges,
          fileEditBeams,
          byNode,
          nodeMap,
        } = cache;

        // Evaluate physical conveyor parcels (pure Showcase script time OR snappy non-blocking Live clock)
        const showcaseState = showcaseConveyorRef.current;
        const motionMode = conveyorMotionRef.current;
        const phaseClockMs = showcaseState ? showcaseState.t * 1000 : now;

        const currentParcelIds = new Set<string>();
        for (const p of conveyorParcels) currentParcelIds.add(p.id);
        if (conveyorParcels.length === 0) {
          parcelLaunchAtRef.current.clear();
          parcelConsumedAtRef.current.clear();
          initialParcelHydratedRef.current = false;
        } else {
          for (const id of Array.from(parcelLaunchAtRef.current.keys())) {
            if (!currentParcelIds.has(id)) {
              parcelLaunchAtRef.current.delete(id);
            }
          }
          for (const id of Array.from(parcelConsumedAtRef.current.keys())) {
            if (!currentParcelIds.has(id)) {
              parcelConsumedAtRef.current.delete(id);
            }
          }
        }

        const isBulkHistoricalSnapshot =
          !showcaseState &&
          !initialParcelHydratedRef.current &&
          conveyorParcels.length > 6 &&
          conveyorParcels.every((p) => p.factory_claimed);

        if (conveyorParcels.length > 0) {
          initialParcelHydratedRef.current = true;
        }

        const evaluatedParcels: EvaluatedParcel[] = [];
        const activeBranchKeys = new Set<string>();
        const arrivingDockNodes = new Set<string>();
        const inTransitReceiptIds = new Set<string>();
        let anyParcelMoving = false;
        let burstInActiveByParcel = false;
        let outboundChatActiveByParcel = false;
        let trunkActiveByParcel = false;
        let activeSplitterExitId: string | null = null;
        let bestSplitterDist = Infinity;

        for (const parcel of conveyorParcels) {
          const isBurstIn = parcel.lane === "burst_in";
          const hadLaunch = parcelLaunchAtRef.current.has(parcel.id);
          let launchMs = parcelLaunchAtRef.current.get(parcel.id);
          if (launchMs === undefined) {
            if (isBulkHistoricalSnapshot || motionMode === "off" || (isBurstIn && parcel.factory_claimed)) {
              launchMs = -1e9;
            } else {
              const staggerMs = isBurstIn
                ? 0
                : parcel.batch_slot * (motionMode === "fast" ? 55 : 220);
              launchMs = now + staggerMs;
            }
            parcelLaunchAtRef.current.set(parcel.id, launchMs);
          }

          let liveConsumedMs: number | undefined;
          if (isBurstIn) {
            if (!parcel.factory_claimed) {
              parcelConsumedAtRef.current.delete(parcel.id);
            } else {
              liveConsumedMs = parcelConsumedAtRef.current.get(parcel.id);
              if (liveConsumedMs === undefined) {
                liveConsumedMs = hadLaunch && motionMode !== "off" ? now : -1e9;
                parcelConsumedAtRef.current.set(parcel.id, liveConsumedMs);
              }
            }
          }

          const ev = evaluateParcelMotion(parcel, {
            mode: motionMode,
            nowMs: now,
            liveLaunchMs: launchMs,
            liveConsumedMs,
            showcase: showcaseState,
          });
          evaluatedParcels.push(ev);

          if (ev.phase !== "entered") {
            anyParcelMoving = true;
          }
          if (ev.onBurstIn) {
            burstInActiveByParcel = true;
          }
          if (ev.onOutboundChat) {
            outboundChatActiveByParcel = true;
          }
          if (ev.onTrunk) {
            trunkActiveByParcel = true;
          }
          if (ev.onBranch) {
            if (parcel.lane === "general") activeBranchKeys.add("general");
            else if (parcel.lane === "unsure") activeBranchKeys.add("unsure");
            else if (parcel.lane === "system_ops") activeBranchKeys.add("system_ops");
            else if (parcel.lane === "fluff") activeBranchKeys.add("fluff");
            else {
              activeBranchKeys.add("project");
              activeBranchKeys.add(parcel.target_node_id);
            }
          }
          if (ev.atSplitter && ev.splitterDist < bestSplitterDist) {
            bestSplitterDist = ev.splitterDist;
            activeSplitterExitId = parcel.exit_id;
          }
          if (ev.atDock) {
            arrivingDockNodes.add(parcel.target_node_id);
          }
          if (ev.phase === "waiting" || ev.phase === "belt") {
            if (parcel.lane === "general") {
              inTransitReceiptIds.add(`lane_q_item_${parcel.burst_id}_${parcel.clause_index}`);
            } else if (parcel.lane === "unsure") {
              inTransitReceiptIds.add(`lane_unsure_item_${parcel.burst_id}_${parcel.clause_index}`);
            } else if (parcel.lane === "system_ops") {
              inTransitReceiptIds.add(`lane_ops_item_${parcel.burst_id}_${parcel.clause_index}`);
            }
          }
          if (parcel.lane === "outbound_chat" && ev.phase === "belt") {
            inTransitReceiptIds.add(`hist_msg_${parcel.route_seq}`);
          }
        }

        const visibleParcels = evaluatedParcels
          .filter((ev) => ev.phase !== "entered" && ev.opacity > 0.02)
          .sort((a, b) => a.pos.x + a.pos.y - (b.pos.x + b.pos.y));

        const activeDrag = dragRef.current?.mode === "node" ? dragRef.current : null;
        const dragIsoDelta = activeDrag
          ? worldDeltaToIso(activeDrag.worldDx, activeDrag.worldDy)
          : { x: 0, y: 0 };

        // Track primitive spawn ages & fresh FS edit pulses before deciding static-layer caching
        const seenMap = firstSeenRef.current;
        const currentIds = new Set<string>();
        let anySpringActive = false;
        for (const node of cache.sortedNodes) {
          const prims = byNode.get(node.node_id);
          if (!prims) continue;
          for (const prim of prims) {
            currentIds.add(prim.id);
            let firstSeen = seenMap.get(prim.id);
            if (firstSeen === undefined) {
              firstSeen = now;
              seenMap.set(prim.id, now);
            }
            const age = now - firstSeen;
            if (
              (prim.kind === "box" &&
                (prim.anim === "drop_in" || prim.anim === "arc_bin") &&
                age < 550) ||
              (prim.kind === "cutoff_plane" && age < 620)
            ) {
              anySpringActive = true;
            }
            if (prim.kind === "fs_node" && prim.last_edit_seq > 0) {
              const pulseKey = `${prim.project_id}:${prim.path}`;
              const prevPulse = fsEditPulseAtRef.current.get(pulseKey);
              if (!prevPulse || prevPulse.seq !== prim.last_edit_seq) {
                fsEditPulseAtRef.current.set(pulseKey, { seq: prim.last_edit_seq, at: now });
                anySpringActive = true;
              } else if (now - prevPulse.at < 2000) {
                anySpringActive = true;
              }
            }
          }
        }
        for (const id of seenMap.keys()) {
          if (!currentIds.has(id)) {
            seenMap.delete(id);
          }
        }

        const isDynamicNodePrim = (prim: RenderPrimitive): boolean =>
          (prim.kind === "box" && prim.anim === "pulse_active") ||
          (prim.kind === "roadside_banner" && prim.anim === "pulse_active") ||
          (prim.kind === "belt" && prim.active_flow) ||
          (prim.kind === "timer_dial" && prim.is_open);

        const paintBatchedGrid = (gctx: CanvasRenderingContext2D) => {
          if (!sc.show_grid) return;
          const minX = -22;
          const maxX = 96;
          const minY = -28;
          const maxY = 68;
          const step = Math.max(1, Math.round(sc.snap_step * 2));

          gctx.save();
          // 1 batched path for all minor lines + 1 batched path for all major lines (80 strokes -> 2!)
          gctx.beginPath();
          for (let gx = minX; gx <= maxX; gx += step) {
            if (gx % (step * 4) === 0) continue;
            const a = toScreen(gx, minY, 0);
            const b = toScreen(gx, maxY, 0);
            gctx.moveTo(a.x, a.y);
            gctx.lineTo(b.x, b.y);
          }
          for (let gy = minY; gy <= maxY; gy += step) {
            if (gy % (step * 4) === 0) continue;
            const a = toScreen(minX, gy, 0);
            const b = toScreen(maxX, gy, 0);
            gctx.moveTo(a.x, a.y);
            gctx.lineTo(b.x, b.y);
          }
          gctx.strokeStyle = "#eef1f5";
          gctx.lineWidth = 0.75;
          gctx.stroke();

          gctx.beginPath();
          for (let gx = minX; gx <= maxX; gx += step) {
            if (gx % (step * 4) !== 0) continue;
            const a = toScreen(gx, minY, 0);
            const b = toScreen(gx, maxY, 0);
            gctx.moveTo(a.x, a.y);
            gctx.lineTo(b.x, b.y);
          }
          for (let gy = minY; gy <= maxY; gy += step) {
            if (gy % (step * 4) !== 0) continue;
            const a = toScreen(minX, gy, 0);
            const b = toScreen(maxX, gy, 0);
            gctx.moveTo(a.x, a.y);
            gctx.lineTo(b.x, b.y);
          }
          gctx.strokeStyle = "#dde3ea";
          gctx.lineWidth = 1.1;
          gctx.stroke();
          gctx.restore();
        };

        const renderNodePrimitive = (
          pctx: CanvasRenderingContext2D,
          prim: RenderPrimitive,
          ox: number,
          oy: number,
          isDragged: boolean,
          outHits: HitRegion[]
        ) => {
          const age = now - (seenMap.get(prim.id) ?? now);
          const isHovered = hoveredIdRef.current === prim.id;

          if (prim.kind === "box") {
            if (inTransitReceiptIds.has(prim.id)) return;
            let animZ = 0;
            if (prim.anim === "drop_in" || prim.anim === "arc_bin") {
              const t = Math.min(1, age / 340);
              animZ = (1 - easeOutBack(t)) * (prim.anim === "arc_bin" ? 3.2 : 2.2);
            } else if (prim.anim === "pulse_active") {
              animZ = Math.sin(now * 0.004) * 0.16;
            }
            const bx = prim.x + ox;
            const by = prim.y + oy;
            const bz = prim.z + animZ + (isDragged ? 0.5 : 0);

            const linkedRoute = primToRoute.get(prim.id);
            const isLinkedSelected = linkedRoute !== undefined && linkedRoute === activeRouteId;
            const poly = drawIsoBox(
              pctx,
              toScreen,
              bx,
              by,
              bz,
              prim.w,
              prim.d,
              prim.h,
              PALETTES[prim.palette],
              prim.opacity,
              prim.dashed,
              prim.struck,
              prim.face_label,
              isHovered || isLinkedSelected,
              cam.zoom
            );
            if (prim.palette === "green" && prim.anim === "pulse_active") {
              const topCenter = toScreen(bx + prim.w * 0.5, by + prim.d * 0.5, bz + prim.h);
              const ringP = (now * 0.0014) % 1;
              pctx.save();
              pctx.beginPath();
              pctx.ellipse(
                topCenter.x,
                topCenter.y,
                (12 + ringP * 22) * cam.zoom,
                (7 + ringP * 13) * cam.zoom,
                0,
                0,
                Math.PI * 2
              );
              pctx.strokeStyle = "#15803d";
              pctx.globalAlpha = (1 - ringP) * 0.72;
              pctx.lineWidth = 2.4;
              pctx.stroke();
              pctx.restore();
            }
            const slabCtxId =
              prim.node_id === "contexts_hub"
                ? prim.id.startsWith("ctx_slab_")
                  ? prim.id.slice("ctx_slab_".length)
                  : prim.id.startsWith("ctx_pedestal_")
                    ? prim.id.slice("ctx_pedestal_".length)
                    : prim.id.startsWith("ctx_crown_")
                      ? prim.id.slice("ctx_crown_".length)
                      : prim.id.startsWith("ctx_port_")
                        ? prim.id.slice("ctx_port_".length)
                        : undefined
                : undefined;
            outHits.push({
              id: prim.id,
              nodeId: prim.node_id,
              polygon: poly,
              inspect: prim.inspect,
              accent: PALETTES[prim.palette].stroke,
              routeId: linkedRoute,
              contextId: slabCtxId,
            });
          } else if (prim.kind === "roadside_banner") {
            const animZ =
              prim.anim === "pulse_active" ? Math.sin(now * 0.004) * 0.14 : 0;
            const poly = drawRoadsideBanner(
              pctx,
              toScreen,
              drawIsoBox,
              prim,
              ox,
              oy,
              animZ + (isDragged ? 0.5 : 0),
              PALETTES[prim.palette],
              PALETTES.grey,
              PALETTES.dark,
              isHovered,
              cam.zoom
            );
            outHits.push({
              id: prim.id,
              nodeId: prim.node_id,
              polygon: poly,
              inspect: prim.inspect,
              accent: prim.accent || PALETTES[prim.palette].stroke,
            });
          } else if (prim.kind === "belt") {
            const bx = prim.x + ox;
            const by = prim.y + oy;
            const bz = prim.z + (isDragged ? 0.5 : 0);
            const poly = drawIsoBelt(
              pctx,
              toScreen,
              bx,
              by,
              bz,
              prim.length,
              prim.width,
              PALETTES[prim.palette],
              prim.active_flow,
              now,
              isHovered
            );
            outHits.push({
              id: prim.id,
              nodeId: prim.node_id,
              polygon: poly,
              inspect: prim.inspect,
              accent: PALETTES[prim.palette].stroke,
            });
          } else if (prim.kind === "port_dock") {
            const arriving =
              (prim.role === "input" && arrivingDockNodes.has(prim.node_id)) ||
              (prim.id === "cat_out_dock" && trunkActiveByParcel) ||
              (prim.id === "history_out_dock" && burstInActiveByParcel) ||
              (prim.id === "outbound_bus_out_dock" && outboundChatActiveByParcel);
            const poly = drawPortDock(
              pctx,
              toScreen,
              prim,
              PALETTES[prim.palette],
              ox,
              oy,
              isDragged ? 0.5 : 0,
              phaseClockMs,
              cam.zoom,
              isHovered,
              arriving
            );
            outHits.push({
              id: prim.id,
              nodeId: prim.node_id,
              polygon: poly,
              inspect: prim.inspect,
              accent: PALETTES[prim.palette].stroke,
            });
          } else if (prim.kind === "splitter_hub") {
            const resolvedExit = activeSplitterExitId ?? prim.active_exit_id ?? null;
            const poly = drawSplitterHub(
              pctx,
              toScreen,
              prim,
              PALETTES,
              resolvedExit,
              ox,
              oy,
              isDragged ? 0.5 : 0,
              cam.zoom,
              isHovered
            );
            outHits.push({
              id: prim.id,
              nodeId: prim.node_id,
              polygon: poly,
              inspect: prim.inspect,
              accent: "#334155",
            });
          } else if (prim.kind === "cutoff_plane") {
            const t = Math.min(1, age / 380);
            const scale = 0.72 + 0.28 * easeOutBack(t);
            const cx = prim.x + ox + prim.w * 0.5;
            const cy = prim.y + oy + prim.d * 0.5;
            const hw = prim.w * 0.5 * scale;
            const hd = prim.d * 0.5 * scale;
            const pz = prim.z + (isDragged ? 0.5 : 0);

            const p0 = toScreen(cx - hw, cy - hd, pz);
            const p1 = toScreen(cx + hw, cy - hd, pz);
            const p2 = toScreen(cx + hw, cy + hd, pz);
            const p3 = toScreen(cx - hw, cy + hd, pz);

            pctx.save();
            pctx.beginPath();
            pctx.moveTo(p0.x, p0.y);
            pctx.lineTo(p1.x, p1.y);
            pctx.lineTo(p2.x, p2.y);
            pctx.lineTo(p3.x, p3.y);
            pctx.closePath();
            const pulse = age < 600 ? 0.22 * (1 - age / 600) : 0;
            pctx.fillStyle = `rgba(239, 68, 68, ${0.18 + pulse + (isHovered ? 0.14 : 0)})`;
            pctx.fill();
            pctx.setLineDash([5, 3]);
            pctx.strokeStyle = isHovered ? "#991b1b" : "#dc2626";
            pctx.lineWidth = isHovered ? 2.4 : 1.7;
            pctx.stroke();

            pctx.setLineDash([]);
            const badgeFont = Math.max(9, Math.min(12, 10 * cam.zoom));
            const fontStr = `700 ${badgeFont}px ui-monospace, SFMono-Regular, Menlo, monospace`;
            const bw = measureTextCached(pctx, fontStr, prim.badge) + 10;
            const bh = badgeFont + 7;
            pctx.fillStyle = "#dc2626";
            roundRect(pctx, p1.x + 4, p1.y - bh * 0.5, bw, bh, 5);
            pctx.fill();
            pctx.font = fontStr;
            pctx.fillStyle = "#ffffff";
            pctx.fillText(prim.badge, p1.x + 9, p1.y + badgeFont * 0.34);
            pctx.restore();

            outHits.push({
              id: prim.id,
              nodeId: prim.node_id,
              polygon: [p0, p1, p2, p3],
              inspect: prim.inspect,
              accent: "#dc2626",
            });
          } else if (prim.kind === "timer_dial") {
            const c = toScreen(prim.at.x + ox, prim.at.y + oy, prim.at.z + (isDragged ? 0.5 : 0));
            const r = Math.max(18, Math.min(30, 22 * cam.zoom));
            drawTimerDial(pctx, c, r, prim, isHovered);

            const poly: Pt[] = [];
            for (let k = 0; k < 8; k++) {
              const ang = (k / 8) * Math.PI * 2;
              poly.push({ x: c.x + Math.cos(ang) * (r + 4), y: c.y + Math.sin(ang) * (r + 4) });
            }
            outHits.push({
              id: prim.id,
              nodeId: prim.node_id,
              polygon: poly,
              inspect: prim.inspect,
              accent: prim.is_open ? "#e8590c" : "#15803d",
            });
          } else if (prim.kind === "fs_node") {
            const pulseKey = `${prim.project_id}:${prim.path}`;
            const prevPulse = fsEditPulseAtRef.current.get(pulseKey);
            const editAge =
              prim.last_edit_seq > 0 && prevPulse ? now - prevPulse.at : Infinity;
            const traceTouched = !prim.is_dir && isTraceFileHighlighted(prim.project_id, prim.path);
            const poly = drawFsNode(
              pctx,
              toScreen,
              prim,
              ox,
              oy,
              isDragged ? 0.5 : 0,
              isHovered,
              now,
              editAge,
              cam.zoom,
              traceTouched
            );
            outHits.push({
              id: prim.id,
              nodeId: prim.node_id,
              polygon: poly,
              inspect: prim.inspect,
              accent: PALETTES[prim.palette].stroke,
              isoAction: {
                action: prim.is_dir ? "fs_toggle_folder" : "fs_open_diff",
                projectId: prim.project_id,
                workerId: prim.worker_id,
                path: prim.path,
                worktreePath: prim.worktree_path,
              },
              fsMeta: {
                projectId: prim.project_id,
                workerId: prim.worker_id,
                path: prim.path,
                worktreePath: prim.worktree_path,
                isDir: prim.is_dir,
                folded: prim.folded,
              },
            });
          } else if (prim.kind === "worktree_node") {
            const poly = drawWorktreeNode(
              pctx,
              toScreen,
              prim,
              ox,
              oy,
              isDragged ? 0.5 : 0,
              isHovered,
              now,
              cam.zoom
            );
            outHits.push({
              id: prim.id,
              nodeId: prim.node_id,
              polygon: poly,
              inspect: prim.inspect,
              accent: PALETTES[prim.palette].stroke,
              isoAction: {
                action: "wt_stage",
                projectId: prim.project_id,
                workerId: prim.worker_id,
                worktreePath: prim.path,
                disabled: prim.is_prunable,
              },
              wtMeta: {
                projectId: prim.project_id,
                workerId: prim.worker_id,
                path: prim.path,
                label: prim.label,
                branch: prim.branch,
                headCommit: prim.head_commit,
                isMain: prim.is_main,
                isDetached: prim.is_detached,
                isLocked: prim.is_locked,
                isPrunable: prim.is_prunable,
                dirtyCount: prim.dirty_count,
                aheadCount: prim.ahead_count ?? 0,
                behindCount: prim.behind_count ?? 0,
                touchedAreas: prim.touched_areas ?? [],
                desiredWorktreeLimit: prim.desired_worktree_limit ?? 3,
                isStaged: prim.is_staged,
                isActiveWorkspace: prim.is_active_workspace,
              },
            });
          }
        };

        const renderFloorCaptions = (cctx: CanvasRenderingContext2D) => {
          const placedCaptions: ScreenRect[] = [];
          const fs = Math.max(8.0, Math.min(11, 9.8 * cam.zoom));
          const titleFont = `800 ${fs}px ui-sans-serif, system-ui, sans-serif`;
          const metricFont = `600 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
          const padX = cam.zoom < 0.5 ? 6 : 8;
          const pillH = fs + (cam.zoom < 0.5 ? 6 : 8);

          for (const cap of captions) {
            const node = nodeMap.get(cap.node_id);
            if (!node) continue;
            const dimmedByTrace = activeTrace !== null && !isTraceNodeHighlighted(cap.node_id);
            const isDragged = activeDrag?.nodeId === cap.node_id;
            const ox = isDragged ? dragIsoDelta.x : 0;
            const oy = isDragged ? dragIsoDelta.y : 0;
            const isExplicitAt = cap.id === "daemon_leader_port_caption";
            const bottomCorner = isExplicitAt
              ? toScreen(cap.at.x + ox, cap.at.y + oy, cap.at.z + (isDragged ? 0.5 : 0))
              : toScreen(
                  node.anchor.x + ox + node.width,
                  node.anchor.y + oy + node.depth,
                  isDragged ? 0.5 : 0
                );
            const isOutboundBus = cap.node_id === "outbound_bus";
            const captionOffsetY = Math.max(7, Math.min(15, (isOutboundBus ? 13 : 14) * cam.zoom));
            const baseCy = isExplicitAt
              ? bottomCorner.y - 74 * cam.zoom
              : bottomCorner.y + captionOffsetY;
            const titleW = measureTextCached(cctx, titleFont, cap.title);
            const metricStr = cam.zoom >= 0.26 && cap.metric ? ` · ${cap.metric}` : "";
            const metricW = metricStr ? measureTextCached(cctx, metricFont, metricStr) : 0;
            const pillW = titleW + metricW + padX * 2;
            // Outbound Chat Bus exits its south `OUT` dock down-left onto `belt_outbound_to_history`;
            // anchor its floor caption slightly east of the corner so it sits cleanly clear of the green belt.
            const left = containChipLeft(
              isExplicitAt
                ? bottomCorner.x + 2 * cam.zoom
                : isOutboundBus
                  ? bottomCorner.x - 8 * cam.zoom
                  : bottomCorner.x - pillW * 0.5,
              pillW,
              bottomCorner.x,
              W
            );
            if (left === null) continue;
            let top = baseCy - pillH * 0.5;
            for (let attempt = 0; attempt < 4; attempt++) {
              const cand: ScreenRect = { left, top, right: left + pillW, bottom: top + pillH };
              const hit = placedCaptions.find((r) => rectsOverlap(cand, r, 4, 3));
              if (!hit) break;
              top = hit.bottom + 3;
            }
            const cy = top + pillH * 0.5;
            placedCaptions.push({ left, top, right: left + pillW, bottom: top + pillH });

            cctx.save();
            if (dimmedByTrace) cctx.globalAlpha = 0.22;
            cctx.fillStyle = "rgba(255, 255, 255, 0.92)";
            cctx.strokeStyle = "#cbd5e1";
            cctx.lineWidth = 1;
            roundRect(cctx, left, top, pillW, pillH, 99);
            cctx.fill();
            cctx.stroke();

            cctx.textBaseline = "middle";
            cctx.font = titleFont;
            cctx.fillStyle = cap.color;
            cctx.fillText(cap.title, left + padX, cy + 0.5);
            if (metricStr) {
              cctx.font = metricFont;
              cctx.fillStyle = "#475569";
              cctx.fillText(metricStr, left + padX + titleW, cy + 0.5);
            }
            cctx.restore();
          }
        };

        const renderOneRoute = (
          rctx: CanvasRenderingContext2D,
          route: RouteDecisionViz,
          isActive: boolean,
          outHits: HitRegion[]
        ) => {
          const dimmedByTrace = activeTrace !== null && !isTraceRouteHighlighted(route);
          if (dimmedByTrace) {
            rctx.save();
            rctx.globalAlpha = 0.15;
          }
          const fromNode = route.from_node_id ?? "belt";
          const fromDx = activeDrag?.nodeId === fromNode ? dragIsoDelta.x : 0;
          const fromDy = activeDrag?.nodeId === fromNode ? dragIsoDelta.y : 0;
          const toDx = activeDrag?.nodeId === route.target_node_id ? dragIsoDelta.x : 0;
          const toDy = activeDrag?.nodeId === route.target_node_id ? dragIsoDelta.y : 0;

          const p0 = toScreen(route.from.x + fromDx, route.from.y + fromDy, route.from.z);
          const p2 = toScreen(route.to.x + toDx, route.to.y + toDy, route.to.z);
          const isAnswer = route.flow_kind === "answer" || route.flow_kind === "bus_out";
          const isBusIn = route.flow_kind === "bus_in";
          const isToolHook = route.flow_kind === "tool_hook";
          const archHeight = isAnswer
            ? isActive
              ? 10.6
              : 8.2
            : isToolHook
              ? isActive
                ? 5.0
                : 3.6
              : isBusIn
                ? isActive
                  ? 7.4
                  : 5.4
                : isActive
                  ? 7.8
                  : 5.8;
          const midX = (route.from.x + fromDx + route.to.x + toDx) * 0.5;
          const midY = (route.from.y + fromDy + route.to.y + toDy) * 0.5;
          const midZ = Math.max(route.from.z, route.to.z) + archHeight;
          const p1 = toScreen(midX, midY, midZ);

          const launchAt = routeLaunchAtRef.current.get(route.id) ?? now;
          const pillPoly = drawRoutingArc(
            rctx,
            p0,
            p1,
            p2,
            route,
            isActive,
            activeRouteId !== null,
            now,
            now - launchAt,
            cam.zoom
          );

          if (pillPoly) {
            outHits.push({
              id: route.id,
              nodeId: "",
              polygon: pillPoly,
              accent: route.color,
              routeId: route.id,
              inspect: {
                title: isAnswer ? route.title : `Routing Choice: ${route.title}`,
                badge: route.model ? `${route.lane} · ${route.model}` : `${route.lane} · ${route.intent}`,
                accent: route.color,
                subtitle: route.action_summary,
                body: route.reasoning,
                fields: [["Destination", route.target_label]],
              },
            });
          }
          if (dimmedByTrace) {
            rctx.restore();
          }
        };

        const renderOneExternalCable = (
          ectx: CanvasRenderingContext2D,
          cable: Extract<RenderPrimitive, { kind: "external_cable" }>,
          outHits: HitRegion[]
        ) => {
          const dimmedByTrace = activeTrace !== null && !isTraceNodeHighlighted(cable.node_id);
          if (dimmedByTrace) {
            ectx.save();
            ectx.globalAlpha = 0.17;
          }
          const isDragged = activeDrag?.nodeId === cable.node_id;
          const ox = isDragged ? dragIsoDelta.x : 0;
          const oy = isDragged ? dragIsoDelta.y : 0;
          const zLift = isDragged ? 0.5 : 0;
          const p0 = toScreen(cable.from.x + ox, cable.from.y + oy, cable.from.z + zLift);
          const p1 = toScreen(
            cable.elbow_outer.x + ox,
            cable.elbow_outer.y + oy,
            cable.elbow_outer.z + zLift
          );
          const p2 = toScreen(
            cable.elbow_inner.x + ox,
            cable.elbow_inner.y + oy,
            cable.elbow_inner.z + zLift
          );
          const p3 = toScreen(cable.to.x + ox, cable.to.y + oy, cable.to.z + zLift);
          const isHovered = hoveredIdRef.current === cable.id;
          const pillPoly = drawExternalCable(
            ectx,
            [p0, p1, p2, p3],
            cable,
            now,
            cam.zoom,
            isHovered,
            W
          );
          if (dimmedByTrace) {
            ectx.restore();
          }
          if (!pillPoly) return;
          outHits.push({
            id: cable.id,
            nodeId: cable.node_id,
            polygon: pillPoly,
            inspect: cable.inspect,
            accent: cable.color,
          });
        };

        const overviewMapMode = cam.zoom < 0.26;
        const visibleModelTags = overviewMapMode
          ? modelTags.filter(
              (mt) =>
                hoveredIdRef.current === mt.id ||
                mt.status === "calling" ||
                mt.status === "failed"
            )
          : modelTags;

        // Pre-compute non-overlapping screen rectangles for ALL visible ModelTags across static &
        // dynamic layers so multi-builder islands and dense control-plane rows never paint pills over one another.
        const modelTagLayouts = computeModelTagLayouts(
          ctx,
          visibleModelTags,
          (mt) => {
            const isDragged = activeDrag?.nodeId === mt.node_id;
            const ox = isDragged ? dragIsoDelta.x : 0;
            const oy = isDragged ? dragIsoDelta.y : 0;
            return toScreen(
              mt.at.x + ox,
              mt.at.y + oy,
              mt.at.z + (isDragged ? 0.5 : 0)
            );
          },
          hoveredIdRef.current,
          cam.zoom,
          W
        );

        const renderOneModelTag = (
          mctx: CanvasRenderingContext2D,
          mt: Extract<RenderPrimitive, { kind: "model_tag" }>,
          outHits: HitRegion[]
        ) => {
          if (!modelTagLayouts.has(mt.id)) return;
          const dimmedByTrace = activeTrace !== null && !isTraceNodeHighlighted(mt.node_id);
          if (dimmedByTrace) {
            mctx.save();
            mctx.globalAlpha = 0.18;
          }
          const isHovered = hoveredIdRef.current === mt.id;
          const layout = modelTagLayouts.get(mt.id);
          const isDragged = activeDrag?.nodeId === mt.node_id;
          const ox = isDragged ? dragIsoDelta.x : 0;
          const oy = isDragged ? dragIsoDelta.y : 0;
          const anchorPt =
            layout?.anchor ??
            toScreen(mt.at.x + ox, mt.at.y + oy, mt.at.z + (isDragged ? 0.5 : 0));
          const pillPoly = drawModelTag(mctx, anchorPt, mt, now, cam.zoom, isHovered, layout);
          outHits.push({
            id: mt.id,
            nodeId: mt.node_id,
            polygon: pillPoly,
            inspect: mt.inspect,
            accent:
              mt.status === "failed"
                ? "#dc2626"
                : mt.status === "calling" || mt.status === "completed"
                  ? "#15803d"
                  : "#64748b",
          });
          if (dimmedByTrace) {
            mctx.restore();
          }
        };

        const renderIsoBadges = (bctx: CanvasRenderingContext2D, pulsingOnly: boolean) => {
          const placedBadges: ScreenRect[] = [];
          const placedFileBadges: ScreenRect[] = [];
          const fs = Math.max(7.4, Math.min(10.5, 9.2 * cam.zoom));
          const badgeFont = `800 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
          const padX = cam.zoom < 0.5 ? 4.5 : 5.5;
          const ph = fs + (cam.zoom < 0.5 ? 4.5 : 6);

          for (const badge of badges) {
            if (Boolean(badge.pulse) !== pulsingOnly) continue;
            const badgeDimmed = activeTrace !== null && !isTraceNodeHighlighted(badge.node_id);
            const isDragged = activeDrag?.nodeId === badge.node_id;
            const ox = isDragged ? dragIsoDelta.x : 0;
            const oy = isDragged ? dragIsoDelta.y : 0;
            const pt = toScreen(
              badge.at.x + ox,
              badge.at.y + oy,
              badge.at.z + (isDragged ? 0.5 : 0)
            );
            const tw = measureTextCached(bctx, badgeFont, badge.text);
            const pw = tw + padX * 2;
            const isFileBadge = badge.id.startsWith("fs_file_badge_");
            if (
              overviewMapMode &&
              !badge.pulse &&
              (isFileBadge || badge.id.startsWith("node_plat_cap_badge_"))
            ) {
              continue;
            }

            let drawX = pt.x;
            let drawY = pt.y;
            if (isFileBadge && cam.zoom < 0.55) {
              const cand: ScreenRect = {
                left: drawX - pw * 0.5,
                top: drawY - ph * 0.5,
                right: drawX + pw * 0.5,
                bottom: drawY + ph * 0.5,
              };
              if (placedFileBadges.some((r) => rectsOverlap(cand, r, 2, 1.5))) {
                continue;
              }
              placedFileBadges.push(cand);
            } else if (!isFileBadge) {
              const spot = placeCanvasBadge(
                pt,
                { width: pw, height: ph },
                placedBadges,
                W,
                badge.id.startsWith("node_plat_cap_badge_")
                  ? "left"
                  : badge.id.startsWith("node_plat_badge_")
                    ? "right"
                    : "down",
                badge.pulse ? 10 : 6 // room for the pulsing halo
              );
              if (!spot) continue;
              drawX = (spot.left + spot.right) * 0.5;
              drawY = (spot.top + spot.bottom) * 0.5;
              placedBadges.push(spot);
            }

            if (badgeDimmed) {
              bctx.save();
              bctx.globalAlpha = 0.17;
            }
            drawIsoBadge(bctx, { x: drawX, y: drawY }, badge, now, cam.zoom);
            if (badgeDimmed) {
              bctx.restore();
            }
          }
        };

        const renderActionChips = (actx: CanvasRenderingContext2D, outHits: HitRegion[]) => {
          if (overviewMapMode) return;
          const placedChips: ScreenRect[] = [];
          for (const chip of actionChips) {
            const dimmedByTrace = activeTrace !== null && !isTraceNodeHighlighted(chip.node_id);
            if (dimmedByTrace) {
              actx.save();
              actx.globalAlpha = 0.17;
            }
            const isDragged = activeDrag?.nodeId === chip.node_id;
            const ox = isDragged ? dragIsoDelta.x : 0;
            const oy = isDragged ? dragIsoDelta.y : 0;
            const pt = toScreen(
              chip.at.x + ox,
              chip.at.y + oy,
              chip.at.z + (isDragged ? 0.5 : 0)
            );
            const isHovered = hoveredIdRef.current === chip.id;
            const isWtArrow = chip.action === "wt_nav_up" || chip.action === "wt_nav_down";
            const fs = isWtArrow
              ? Math.max(8.5, Math.min(13, 10.8 * cam.zoom))
              : Math.max(7.8, Math.min(11, 9.4 * cam.zoom));
            const chipFont = `700 ${fs}px ui-sans-serif, system-ui, sans-serif`;
            const icon =
              chip.action === "fs_unfold_all" ? "▾ " : chip.action === "fs_fold_all" ? "▸ " : "";
            const tw = measureTextCached(actx, chipFont, `${icon}${chip.label}`);
            const padX = isWtArrow ? 7.5 : cam.zoom < 0.5 ? 5.5 : 7;
            const pw = isWtArrow ? Math.max(22, tw + padX * 2) : tw + padX * 2;
            const ph = isWtArrow ? Math.max(18, fs + 8) : fs + (cam.zoom < 0.5 ? 6 : 8);

            let drawX = pt.x;
            const drawY = pt.y;
            for (let attempt = 0; attempt < 3; attempt++) {
              const cand: ScreenRect = {
                left: drawX - pw * 0.5,
                top: drawY - ph * 0.5,
                right: drawX + pw * 0.5,
                bottom: drawY + ph * 0.5,
              };
              const hit = placedChips.find((r) => rectsOverlap(cand, r, 4, 2));
              if (!hit) break;
              drawX =
                chip.action === "fs_unfold_all"
                  ? hit.left - pw * 0.5 - 5
                  : hit.right + pw * 0.5 + 5;
            }
            placedChips.push({
              left: drawX - pw * 0.5,
              top: drawY - ph * 0.5,
              right: drawX + pw * 0.5,
              bottom: drawY + ph * 0.5,
            });

            const poly = drawIsoActionChip(actx, { x: drawX, y: drawY }, chip, isHovered, cam.zoom);
            if (dimmedByTrace) {
              actx.restore();
            }
            outHits.push({
              id: chip.id,
              nodeId: chip.node_id,
              polygon: poly,
              accent: chip.accent,
              isoAction: {
                action: chip.action,
                projectId: chip.project_id,
                workerId: chip.worker_id,
                path: chip.target_path,
                disabled: chip.disabled,
                noDrag: true,
              },
            });
          }
        };

        const renderBeltRuns = (bctx: CanvasRenderingContext2D, outHits: HitRegion[]) => {
          for (const belt of beltRuns) {
            const isHovered = hoveredIdRef.current === belt.id;
            const beltHighlighted = isTraceBeltHighlighted(belt.route_key);
            const dimmedByTrace = activeTrace !== null && !beltHighlighted;
            const liveActive =
              (belt.route_key === "mixed_trunk" && trunkActiveByParcel) ||
              (belt.route_key === "burst_in" && burstInActiveByParcel) ||
              (belt.route_key === "outbound_chat" && outboundChatActiveByParcel) ||
              activeBranchKeys.has(belt.route_key);
            const activeFlow =
              (activeTrace !== null && beltHighlighted) ||
              (motionMode !== "off" &&
                (liveActive ||
                  (belt.active_flow &&
                    (belt.route_key === "burst_in" ||
                      belt.route_key === "outbound_chat" ||
                      anyParcelMoving))));
            if (dimmedByTrace) {
              bctx.save();
              bctx.globalAlpha = 0.16;
            }
            const poly = drawIsoBeltRun(
              bctx,
              toScreen,
              belt,
              PALETTES[belt.palette],
              activeFlow,
              phaseClockMs,
              cam.zoom,
              isHovered || (activeTrace !== null && beltHighlighted)
            );
            if (dimmedByTrace) {
              bctx.restore();
            }
            if (poly.length > 0) {
              outHits.push({
                id: belt.id,
                nodeId: belt.node_id,
                polygon: poly,
                inspect: belt.inspect,
                accent: PALETTES[belt.palette].stroke,
              });
            }
          }
        };

        const renderConveyorParcels = (pctx: CanvasRenderingContext2D, outHits: HitRegion[]) => {
          for (const ev of visibleParcels) {
            const p = ev.parcel;
            const isHovered = hoveredIdRef.current === p.id;
            const isSelected = p.route_id === activeRouteId;
            const parcelHighlighted =
              !activeTrace ||
              (p.route_id ? traceRouteSet?.has(p.route_id) ?? false : false) ||
              isTraceNodeHighlighted(p.target_node_id) ||
              isTraceBeltHighlighted(p.exit_id) ||
              isTraceBeltHighlighted(p.lane) ||
              (p.lane === "burst_in" && isTraceBeltHighlighted("burst_in")) ||
              (p.lane === "outbound_chat" && isTraceBeltHighlighted("outbound_chat"));
            const effectiveOpacity = parcelHighlighted ? ev.opacity : ev.opacity * 0.18;
            const poly = drawConveyorParcel(
              pctx,
              toScreen,
              p,
              PALETTES[p.palette],
              ev.pos,
              ev.scale,
              effectiveOpacity,
              cam.zoom,
              isHovered,
              isSelected
            );
            if (poly.length > 0) {
              outHits.push({
                id: p.id,
                nodeId: "",
                polygon: poly,
                inspect: p.inspect,
                accent: PALETTES[p.palette].stroke,
                routeId: p.lane === "burst_in" ? undefined : p.route_id,
              });
            }
          }
        };

        const canUseStaticLayer = !activeDrag && !anySpringActive && !anyParcelMoving;
        const hitRegions: HitRegion[] = [];

        const isBeltBackedFlow = (flowKind?: string) =>
          (flowKind ?? "route") === "route" || flowKind === "bus_out";
        const showActiveRouteArc =
          activeRoute !== null &&
          (!isBeltBackedFlow(activeRoute.flow_kind) ||
            hoveredRouteIdRef.current === activeRoute.id ||
            previewRouteIdRef.current === activeRoute.id);

        // Hover / pin-triggered visibility for reference & workflow connectors, floating route
        // arches, and file edit beams. At rest, only physical floor belts, external cables,
        // local structural edges (`visibility: "always"`), and actively firing conduits stay
        // on-screen so the factory floor remains uncluttered.
        const activeHoverNode = hoveredNodeIdRef.current;
        const activeHoverPrim = hoveredIdRef.current;
        const activePinnedNode = pinnedNodeIdRef.current;
        const activePinnedPrim = pinnedPrimIdRef.current;

        const resolveSubFocus = (
          nodeId: string | null,
          primId: string | null
        ): string | null => {
          if (!nodeId || !primId) return null;
          if (nodeId === "cluster_mesh") {
            const m = /^cluster_node_[a-z_]+_(\d+)(?:_|$)/.exec(primId);
            return m ? `cluster_bay:${m[1]}` : null;
          }
          if (nodeId === "scheduler") {
            const m =
              /^sched_(?:task|dial|badge|tuned_badge|wake_badge|card)_(.+)$/.exec(primId);
            return m ? `sched:${m[1]}` : null;
          }
          if (nodeId === "agent_hall") {
            const gIdx = primId.indexOf("_global_");
            if (gIdx >= 0) {
              const rest = primId.slice(gIdx + "_global_".length);
              for (const pid of cache.knownAgentFocusIds) {
                if (rest === pid || rest.startsWith(`${pid}_`)) {
                  return `agent:${pid}`;
                }
              }
            }
          }
          return null;
        };

        const hoverSubFocus = resolveSubFocus(activeHoverNode, activeHoverPrim);
        const pinSubFocus = resolveSubFocus(activePinnedNode, activePinnedPrim);

        const connectorMatchesTarget = (
          conn: Extract<RenderPrimitive, { kind: "connector" }>,
          targetNode: string | null,
          subFocus: string | null
        ): boolean => {
          if (!targetNode) return false;
          if (conn.from_node_id !== targetNode && conn.to_node_id !== targetNode) {
            return false;
          }
          if (!subFocus || !conn.focus_id) return true;
          const focusKindPrefix = subFocus.slice(0, subFocus.indexOf(":") + 1);
          const tokens = conn.focus_id.split("|");
          const sameKindTokens = tokens.filter((t) => t.startsWith(focusKindPrefix));
          if (sameKindTokens.length === 0) return true;
          return sameKindTokens.includes(subFocus);
        };

        const classifyDynamicConnector = (
          conn: Extract<RenderPrimitive, { kind: "connector" }>
        ): "hidden" | "active" | "hover" => {
          const vis = conn.visibility ?? "always";
          if (vis === "always") return "hidden";
          const hoverHit =
            connectorMatchesTarget(conn, activeHoverNode, hoverSubFocus) ||
            connectorMatchesTarget(conn, activePinnedNode, pinSubFocus);
          if (hoverHit) return "hover";
          if (vis === "active_or_hover" && conn.animated) return "active";
          return "hidden";
        };

        const shouldShowRouteArc = (route: RouteDecisionViz, isActive: boolean): boolean => {
          if (isActive) return showActiveRouteArc;
          if (
            hoveredRouteIdRef.current === route.id ||
            previewRouteIdRef.current === route.id
          ) {
            return true;
          }
          if (isBeltBackedFlow(route.flow_kind)) return false;
          if (
            activeTrace !== null &&
            ((route.from_node_id && isTraceNodeHighlighted(route.from_node_id)) ||
              isTraceNodeHighlighted(route.target_node_id))
          ) {
            return true;
          }
          return (
            (activeHoverNode !== null &&
              (route.from_node_id === activeHoverNode ||
                route.target_node_id === activeHoverNode)) ||
            (activePinnedNode !== null &&
              (route.from_node_id === activePinnedNode ||
                route.target_node_id === activePinnedNode))
          );
        };

        const renderDynamicConnectors = (rctx: CanvasRenderingContext2D): boolean => {
          let anyAnimated = false;
          for (const conn of connectors) {
            const mode = classifyDynamicConnector(conn);
            if (mode === "hidden") continue;
            const a = toScreen(conn.from.x, conn.from.y, conn.from.z);
            const b = toScreen(conn.to.x, conn.to.y, conn.to.z);
            const emphasized = mode === "hover";
            const animateDash = conn.animated || (emphasized && conn.dashed);
            if (animateDash) anyAnimated = true;
            const traceDimmed =
              activeTrace !== null &&
              !emphasized &&
              !(conn.from_node_id && isTraceNodeHighlighted(conn.from_node_id)) &&
              !(conn.to_node_id && isTraceNodeHighlighted(conn.to_node_id));
            if (traceDimmed) {
              rctx.save();
              rctx.globalAlpha = 0.2;
              drawConnectorArrow(
                rctx,
                a,
                b,
                conn.color,
                conn.dashed,
                animateDash,
                now,
                false
              );
              rctx.restore();
            } else {
              drawConnectorArrow(
                rctx,
                a,
                b,
                conn.color,
                conn.dashed,
                animateDash,
                now,
                emphasized
              );
            }
          }
          return anyAnimated;
        };

        let anyDynamicConnectorAnimating = false;

        if (canUseStaticLayer) {
          let sl = staticLayerRef.current;
          const needsRebuild =
            !sl ||
            sl.scene !== sc ||
            sl.targetW !== targetW ||
            sl.targetH !== targetH ||
            sl.dpr !== dpr ||
            sl.panX !== cam.panX ||
            sl.panY !== cam.panY ||
            sl.zoom !== cam.zoom ||
            sl.hoveredId !== hoveredIdRef.current ||
            sl.activeRouteId !== activeRouteId ||
            sl.traceHighlight !== activeTrace;

          if (!sl || needsRebuild) {
            const off = sl?.canvas ?? document.createElement("canvas");
            if (off.width !== targetW || off.height !== targetH) {
              off.width = targetW;
              off.height = targetH;
            }
            const sctx = off.getContext("2d");
            const staticHits: HitRegion[] = [];
            if (sctx) {
              sctx.setTransform(dpr, 0, 0, dpr, 0, 0);
              sctx.fillStyle = "#fafaf9";
              sctx.fillRect(0, 0, W, H);
              paintBatchedGrid(sctx);

              // Always-visible local structural connectors (FS tree edges, worktree links, cluster bus).
              // Reference & workflow lines render dynamically on hover/pin or while actively firing.
              for (const conn of connectors) {
                if ((conn.visibility ?? "always") !== "always") continue;
                if (conn.animated) continue;
                const a = toScreen(conn.from.x, conn.from.y, conn.from.z);
                const b = toScreen(conn.to.x, conn.to.y, conn.to.z);
                if (activeTrace) {
                  sctx.save();
                  sctx.globalAlpha = 0.22;
                  drawConnectorArrow(sctx, a, b, conn.color, conn.dashed, false, now);
                  sctx.restore();
                } else {
                  drawConnectorArrow(sctx, a, b, conn.color, conn.dashed, false, now);
                }
              }

              // Always-visible floor conveyor belts (drawn under nodes & docks)
              renderBeltRuns(sctx, staticHits);

              // Static node shadows & static node primitives
              for (const node of cache.sortedNodes) {
                const prims = byNode.get(node.node_id);
                if (!prims) continue;
                const nodeDimmed = activeTrace !== null && !isTraceNodeHighlighted(node.node_id);
                if (nodeDimmed) {
                  sctx.save();
                  sctx.globalAlpha = 0.17;
                }

                const s0 = toScreen(node.anchor.x + 0.3, node.anchor.y + 0.3, -0.35);
                const s1 = toScreen(node.anchor.x + node.width + 0.3, node.anchor.y + 0.3, -0.35);
                const s2 = toScreen(
                  node.anchor.x + node.width + 0.3,
                  node.anchor.y + node.depth + 0.3,
                  -0.35
                );
                const s3 = toScreen(node.anchor.x + 0.3, node.anchor.y + node.depth + 0.3, -0.35);
                sctx.beginPath();
                sctx.moveTo(s0.x, s0.y);
                sctx.lineTo(s1.x, s1.y);
                sctx.lineTo(s2.x, s2.y);
                sctx.lineTo(s3.x, s3.y);
                sctx.closePath();
                sctx.fillStyle = "rgba(15, 23, 42, 0.07)";
                sctx.fill();

                for (const prim of prims) {
                  if (isDynamicNodePrim(prim)) continue;
                  renderNodePrimitive(sctx, prim, 0, 0, false, staticHits);
                }
                if (nodeDimmed) {
                  sctx.restore();
                }
              }

              renderFloorCaptions(sctx);

              // Idle off-grid external client/peer cables (active/flowing ones animate on dynamic layer)
              for (const cable of externalCables) {
                if (cable.flow !== "idle") continue;
                renderOneExternalCable(sctx, cable, staticHits);
              }

              // Non-calling model tags
              for (const mt of modelTags) {
                if (mt.status === "calling") continue;
                renderOneModelTag(sctx, mt, staticHits);
              }

              // Non-pulsing badges
              renderIsoBadges(sctx, false);

              renderActionChips(sctx, staticHits);
            }
            sl = {
              canvas: off,
              scene: sc,
              targetW,
              targetH,
              dpr,
              panX: cam.panX,
              panY: cam.panY,
              zoom: cam.zoom,
              hoveredId: hoveredIdRef.current,
              activeRouteId,
              traceHighlight: activeTrace,
              hitRegions: staticHits,
            };
            staticLayerRef.current = sl;
          }

          // 1 single GPU blit for the entire static scene!
          ctx.setTransform(1, 0, 0, 1, 0, 0);
          ctx.drawImage(sl.canvas, 0, 0);
          ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

          for (const h of sl.hitRegions) hitRegions.push(h);

          // Draw ONLY the tiny dynamic overlay items on top!
          for (const cable of externalCables) {
            if (cable.flow === "idle") continue;
            renderOneExternalCable(ctx, cable, hitRegions);
          }

          for (const conn of connectors) {
            if ((conn.visibility ?? "always") !== "always") continue;
            if (!conn.animated) continue;
            const a = toScreen(conn.from.x, conn.from.y, conn.from.z);
            const b = toScreen(conn.to.x, conn.to.y, conn.to.z);
            if (activeTrace) {
              ctx.save();
              ctx.globalAlpha = 0.2;
              drawConnectorArrow(ctx, a, b, conn.color, conn.dashed, true, now);
              ctx.restore();
            } else {
              drawConnectorArrow(ctx, a, b, conn.color, conn.dashed, true, now);
            }
          }

          if (activeRoute) {
            const targetNode = nodeMap.get(activeRoute.target_node_id);
            if (targetNode) {
              const pulse = 0.5 + 0.5 * Math.sin(now * 0.006);
              const pad = 0.65 + pulse * 0.35;
              const h0 = toScreen(targetNode.anchor.x - pad, targetNode.anchor.y - pad, 0.08);
              const h1 = toScreen(
                targetNode.anchor.x + targetNode.width + pad,
                targetNode.anchor.y - pad,
                0.08
              );
              const h2 = toScreen(
                targetNode.anchor.x + targetNode.width + pad,
                targetNode.anchor.y + targetNode.depth + pad,
                0.08
              );
              const h3 = toScreen(
                targetNode.anchor.x - pad,
                targetNode.anchor.y + targetNode.depth + pad,
                0.08
              );
              ctx.save();
              ctx.beginPath();
              ctx.moveTo(h0.x, h0.y);
              ctx.lineTo(h1.x, h1.y);
              ctx.lineTo(h2.x, h2.y);
              ctx.lineTo(h3.x, h3.y);
              ctx.closePath();
              ctx.globalAlpha = 0.14 + pulse * 0.12;
              ctx.fillStyle = activeRoute.color;
              ctx.fill();
              ctx.globalAlpha = 0.75 + pulse * 0.25;
              ctx.strokeStyle = activeRoute.color;
              ctx.lineWidth = 2.6;
              ctx.stroke();
              ctx.restore();
            }
          }

          if (activeTrace) {
            for (const node of cache.sortedNodes) {
              if (isTraceNodeHighlighted(node.node_id)) {
                drawTraceHalo(ctx, node, 0, 0);
              }
            }
          }

          for (const node of cache.sortedNodes) {
            const prims = byNode.get(node.node_id);
            if (!prims) continue;
            const nodeDimmed = activeTrace !== null && !isTraceNodeHighlighted(node.node_id);
            if (nodeDimmed) {
              ctx.save();
              ctx.globalAlpha = 0.17;
            }
            for (const prim of prims) {
              if (!isDynamicNodePrim(prim)) continue;
              renderNodePrimitive(ctx, prim, 0, 0, false, hitRegions);
            }
            if (nodeDimmed) {
              ctx.restore();
            }
          }

          anyDynamicConnectorAnimating = renderDynamicConnectors(ctx);

          for (const route of visibleRoutes) {
            if (route.id === activeRouteId) continue;
            if (!shouldShowRouteArc(route, false)) continue;
            renderOneRoute(ctx, route, false, hitRegions);
          }
          if (activeRoute && shouldShowRouteArc(activeRoute, true)) {
            renderOneRoute(ctx, activeRoute, true, hitRegions);
          }

          for (const mt of modelTags) {
            if (mt.status !== "calling") continue;
            renderOneModelTag(ctx, mt, hitRegions);
          }
        } else {
          // Direct full-pass path during node dragging or short 550ms/1800ms drop-in/edit springs
          ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
          ctx.fillStyle = "#fafaf9";
          ctx.fillRect(0, 0, W, H);
          paintBatchedGrid(ctx);

          // Ghost Isometric Snap Footprint preview BEFORE mouse-up using true aggregate group bounds!
          if (activeDrag?.nodeInfo) {
            const ni = activeDrag.nodeInfo;
            const step = sc.snap_step > 0 ? sc.snap_step : 1;
            const sx = Math.round((ni.anchor.x + dragIsoDelta.x) / step) * step;
            const sy = Math.round((ni.anchor.y + dragIsoDelta.y) / step) * step;
            const shiftX = sx - ni.anchor.x;
            const shiftY = sy - ni.anchor.y;
            const nb = ni.bounds ?? {
              min_x: ni.anchor.x,
              min_y: ni.anchor.y,
              min_z: 0,
              max_x: ni.anchor.x + ni.width,
              max_y: ni.anchor.y + ni.depth,
              max_z: 1,
            };
            const gMinX = nb.min_x + shiftX;
            const gMaxX = nb.max_x + shiftX;
            const gMinY = nb.min_y + shiftY;
            const gMaxY = nb.max_y + shiftY;

            const overlapsOther = sc.nodes.some((other) => {
              if (other.node_id === ni.node_id) return false;
              const ob = other.bounds ?? {
                min_x: other.anchor.x,
                min_y: other.anchor.y,
                min_z: 0,
                max_x: other.anchor.x + other.width,
                max_y: other.anchor.y + other.depth,
                max_z: 1,
              };
              return gMinX < ob.max_x && gMaxX > ob.min_x && gMinY < ob.max_y && gMaxY > ob.min_y;
            });

            const c0 = toScreen(gMinX, gMinY, 0);
            const c1 = toScreen(gMaxX, gMinY, 0);
            const c2 = toScreen(gMaxX, gMaxY, 0);
            const c3 = toScreen(gMinX, gMaxY, 0);

            ctx.save();
            ctx.beginPath();
            ctx.moveTo(c0.x, c0.y);
            ctx.lineTo(c1.x, c1.y);
            ctx.lineTo(c2.x, c2.y);
            ctx.lineTo(c3.x, c3.y);
            ctx.closePath();
            ctx.fillStyle = overlapsOther
              ? "rgba(220, 38, 38, 0.14)"
              : "rgba(37, 99, 235, 0.11)";
            ctx.fill();
            ctx.setLineDash([6, 4]);
            ctx.strokeStyle = overlapsOther ? "#dc2626" : "#2563eb";
            ctx.lineWidth = 2;
            ctx.stroke();

            ctx.setLineDash([]);
            const tag = overlapsOther ? `overlap · snap (${sx}, ${sy})` : `snap (${sx}, ${sy})`;
            const tagFont = "600 11px ui-monospace, SFMono-Regular, Menlo, monospace";
            const tw = measureTextCached(ctx, tagFont, tag) + 12;
            ctx.fillStyle = overlapsOther ? "#b91c1c" : "#1d4ed8";
            roundRect(ctx, c3.x - 4, c3.y + 6, tw, 20, 6);
            ctx.fill();
            ctx.font = tagFont;
            ctx.fillStyle = "#ffffff";
            ctx.fillText(tag, c3.x + 2, c3.y + 19);
            ctx.restore();
          }

          const sortedNodes = activeDrag
            ? [...sc.nodes].sort((a, b) => {
                const ax =
                  a.anchor.x + (activeDrag.nodeId === a.node_id ? dragIsoDelta.x : 0);
                const ay =
                  a.anchor.y + (activeDrag.nodeId === a.node_id ? dragIsoDelta.y : 0);
                const bx =
                  b.anchor.x + (activeDrag.nodeId === b.node_id ? dragIsoDelta.x : 0);
                const by =
                  b.anchor.y + (activeDrag.nodeId === b.node_id ? dragIsoDelta.y : 0);
                return ax + ay - (bx + by);
              })
            : cache.sortedNodes;

          for (const conn of connectors) {
            if ((conn.visibility ?? "always") !== "always") continue;
            const a = toScreen(conn.from.x, conn.from.y, conn.from.z);
            const b = toScreen(conn.to.x, conn.to.y, conn.to.z);
            if (activeTrace) {
              ctx.save();
              ctx.globalAlpha = 0.2;
              drawConnectorArrow(ctx, a, b, conn.color, conn.dashed, conn.animated, now);
              ctx.restore();
            } else {
              drawConnectorArrow(ctx, a, b, conn.color, conn.dashed, conn.animated, now);
            }
          }

          for (const cable of externalCables) {
            renderOneExternalCable(ctx, cable, hitRegions);
          }

          // Floor conveyor belts drawn underneath nodes, docks & parcels
          renderBeltRuns(ctx, hitRegions);

          for (const node of sortedNodes) {
            const prims = byNode.get(node.node_id);
            if (!prims) continue;

            const isDragged = activeDrag?.nodeId === node.node_id;
            const ox = isDragged ? dragIsoDelta.x : 0;
            const oy = isDragged ? dragIsoDelta.y : 0;
            const isRouteTarget = activeRoute?.target_node_id === node.node_id;
            const nodeDimmed = activeTrace !== null && !isTraceNodeHighlighted(node.node_id);

            if (activeTrace !== null && !nodeDimmed) {
              drawTraceHalo(ctx, node, ox, oy);
            }
            if (nodeDimmed) {
              ctx.save();
              ctx.globalAlpha = 0.17;
            }

            const s0 = toScreen(node.anchor.x + ox + 0.3, node.anchor.y + oy + 0.3, -0.35);
            const s1 = toScreen(
              node.anchor.x + ox + node.width + 0.3,
              node.anchor.y + oy + 0.3,
              -0.35
            );
            const s2 = toScreen(
              node.anchor.x + ox + node.width + 0.3,
              node.anchor.y + oy + node.depth + 0.3,
              -0.35
            );
            const s3 = toScreen(
              node.anchor.x + ox + 0.3,
              node.anchor.y + oy + node.depth + 0.3,
              -0.35
            );
            ctx.save();
            ctx.beginPath();
            ctx.moveTo(s0.x, s0.y);
            ctx.lineTo(s1.x, s1.y);
            ctx.lineTo(s2.x, s2.y);
            ctx.lineTo(s3.x, s3.y);
            ctx.closePath();
            ctx.fillStyle = isDragged ? "rgba(15, 23, 42, 0.14)" : "rgba(15, 23, 42, 0.07)";
            ctx.fill();

            if (isRouteTarget && activeRoute) {
              const pulse = 0.5 + 0.5 * Math.sin(now * 0.006);
              const pad = 0.65 + pulse * 0.35;
              const h0 = toScreen(node.anchor.x + ox - pad, node.anchor.y + oy - pad, 0.08);
              const h1 = toScreen(
                node.anchor.x + ox + node.width + pad,
                node.anchor.y + oy - pad,
                0.08
              );
              const h2 = toScreen(
                node.anchor.x + ox + node.width + pad,
                node.anchor.y + oy + node.depth + pad,
                0.08
              );
              const h3 = toScreen(
                node.anchor.x + ox - pad,
                node.anchor.y + oy + node.depth + pad,
                0.08
              );
              ctx.beginPath();
              ctx.moveTo(h0.x, h0.y);
              ctx.lineTo(h1.x, h1.y);
              ctx.lineTo(h2.x, h2.y);
              ctx.lineTo(h3.x, h3.y);
              ctx.closePath();
              ctx.globalAlpha = 0.14 + pulse * 0.12;
              ctx.fillStyle = activeRoute.color;
              ctx.fill();
              ctx.globalAlpha = 0.75 + pulse * 0.25;
              ctx.strokeStyle = activeRoute.color;
              ctx.lineWidth = 2.6;
              ctx.stroke();
            }
            ctx.restore();

            for (const prim of prims) {
              renderNodePrimitive(ctx, prim, ox, oy, isDragged, hitRegions);
            }
            if (nodeDimmed) {
              ctx.restore();
            }
          }

          // Physical routed clause blocks riding trunk -> splitter -> branch -> dock -> factory entry
          renderConveyorParcels(ctx, hitRegions);

          renderFloorCaptions(ctx);

          anyDynamicConnectorAnimating = renderDynamicConnectors(ctx);

          for (const route of visibleRoutes) {
            if (route.id === activeRouteId) continue;
            if (!shouldShowRouteArc(route, false)) continue;
            renderOneRoute(ctx, route, false, hitRegions);
          }
          if (activeRoute && shouldShowRouteArc(activeRoute, true)) {
            renderOneRoute(ctx, activeRoute, true, hitRegions);
          }

          for (const mt of modelTags) {
            renderOneModelTag(ctx, mt, hitRegions);
          }

          renderIsoBadges(ctx, false);

          renderActionChips(ctx, hitRegions);
        }

        // Overhead Composable Context / Law Wires (`contexts_hub` -> Project Managers, Builder Bays,
        // Specialist Agents, and System Ops). Hidden by default to keep the factory map crisp and
        // uncluttered; revealed immediately when hovering a specific law/context slab, hovering or
        // pinning `contexts_hub`, hovering or pinning any target LLM building, or spotlighting a
        // context piece from the building's Context Deck / Contexts panel.
        let anyContextWireVisible = false;
        const hoveredPieceForBeam = activeContextPieceRef.current;
        if (contextWires.length > 0) {
          const pieceContextId =
            hoveredPieceForBeam?.origin_kind === "composable_context"
              ? hoveredPieceForBeam.id
              : null;
          const activeContextId =
            pieceContextId ?? hoveredContextIdRef.current ?? highlightedContextIdRef.current;
          const contextsHubActive =
            hoveredNodeIdRef.current === "contexts_hub" ||
            pinnedNodeIdRef.current === "contexts_hub";
          const targetHoverNode = hoveredNodeIdRef.current;
          const targetPinnedNode = pinnedNodeIdRef.current;
          const orderedWires = activeContextId
            ? contextWires.filter((w) => w.context_id === activeContextId)
            : contextsHubActive
              ? contextWires
              : targetHoverNode || targetPinnedNode
                ? contextWires.filter(
                    (w) =>
                      (targetHoverNode && w.to_node_id === targetHoverNode) ||
                      (targetPinnedNode && w.to_node_id === targetPinnedNode)
                  )
                : [];
          anyContextWireVisible = orderedWires.length > 0;

          for (const wire of orderedWires) {
            const fromDx = activeDrag?.nodeId === wire.from_node_id ? dragIsoDelta.x : 0;
            const fromDy = activeDrag?.nodeId === wire.from_node_id ? dragIsoDelta.y : 0;
            const toDx = activeDrag?.nodeId === wire.to_node_id ? dragIsoDelta.x : 0;
            const toDy = activeDrag?.nodeId === wire.to_node_id ? dragIsoDelta.y : 0;
            const fromZLift = activeDrag?.nodeId === wire.from_node_id ? 0.5 : 0;
            const toZLift = activeDrag?.nodeId === wire.to_node_id ? 0.5 : 0;

            const fx = wire.from.x + fromDx;
            const fy = wire.from.y + fromDy;
            const fz = wire.from.z + fromZLift;
            const tx = wire.to.x + toDx;
            const ty = wire.to.y + toDy;
            const tz = wire.to.z + toZLift;

            // Role-aware 3D arch separation so parallel wires to the same project (PM vs Builder)
            // fan into two distinct ribbons instead of stacking on top of each other.
            const roleLift =
              wire.target_role === "builder"
                ? 8.8
                : wire.target_role === "system_ops"
                  ? 7.2
                  : wire.target_role === "specialist"
                    ? 6.2
                    : 4.8;
            const roleLateralX =
              wire.target_role === "builder"
                ? 3.2
                : wire.target_role === "project_manager"
                  ? -1.6
                  : 0;
            const archLift = roleLift + (wire.elevated ? 1.8 : 0);

            const p0 = toScreen(fx, fy, fz);
            const p2 = toScreen(tx, ty, tz);
            const p1 = toScreen(
              (fx + tx) * 0.5 + roleLateralX,
              (fy + ty) * 0.5,
              Math.max(fz, tz) + archLift
            );

            const isWireHovered = hoveredIdRef.current === wire.id;
            const isSpotlighted = activeContextId !== null && wire.context_id === activeContextId;
            const isBareHubOverview =
              contextsHubActive && activeContextId === null && !isWireHovered;
            const isDimmed =
              isBareHubOverview ||
              (activeContextId !== null && wire.context_id !== activeContextId) ||
              (activeTrace !== null && !isTraceNodeHighlighted(wire.to_node_id));

            const wireHits = drawContextWire(
              ctx,
              p0,
              p1,
              p2,
              wire,
              now,
              cam.zoom,
              isWireHovered,
              isSpotlighted,
              isDimmed
            );
            for (const poly of wireHits) {
              hitRegions.push({
                id: wire.id,
                nodeId: "",
                polygon: poly,
                inspect: wire.inspect,
                accent: wire.color,
                contextId: wire.context_id,
              });
            }
          }
        }

        // Live 3D Context Origin Beam: when hovering/pinning any context piece inside an LLM
        // building's Context Pieces deck, trace an animated glowing arc from the exact origin
        // station (`contexts_hub`, `history`, `global`, `cluster_mesh`, `agent_hall`, `project:N`,
        // etc.) directly into the inspected building (or pulse a crate beacon when built-in!).
        if (hoveredPieceForBeam && pinnedNodeIdRef.current && sceneRef.current) {
          const curScene = sceneRef.current;
          const dstNode = findSceneNode(curScene.nodes, pinnedNodeIdRef.current);
          const resolvedSrcId = resolveSourceIsoNodeId(
            hoveredPieceForBeam.source_node_id,
            curScene
          );
          const srcNode = resolvedSrcId ? findSceneNode(curScene.nodes, resolvedSrcId) : undefined;
          const pieceStyle = getContextOriginStyle(hoveredPieceForBeam);
          if (dstNode) {
            anyContextWireVisible = true;
            const dstDx = activeDrag?.nodeId === dstNode.node_id ? dragIsoDelta.x : 0;
            const dstDy = activeDrag?.nodeId === dstNode.node_id ? dragIsoDelta.y : 0;
            const dstPt = toScreen(
              dstNode.anchor.x + dstNode.width * 0.5 + dstDx,
              dstNode.anchor.y + dstNode.depth * 0.5 + dstDy,
              dstNode.anchor.z + 4.4
            );
            const pulse = 0.55 + 0.45 * Math.sin(now * 0.007);

            if (srcNode && srcNode.node_id !== dstNode.node_id) {
              const srcDx = activeDrag?.nodeId === srcNode.node_id ? dragIsoDelta.x : 0;
              const srcDy = activeDrag?.nodeId === srcNode.node_id ? dragIsoDelta.y : 0;
              const srcIsoX = srcNode.anchor.x + srcNode.width * 0.5 + srcDx;
              const srcIsoY = srcNode.anchor.y + srcNode.depth * 0.5 + srcDy;
              const dstIsoX = dstNode.anchor.x + dstNode.width * 0.5 + dstDx;
              const dstIsoY = dstNode.anchor.y + dstNode.depth * 0.5 + dstDy;
              const srcPt = toScreen(srcIsoX, srcIsoY, srcNode.anchor.z + 4.4);
              const ctrlPt = toScreen(
                (srcIsoX + dstIsoX) * 0.5,
                (srcIsoY + dstIsoY) * 0.5,
                Math.max(srcNode.anchor.z, dstNode.anchor.z) + 12.5
              );

              ctx.save();
              ctx.lineCap = "round";
              ctx.strokeStyle = pieceStyle.color;
              ctx.globalAlpha = 0.28 + 0.18 * pulse;
              ctx.lineWidth = Math.max(5, 8 * cam.zoom);
              ctx.beginPath();
              ctx.moveTo(srcPt.x, srcPt.y);
              ctx.quadraticCurveTo(ctrlPt.x, ctrlPt.y, dstPt.x, dstPt.y);
              ctx.stroke();

              ctx.globalAlpha = 0.96;
              ctx.lineWidth = Math.max(2.2, 3.0 * cam.zoom);
              ctx.setLineDash([8, 6]);
              ctx.lineDashOffset = -(now * 0.045);
              ctx.beginPath();
              ctx.moveTo(srcPt.x, srcPt.y);
              ctx.quadraticCurveTo(ctrlPt.x, ctrlPt.y, dstPt.x, dstPt.y);
              ctx.stroke();
              ctx.setLineDash([]);

              // Animated glowing packet riding from origin -> LLM building
              const t = (now * 0.00075) % 1;
              const inv = 1 - t;
              const bx = inv * inv * srcPt.x + 2 * inv * t * ctrlPt.x + t * t * dstPt.x;
              const by = inv * inv * srcPt.y + 2 * inv * t * ctrlPt.y + t * t * dstPt.y;
              ctx.fillStyle = "#ffffff";
              ctx.beginPath();
              ctx.arc(bx, by, Math.max(3.5, 4.8 * cam.zoom), 0, Math.PI * 2);
              ctx.fill();
              ctx.strokeStyle = pieceStyle.color;
              ctx.lineWidth = 2;
              ctx.stroke();

              // Floating origin label on curve apex
              const apexX = 0.25 * srcPt.x + 0.5 * ctrlPt.x + 0.25 * dstPt.x;
              const apexY = 0.25 * srcPt.y + 0.5 * ctrlPt.y + 0.25 * dstPt.y - 10;
              const beamTag = `FROM: ${pieceStyle.label}`;
              ctx.font = `700 ${Math.max(10, Math.min(13, 11 * cam.zoom))}px ui-sans-serif, system-ui, sans-serif`;
              const tw = ctx.measureText(beamTag).width;
              roundRect(ctx, apexX - tw * 0.5 - 8, apexY - 10, tw + 16, 20, 10);
              ctx.fillStyle = pieceStyle.color;
              ctx.fill();
              ctx.fillStyle = "#ffffff";
              ctx.textAlign = "center";
              ctx.textBaseline = "middle";
              ctx.fillText(beamTag, apexX, apexY);
              ctx.restore();
            } else {
              // Built-in / local crate prompt: pulse a crisp halo beacon right over the building
              ctx.save();
              ctx.strokeStyle = pieceStyle.color;
              ctx.globalAlpha = 0.55 + 0.35 * pulse;
              ctx.lineWidth = Math.max(2.5, 3.2 * cam.zoom);
              ctx.beginPath();
              ctx.arc(dstPt.x, dstPt.y, (14 + pulse * 7) * Math.max(0.7, cam.zoom), 0, Math.PI * 2);
              ctx.stroke();
              const tag = `${pieceStyle.shortTag}: ${pieceStyle.label}`;
              ctx.font = `700 ${Math.max(10, Math.min(13, 11 * cam.zoom))}px ui-sans-serif, system-ui, sans-serif`;
              const tw = ctx.measureText(tag).width;
              roundRect(ctx, dstPt.x - tw * 0.5 - 8, dstPt.y - 28, tw + 16, 20, 10);
              ctx.fillStyle = pieceStyle.color;
              ctx.globalAlpha = 0.96;
              ctx.fill();
              ctx.fillStyle = "#ffffff";
              ctx.textAlign = "center";
              ctx.textBaseline = "middle";
              ctx.fillText(tag, dstPt.x, dstPt.y - 18);
              ctx.restore();
            }
          }
        }

        // Animated 3D File Edit Beams from Builder Cube -> modified File slab (or folded ancestor folder!).
        // Only show while fresh (~3.5s) or when hovering/pinning/tracing either endpoint so stale
        // laser arcs do not linger across the canvas at rest.
        let anyBeamAnimating = false;
        const activeBeamIds = new Set<string>();
        for (const beam of fileEditBeams) {
          activeBeamIds.add(beam.id);
          if (!beamLaunchAtRef.current.has(beam.id)) {
            beamLaunchAtRef.current.set(beam.id, now);
          }
          const beamAge = now - (beamLaunchAtRef.current.get(beam.id) ?? now);
          const beamFocused =
            (activeHoverNode !== null &&
              (beam.from_node_id === activeHoverNode || beam.to_node_id === activeHoverNode)) ||
            (activePinnedNode !== null &&
              (beam.from_node_id === activePinnedNode || beam.to_node_id === activePinnedNode));
          const beamTraced =
            activeTrace !== null &&
            (isTraceNodeHighlighted(beam.from_node_id) ||
              isTraceNodeHighlighted(beam.to_node_id));
          if (beamAge >= 3500 && !beamFocused && !beamTraced) {
            continue;
          }
          if (beamAge < 3500 || beamFocused) {
            anyBeamAnimating = true;
          }
          const fromDx = activeDrag?.nodeId === beam.from_node_id ? dragIsoDelta.x : 0;
          const fromDy = activeDrag?.nodeId === beam.from_node_id ? dragIsoDelta.y : 0;
          const toDx = activeDrag?.nodeId === beam.to_node_id ? dragIsoDelta.x : 0;
          const toDy = activeDrag?.nodeId === beam.to_node_id ? dragIsoDelta.y : 0;
          const p0 = toScreen(beam.from.x + fromDx, beam.from.y + fromDy, beam.from.z);
          const p2 = toScreen(beam.to.x + toDx, beam.to.y + toDy, beam.to.z);
          const midX = (beam.from.x + fromDx + beam.to.x + toDx) * 0.5;
          const midY = (beam.from.y + fromDy + beam.to.y + toDy) * 0.5;
          const midZ = Math.max(beam.from.z, beam.to.z) + 6.4;
          const p1 = toScreen(midX, midY, midZ);
          const beamDimmed =
            activeTrace !== null &&
            !isTraceNodeHighlighted(beam.from_node_id) &&
            !isTraceNodeHighlighted(beam.to_node_id);
          if (beamDimmed) {
            ctx.save();
            ctx.globalAlpha = 0.14;
          }
          drawFileEditBeam(ctx, p0, p1, p2, beam, now, beamAge, cam.zoom, beamFocused);
          if (beamDimmed) {
            ctx.restore();
          }
        }
        for (const id of Array.from(beamLaunchAtRef.current.keys())) {
          if (!activeBeamIds.has(id)) {
            beamLaunchAtRef.current.delete(id);
          }
        }

        // Live Anvil Packet Courier Bots (Global Scheduler & Shared Agent Hall -> Project Docking Pads)
        let anyCourierAnimating = false;
        const courierAtlas = getLoadedCourierAtlasSync();
        const courierMissions = sceneRef.current?.courier_missions ?? [];
        if (courierAtlas && courierMissions.length > 0) {
          const liveMissionKeys = new Set<string>();
          for (const mission of courierMissions) {
            liveMissionKeys.add(`${mission.id}@${mission.event_tick}`);
            const evaluated = evaluateCourierMission(
              mission,
              now,
              courierLaunchAtRef.current,
              courierAtlas,
              motionMode
            );
            if (evaluated.activeMotion) {
              anyCourierAnimating = true;
            }
            const courierDimmed =
              activeTrace !== null &&
              !isTraceNodeHighlighted(`project:${mission.project_id}`) &&
              !isTraceNodeHighlighted(
                mission.source_kind === "scheduler" ? "scheduler" : "agent_hall"
              );
            if (courierDimmed) {
              ctx.save();
              ctx.globalAlpha = 0.16;
            }
            drawLiveCourierSprite(ctx, toScreen, evaluated, courierAtlas, cam.zoom);
            if (courierDimmed) {
              ctx.restore();
            }
          }
          for (const key of Array.from(courierLaunchAtRef.current.keys())) {
            if (!liveMissionKeys.has(key)) {
              courierLaunchAtRef.current.delete(key);
            }
          }
        }

        // Pulsing notification badges on top
        renderIsoBadges(ctx, true);

        hitRegionsRef.current = hitRegions;

        // Only continue rAF loop when something is actively animating or being dragged!
        const hasBriskMotion =
          isDraggingNow ||
          anySpringActive ||
          anyBeamAnimating ||
          anyCourierAnimating ||
          anyRouteTraveling ||
          (anyParcelMoving && !showcaseState && motionMode !== "off");
        lastThrottleMs = hasBriskMotion ? 16 : 48;
        const keepAnimating =
          hasBriskMotion ||
          anyContextWireVisible ||
          anyDynamicConnectorAnimating ||
          cache.hasAnimatedPrimitives ||
          activeRoute !== null ||
          activeTrace !== null;
        if (keepAnimating) {
          scheduleDraw(false);
        }
      };

      scheduleDraw(true);
      return () => {
        if (rafId !== 0) window.cancelAnimationFrame(rafId);
        ro?.disconnect();
      };
    }, []);

    // Hit-test helper (prefer top-most interactive/inspectable region so decorative trims never swallow clicks!)
    const hitTest = useCallback((clientX: number, clientY: number): HitRegion | null => {
      const el = containerRef.current;
      if (!el) return null;
      const rect = el.getBoundingClientRect();
      const px = clientX - rect.left;
      const py = clientY - rect.top;
      const regions = hitRegionsRef.current;
      let fallbackDecorative: HitRegion | null = null;
      for (let i = regions.length - 1; i >= 0; i--) {
        const reg = regions[i];
        if (!pointInPoly(px, py, reg.polygon)) continue;
        if (reg.inspect || reg.isoAction || reg.routeId || reg.contextId) {
          return reg;
        }
        if (!fallbackDecorative) {
          fallbackDecorative = reg;
        }
      }
      return fallbackDecorative;
    }, []);

    const handlePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
      const sc = sceneRef.current;
      if (!sc) return;

      activePointersRef.current.set(e.pointerId, { x: e.clientX, y: e.clientY });
      (e.currentTarget as HTMLDivElement).setPointerCapture(e.pointerId);

      // Two-finger touch pinch-to-zoom + simultaneous pan
      if (activePointersRef.current.size >= 2) {
        const pts = Array.from(activePointersRef.current.values());
        const dist = Math.max(10, Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y));
        const el = containerRef.current;
        const rect = el ? el.getBoundingClientRect() : { left: 0, top: 0 };
        pinchRef.current = {
          startDist: dist,
          startZoom: cameraRef.current.zoom,
          startMidX: (pts[0].x + pts[1].x) * 0.5 - rect.left,
          startMidY: (pts[0].y + pts[1].y) * 0.5 - rect.top,
          startPanX: cameraRef.current.panX,
          startPanY: cameraRef.current.panY,
        };
        dragRef.current = null;
        setHovered(null);
        return;
      }

      const hit = !spaceHeldRef.current && e.button === 0 ? hitTest(e.clientX, e.clientY) : null;
      if (hit?.isoAction?.noDrag) {
        if (!hit.isoAction.disabled && onIsoAction) {
          onIsoAction({
            action: hit.isoAction.action,
            projectId: hit.isoAction.projectId,
            workerId: hit.isoAction.workerId,
            path: hit.isoAction.path,
            worktreePath: hit.isoAction.worktreePath,
            wtMeta: hit.wtMeta,
          });
        }
        return;
      }
      const nodeInfo = hit ? sc.nodes.find((n) => n.node_id === hit.nodeId) : undefined;

      if (!panOnly && hit && nodeInfo && e.button === 0 && !spaceHeldRef.current) {
        dragRef.current = {
          mode: "node",
          startClientX: e.clientX,
          startClientY: e.clientY,
          startPanX: cameraRef.current.panX,
          startPanY: cameraRef.current.panY,
          nodeId: nodeInfo.node_id,
          nodeInfo,
          worldDx: 0,
          worldDy: 0,
          moved: false,
        };
        setCursorStyle("grabbing");
        setHovered(null);
      } else {
        dragRef.current = {
          mode: "pan",
          startClientX: e.clientX,
          startClientY: e.clientY,
          startPanX: cameraRef.current.panX,
          startPanY: cameraRef.current.panY,
          worldDx: 0,
          worldDy: 0,
          moved: false,
        };
        setCursorStyle("grabbing");
      }

      requestRenderRef.current();
    };

    const handlePointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
      if (activePointersRef.current.has(e.pointerId)) {
        activePointersRef.current.set(e.pointerId, { x: e.clientX, y: e.clientY });
      }

      const pinch = pinchRef.current;
      if (pinch && activePointersRef.current.size >= 2) {
        const pts = Array.from(activePointersRef.current.values());
        const dist = Math.max(10, Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y));
        const el = containerRef.current;
        const rect = el ? el.getBoundingClientRect() : { left: 0, top: 0 };
        const midX = (pts[0].x + pts[1].x) * 0.5 - rect.left;
        const midY = (pts[0].y + pts[1].y) * 0.5 - rect.top;
        const nextZoom = Math.max(0.12, Math.min(2.4, pinch.startZoom * (dist / pinch.startDist)));
        const wx = (pinch.startMidX - pinch.startPanX) / pinch.startZoom;
        const wy = (pinch.startMidY - pinch.startPanY) / pinch.startZoom;
        cameraRef.current = {
          zoom: nextZoom,
          panX: midX - wx * nextZoom,
          panY: midY - wy * nextZoom,
        };
        setZoomPct(Math.round(nextZoom * 100));
        requestRenderRef.current();
        return;
      }

      const drag = dragRef.current;
      if (drag) {
        const dx = e.clientX - drag.startClientX;
        const dy = e.clientY - drag.startClientY;
        if (Math.abs(dx) > 3 || Math.abs(dy) > 3) drag.moved = true;

        if (drag.mode === "pan") {
          cameraRef.current.panX = drag.startPanX + dx;
          cameraRef.current.panY = drag.startPanY + dy;
        } else {
          drag.worldDx = dx / cameraRef.current.zoom;
          drag.worldDy = dy / cameraRef.current.zoom;
        }
        requestRenderRef.current();
        return;
      }

      // Hover hit-testing (keeps interactive FS folder/file hover cards stable so user can click Open in Editor!)
      if (hoverCardEnteredRef.current) return;
      // Controls laid over the canvas hide the building beneath them from the pointer.
      if (e.target !== canvasRef.current) {
        setCursorStyle("default");
        clearHover();
        return;
      }
      const hit = hitTest(e.clientX, e.clientY);
      const prevHoverId = hoveredIdRef.current;
      const prevRouteId = hoveredRouteIdRef.current;
      const prevContextId = hoveredContextIdRef.current;
      const prevNodeId = hoveredNodeIdRef.current;
      hoveredIdRef.current = hit?.id ?? null;
      hoveredRouteIdRef.current = hit?.routeId ?? null;
      hoveredContextIdRef.current = hit?.contextId ?? null;
      hoveredNodeIdRef.current = hit?.nodeId ?? null;
      if (
        hoveredIdRef.current !== prevHoverId ||
        hoveredRouteIdRef.current !== prevRouteId ||
        hoveredContextIdRef.current !== prevContextId ||
        hoveredNodeIdRef.current !== prevNodeId
      ) {
        requestRenderRef.current();
      }
      if ((hit?.fsMeta || hit?.wtMeta) && hit.inspect) {
        cancelHoverClose();
        setCursorStyle((c) => (c === "pointer" ? c : "pointer"));
        // Anchor steady next to the FS/Worktree prism's right edge so the card never runs away from the cursor!
        let maxX = -Infinity;
        let minY = Infinity;
        for (const pt of hit.polygon) {
          if (pt.x > maxX) maxX = pt.x;
          if (pt.y < minY) minY = pt.y;
        }
        const cur = hoveredRef.current;
        if (!cur || cur.id !== hit.id) {
          setHovered({
            id: hit.id,
            info: hit.inspect,
            clientX: e.clientX,
            clientY: e.clientY,
            anchorX: maxX + 10,
            anchorY: minY - 8,
            fsMeta: hit.fsMeta,
            wtMeta: hit.wtMeta,
          });
        }
      } else if (hit?.isoAction && !hit.isoAction.disabled) {
        cancelHoverClose();
        setCursorStyle((c) => (c === "pointer" ? c : "pointer"));
        if (hit.inspect) {
          setHovered({
            id: hit.id,
            info: hit.inspect,
            clientX: e.clientX,
            clientY: e.clientY,
          });
        } else if (hoveredRef.current?.fsMeta || hoveredRef.current?.wtMeta) {
          scheduleHoverClose();
        } else {
          setHovered(null);
        }
      } else if (hit?.inspect) {
        // If user is moving across the FS plinth toward the interactive hover card, give the grace period
        if ((hoveredRef.current?.fsMeta || hoveredRef.current?.wtMeta) && hit.nodeId.startsWith("fs:")) {
          setCursorStyle((c) => (c === "grab" ? c : "grab"));
          scheduleHoverClose();
        } else {
          cancelHoverClose();
          setCursorStyle((c) => (c === "pointer" ? c : "pointer"));
          setHovered({
            id: hit.id,
            info: hit.inspect,
            clientX: e.clientX,
            clientY: e.clientY,
          });
        }
      } else if (hit) {
        setCursorStyle((c) => (c === "grab" ? c : "grab"));
        if (hoveredRef.current?.fsMeta || hoveredRef.current?.wtMeta) {
          scheduleHoverClose();
        } else {
          setHovered(null);
        }
      } else {
        setCursorStyle((c) => (c === "default" ? c : "default"));
        if (hoveredRef.current?.fsMeta || hoveredRef.current?.wtMeta) {
          scheduleHoverClose();
        } else {
          setHovered(null);
        }
      }
    };

    const handlePointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
      activePointersRef.current.delete(e.pointerId);
      if (activePointersRef.current.size < 2 && pinchRef.current) {
        pinchRef.current = null;
        if (activePointersRef.current.size === 1) {
          const [remaining] = Array.from(activePointersRef.current.values());
          dragRef.current = {
            mode: "pan",
            startClientX: remaining.x,
            startClientY: remaining.y,
            startPanX: cameraRef.current.panX,
            startPanY: cameraRef.current.panY,
            worldDx: 0,
            worldDy: 0,
            moved: true,
          };
          return;
        }
      }

      const drag = dragRef.current;
      dragRef.current = null;
      setCursorStyle("default");
      requestRenderRef.current();

      if (!drag) return;
      if (drag.mode === "node" && drag.nodeId) {
        if (drag.moved && (Math.abs(drag.worldDx) > 2 || Math.abs(drag.worldDy) > 2)) {
          onSnapNode(drag.nodeId, drag.worldDx, drag.worldDy);
        } else {
          // Click without drag -> fire isoAction (stage worktree / fold folder / open diff) or select route, else pin hovered item!
          const hit = hitTest(e.clientX, e.clientY);
          if (hit?.isoAction && !hit.isoAction.disabled && onIsoAction) {
            onIsoAction({
              action: hit.isoAction.action,
              projectId: hit.isoAction.projectId,
              workerId: hit.isoAction.workerId,
              path: hit.isoAction.path,
              worktreePath: hit.isoAction.worktreePath,
              wtMeta: hit.wtMeta,
            });
            setPinned(null);
            setPinnedModelTargetId(null);
          } else if (hit?.routeId && onSelectRoute) {
            onSelectRoute(hit.routeId);
            setPinned(null);
            setPinnedModelTargetId(null);
          } else if (hit?.contextId) {
            if (onSelectContext) {
              onSelectContext(
                highlightedContextIdRef.current === hit.contextId ? null : hit.contextId
              );
            }
            if (hit.inspect) {
              pinHitInspect(hit);
            }
          } else if (hit?.inspect) {
            pinHitInspect(hit);
          }
        }
      } else if (!drag.moved) {
        const hit = hitTest(e.clientX, e.clientY);
        if (hit?.isoAction && !hit.isoAction.disabled && onIsoAction) {
          onIsoAction({
            action: hit.isoAction.action,
            projectId: hit.isoAction.projectId,
            workerId: hit.isoAction.workerId,
            path: hit.isoAction.path,
            worktreePath: hit.isoAction.worktreePath,
            wtMeta: hit.wtMeta,
          });
          setPinned(null);
          setPinnedModelTargetId(null);
        } else if (hit?.routeId && onSelectRoute) {
          onSelectRoute(hit.routeId);
          setPinned(null);
          setPinnedModelTargetId(null);
        } else if (hit?.contextId) {
          if (onSelectContext) {
            onSelectContext(
              highlightedContextIdRef.current === hit.contextId ? null : hit.contextId
            );
          }
          if (hit.inspect) {
            pinHitInspect(hit);
          }
        } else if (hit?.inspect) {
          pinHitInspect(hit);
        } else {
          if (onSelectContext && highlightedContextIdRef.current) {
            onSelectContext(null);
          }
          setPinned(null);
          setPinnedNodeId(null);
          setPinnedPrimId(null);
          setPinnedModelTargetId(null);
        }
      }
    };

    const handlePointerCancel = (e: React.PointerEvent<HTMLDivElement>) => {
      activePointersRef.current.delete(e.pointerId);
      if (activePointersRef.current.size < 2) {
        pinchRef.current = null;
      }
      if (activePointersRef.current.size === 0) {
        dragRef.current = null;
        setCursorStyle("default");
      }
    };

    const handleWheel = (e: React.WheelEvent<HTMLDivElement>) => {
      e.preventDefault();
      const el = containerRef.current;
      if (!el) return;
      const cam = cameraRef.current;

      // In always-on Live Iso mode, plain scrolling pans smoothly across the isometric world;
      // Ctrl/Cmd+scroll (or trackpad pinch) zooms anchored under the pointer.
      const shouldPan =
        (panOnly && !e.ctrlKey && !e.metaKey) ||
        (!panOnly && (e.shiftKey || (!e.ctrlKey && !e.metaKey && Math.abs(e.deltaX) > Math.abs(e.deltaY) * 0.4 && Math.abs(e.deltaX) > 2)));

      if (shouldPan) {
        const scale = e.deltaMode === 1 ? 28 : 1;
        cameraRef.current = {
          ...cam,
          panX: cam.panX - e.deltaX * scale,
          panY: cam.panY - e.deltaY * scale,
        };
        requestRenderRef.current();
        return;
      }

      const rect = el.getBoundingClientRect();
      const mx = e.clientX - rect.left;
      const my = e.clientY - rect.top;

      const factor = e.deltaY < 0 ? 1.1 : 0.91;
      const nextZoom = Math.max(0.12, Math.min(2.4, cam.zoom * factor));
      const wx = (mx - cam.panX) / cam.zoom;
      const wy = (my - cam.panY) / cam.zoom;
      cameraRef.current = {
        zoom: nextZoom,
        panX: mx - wx * nextZoom,
        panY: my - wy * nextZoom,
      };
      setZoomPct(Math.round(nextZoom * 100));
      requestRenderRef.current();
    };

    // Position floating tooltip cleanly inside the viewport pane
    const isInteractiveHover = Boolean(hovered?.fsMeta || hovered?.wtMeta);
    const tooltipPos = (() => {
      if (!hovered || !containerRef.current) return null;
      const rect = containerRef.current.getBoundingClientRect();
      const rx = hovered.anchorX !== undefined ? hovered.anchorX : hovered.clientX - rect.left + 16;
      const ry = hovered.anchorY !== undefined ? hovered.anchorY : hovered.clientY - rect.top - 12;
      const cardW = isInteractiveHover ? 326 : 296;
      const cardH = hovered.wtMeta ? 285 : hovered.fsMeta ? 235 : 190;
      const left = Math.min(Math.max(12, rx), Math.max(12, rect.width - cardW - 12));
      const top = Math.min(Math.max(12, ry), Math.max(12, rect.height - cardH));
      return { left, top };
    })();

    // A card for a building near the zoom and Mats controls moves up to sit above them.
    const hoverCardRef = useRef<HTMLDivElement | null>(null);
    useLayoutEffect(() => {
      const card = hoverCardRef.current;
      const footer = footerControlsRef.current;
      if (!card || !footer || !tooltipPos) return;
      card.style.top = `${tooltipPos.top}px`;
      const box = card.getBoundingClientRect();
      const covered = Array.from(footer.children, (el) => el.getBoundingClientRect()).filter(
        (r) => r.left < box.right && r.right > box.left && r.top < box.bottom && r.bottom > box.top
      );
      if (covered.length === 0) return;
      const lift = box.bottom - Math.min(...covered.map((r) => r.top)) + 8;
      card.style.top = `${Math.max(12, tooltipPos.top - lift)}px`;
    });

    return (
      <div
        ref={containerRef}
        className="iso-viewport"
        style={{ cursor: cursorStyle }}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={handlePointerUp}
        onPointerCancel={handlePointerCancel}
        onPointerLeave={clearHover}
        onWheel={handleWheel}
      >
        <canvas
          ref={canvasRef}
          className="iso-canvas"
          tabIndex={0}
          role="region"
          aria-label="Anvil 3D Factory Canvas"
          onKeyDown={(e) => {
            if (e.metaKey || e.ctrlKey || e.altKey) return;
            if (e.key === "+" || e.key === "=") {
              e.preventDefault();
              zoomBy(1.18);
            } else if (e.key === "-") {
              e.preventDefault();
              zoomBy(0.85);
            } else if (e.key === "0") {
              e.preventDefault();
              fitView();
            }
          }}
        />

        {traceHighlight && (
          <div
            className="iso-trace-banner"
            onPointerDown={(e) => e.stopPropagation()}
            onWheel={(e) => e.stopPropagation()}
          >
            <span className="iso-trace-dot" />
            <span className="iso-trace-label">
              Tracing: <strong>{traceHighlight.label || traceHighlight.messageId || "Message"}</strong>
              {traceHighlight.nodeIds.length > 0 && (
                <> · {traceHighlight.nodeIds.length} buildings</>
              )}
            </span>
            {onClearTraceHighlight && (
              <button
                type="button"
                className="iso-trace-clear"
                onClick={onClearTraceHighlight}
              >
                Clear Trace
              </button>
            )}
          </div>
        )}

        {onShowAllProjects &&
          Boolean(scene?.all_projects?.length) &&
          scene!.all_projects!.every((p) => p.hidden) && (
            <div
              className="empty-floor-callout"
              role="status"
              onPointerDown={(e) => e.stopPropagation()}
            >
              <strong>All project mats are hidden</strong>
              <span>Projects are still running and tracked live.</span>
              <button type="button" onClick={() => onShowAllProjects()}>
                Show all mats
              </button>
            </div>
          )}

        {/* Subtle bottom-left zoom, gesture & project mat visibility bar */}
        <div
          ref={footerControlsRef}
          className={`viewport-footer-controls ${matsFloat ? "mats-float" : ""}`}
          onPointerDown={(e) => e.stopPropagation()}
          onWheel={(e) => e.stopPropagation()}
        >
          <div className="zoom-pill">
            <button type="button" onClick={() => zoomBy(0.85)} title="Zoom out" aria-label="Zoom out">
              −
            </button>
            <span>{zoomPct}%</span>
            <button type="button" onClick={() => zoomBy(1.18)} title="Zoom in" aria-label="Zoom in">
              +
            </button>
            <button type="button" onClick={fitView} title="Fit scene" aria-label="Fit scene">
              Fit
            </button>
          </div>

          {scene &&
            scene.all_projects &&
            scene.all_projects.length > 1 &&
            (onToggleProjectHidden || onFocusOnlyProject || onShowAllProjects) && (() => {
              const allProjs = scene.all_projects;
              const hiddenCount = allProjs.filter((p) => p.hidden).length;
              const visibleCount = allProjs.length - hiddenCount;
              const soloProjectId =
                visibleCount === 1 && hiddenCount > 0
                  ? allProjs.find((p) => !p.hidden)?.id ?? null
                  : null;
              return (
                <div
                  className={`project-mats-bar ${hiddenCount > 0 ? "filtered" : ""}`}
                  role="group"
                  aria-label="Factory mats"
                >
                  <button
                    type="button"
                    className="project-mats-toggle"
                    onClick={() => setMatsBarCollapsed((v) => !v)}
                    aria-expanded={!matsBarCollapsed}
                    title={
                      matsBarCollapsed
                        ? "Expand project mat visibility controls"
                        : "Collapse project mat visibility controls"
                    }
                  >
                    <span className="project-mats-title">{splitPane ? "Factory mats" : "Mats"}</span>
                    <span className="project-mats-count">
                      {visibleCount}/{allProjs.length}
                    </span>
                    <span className="project-mats-chevron">{matsBarCollapsed ? "▸" : "▾"}</span>
                  </button>

                  {!matsBarCollapsed && (
                    <div className="project-mats-chips">
                      {allProjs.map((proj) => {
                        const isSolo = soloProjectId === proj.id;
                        const chipLabel = (
                          <>
                            <span
                              className={`project-mat-dot ${proj.active && !proj.hidden ? "active" : ""}`}
                              style={{
                                background: proj.hidden ? "transparent" : proj.accent,
                                borderColor: proj.accent,
                              }}
                            />
                            <span className="project-mat-name">{proj.name}</span>
                            {proj.queued_count > 0 && (
                              <span className="project-mat-q">+{proj.queued_count}</span>
                            )}
                          </>
                        );
                        return (
                          <div
                            key={proj.id}
                            className={`project-mat-chip ${proj.hidden ? "hidden-mat" : "visible-mat"} ${isSolo ? "solo-mat" : ""} ${inspectedProjectId === proj.id ? "inspected-mat" : ""}`}
                          >
                            {onInspectProject ? (
                              <button
                                type="button"
                                className="project-mat-chip-main"
                                onClick={() => onInspectProject(proj.id, proj.node_id)}
                                aria-label={splitPane ? `Focus ${proj.name} in Factory` : `Inspect ${proj.name}`}
                                aria-pressed={inspectedProjectId === proj.id}
                                title={
                                  splitPane
                                    ? `Focus ${proj.name} in the Factory pane`
                                    : `Inspect ${proj.name} in the Execution Dock`
                                }
                              >
                                {chipLabel}
                              </button>
                            ) : (
                              <span className="project-mat-chip-main">{chipLabel}</span>
                            )}
                            {onToggleProjectHidden && (
                              <button
                                type="button"
                                className="project-mat-eye-btn"
                                onClick={() => onToggleProjectHidden(proj.id)}
                                aria-pressed={!proj.hidden}
                                aria-label={`Show ${proj.name} mat on Factory`}
                                title={`${proj.hidden ? "Show" : "Hide"} ${proj.name} mat on Factory`}
                              >
                                <EyeIcon off={proj.hidden} />
                              </button>
                            )}
                            {onFocusOnlyProject && (
                              <button
                                type="button"
                                className={`project-mat-solo-btn ${isSolo ? "active" : ""}`}
                                onClick={() => {
                                  if (isSolo) {
                                    onShowAllProjects?.();
                                  } else {
                                    onFocusOnlyProject(proj.id, proj.node_id);
                                  }
                                }}
                                title={
                                  isSolo
                                    ? "Show all project mats"
                                    : `Focus only on "${proj.name}" (hide other mats visually)`
                                }
                                aria-label={
                                  isSolo
                                    ? "Show all project mats"
                                    : `Focus only on ${proj.name}`
                                }
                              >
                                ◎
                              </button>
                            )}
                          </div>
                        );
                      })}
                      {hiddenCount > 0 && onShowAllProjects && (
                        <button
                          type="button"
                          className="project-mats-show-all"
                          onClick={() => onShowAllProjects()}
                          title="Show all hidden project mats"
                        >
                          Show all
                        </button>
                      )}
                    </div>
                  )}
                </div>
              );
            })()}
        </div>

        {/* Floating Hover Inspector Tooltip (interactive when hovering an FS node or Worktree slab!) */}
        {hovered && tooltipPos && (
          <div
            ref={hoverCardRef}
            className={`iso-tooltip ${isInteractiveHover ? "interactive" : ""}`}
            style={{
              left: tooltipPos.left,
              top: tooltipPos.top,
              borderTopColor: hovered.info.accent,
            }}
            onPointerEnter={() => {
              if (isInteractiveHover) {
                hoverCardEnteredRef.current = true;
                cancelHoverClose();
              }
            }}
            onPointerLeave={() => {
              if (isInteractiveHover) {
                hoverCardEnteredRef.current = false;
                scheduleHoverClose(140);
              }
            }}
            onPointerDown={(e) => {
              if (isInteractiveHover) e.stopPropagation();
            }}
            onPointerUp={(e) => {
              if (isInteractiveHover) e.stopPropagation();
            }}
            onWheel={(e) => {
              if (isInteractiveHover) e.stopPropagation();
            }}
          >
            <div className="iso-tooltip-head">
              <strong>{hovered.info.title}</strong>
              <span
                className="iso-tooltip-badge"
                style={{ background: hovered.info.accent }}
              >
                {hovered.info.badge}
              </span>
            </div>
            {hovered.info.subtitle && (
              <div className="iso-tooltip-sub">{hovered.info.subtitle}</div>
            )}
            {hovered.info.body && (
              <div className="iso-tooltip-body">{hovered.info.body}</div>
            )}
            {hovered.info.fields && hovered.info.fields.length > 0 && (
              <div className="iso-tooltip-fields">
                {hovered.info.fields.map(([k, v]) => (
                  <div className="iso-tooltip-field" key={k}>
                    <span>{k}</span>
                    <strong>{v}</strong>
                  </div>
                ))}
              </div>
            )}
            {canEditBuildingModels && buildingModelIndex.byPrim.has(hovered.id) && (
              <div className="iso-tooltip-model-hint">
                Click building or model pill to switch model
              </div>
            )}
            {hovered.fsMeta && onIsoAction && (
              <div className="iso-tooltip-actions">
                <button
                  className="iso-tooltip-btn primary"
                  onClick={() => {
                    onIsoAction({
                      action: "fs_open_editor",
                      projectId: hovered.fsMeta!.projectId,
                      workerId: hovered.fsMeta!.workerId,
                      path: hovered.fsMeta!.path,
                      worktreePath: hovered.fsMeta!.worktreePath,
                      editor: preferredEditor,
                    });
                    hoverCardEnteredRef.current = false;
                    setHovered(null);
                  }}
                  title={`Open ${hovered.fsMeta.path || hovered.fsMeta.projectId + "/"} in editor`}
                >
                  Open in Editor
                </button>
                {editors.length > 0 && onChangePreferredEditor && (
                  <select
                    className="iso-tooltip-editor-select"
                    value={preferredEditor}
                    onChange={(e) => onChangePreferredEditor(e.target.value)}
                    title="Choose editor to open files & folders in"
                    aria-label="Choose editor"
                  >
                    <option value="auto">Auto ({editors[0].label})</option>
                    {editors.map((ed) => (
                      <option key={ed.id} value={ed.id}>
                        {ed.label}
                      </option>
                    ))}
                  </select>
                )}
                {hovered.fsMeta.isDir ? (
                  <button
                    className="iso-tooltip-btn"
                    onClick={() => {
                      onIsoAction({
                        action: "fs_toggle_folder",
                        projectId: hovered.fsMeta!.projectId,
                        workerId: hovered.fsMeta!.workerId,
                        path: hovered.fsMeta!.path,
                        worktreePath: hovered.fsMeta!.worktreePath,
                      });
                      hoverCardEnteredRef.current = false;
                      setHovered(null);
                    }}
                  >
                    {hovered.fsMeta.folded ? "Unfold" : "Fold"}
                  </button>
                ) : (
                  <button
                    className="iso-tooltip-btn"
                    onClick={() => {
                      onIsoAction({
                        action: "fs_open_diff",
                        projectId: hovered.fsMeta!.projectId,
                        workerId: hovered.fsMeta!.workerId,
                        path: hovered.fsMeta!.path,
                        worktreePath: hovered.fsMeta!.worktreePath,
                      });
                      hoverCardEnteredRef.current = false;
                      setHovered(null);
                    }}
                  >
                    Visual Diff
                  </button>
                )}
              </div>
            )}
            {hovered.wtMeta && onIsoAction && (
              <div className="iso-tooltip-actions">
                <button
                  className="iso-tooltip-btn primary"
                  disabled={hovered.wtMeta.isActiveWorkspace || hovered.wtMeta.isPrunable}
                  onClick={() => {
                    onIsoAction({
                      action: "wt_checkout",
                      projectId: hovered.wtMeta!.projectId,
                      worktreePath: hovered.wtMeta!.path,
                      wtMeta: hovered.wtMeta,
                    });
                    hoverCardEnteredRef.current = false;
                    setHovered(null);
                  }}
                  title={
                    hovered.wtMeta.isActiveWorkspace
                      ? "This worktree is already checked out as the active git ws"
                      : hovered.wtMeta.isPrunable
                        ? "Worktree directory is missing on disk"
                        : `Switch ${hovered.wtMeta.projectId}'s active workspace to ${hovered.wtMeta.branch ?? hovered.wtMeta.label}`
                  }
                >
                  {hovered.wtMeta.isActiveWorkspace ? "Checked Out ✓" : "Checkout"}
                </button>
                {!hovered.wtMeta.isStaged && !hovered.wtMeta.isPrunable && (
                  <button
                    className="iso-tooltip-btn"
                    onClick={() => {
                      onIsoAction({
                        action: "wt_stage",
                        projectId: hovered.wtMeta!.projectId,
                        workerId: hovered.wtMeta!.workerId,
                        worktreePath: hovered.wtMeta!.path,
                        wtMeta: hovered.wtMeta,
                      });
                      hoverCardEnteredRef.current = false;
                      setHovered(null);
                    }}
                    title="Display this worktree's filesystem tree on the FS Island stage"
                  >
                    Stage Tree
                  </button>
                )}
                {!hovered.wtMeta.isMain && !hovered.wtMeta.isPrunable && (
                  <button
                    className="iso-tooltip-btn"
                    onClick={() => {
                      onIsoAction({
                        action: "wt_consolidate",
                        projectId: hovered.wtMeta!.projectId,
                        worktreePath: hovered.wtMeta!.path,
                        wtMeta: hovered.wtMeta,
                      });
                      hoverCardEnteredRef.current = false;
                      setHovered(null);
                    }}
                    title={`Ask Project Manager to safely backup, merge/rebase ${hovered.wtMeta.branch ?? hovered.wtMeta.label} into main, verify tests, and remove this linked worktree`}
                  >
                    Consolidate → main
                  </button>
                )}
                {!hovered.wtMeta.isPrunable && (
                  <button
                    className="iso-tooltip-btn"
                    onClick={() => {
                      onIsoAction({
                        action: "wt_open_editor",
                        projectId: hovered.wtMeta!.projectId,
                        path: "",
                        worktreePath: hovered.wtMeta!.path,
                        editor: preferredEditor,
                        wtMeta: hovered.wtMeta,
                      });
                      hoverCardEnteredRef.current = false;
                      setHovered(null);
                    }}
                    title={`Open worktree ${hovered.wtMeta.path} in editor`}
                  >
                    Open in Editor
                  </button>
                )}
                {editors.length > 0 && onChangePreferredEditor && !hovered.wtMeta.isPrunable && (
                  <select
                    className="iso-tooltip-editor-select"
                    value={preferredEditor}
                    onChange={(e) => onChangePreferredEditor(e.target.value)}
                    title="Choose editor to open worktree in"
                    aria-label="Choose editor"
                  >
                    <option value="auto">Auto ({editors[0].label})</option>
                    {editors.map((ed) => (
                      <option key={ed.id} value={ed.id}>
                        {ed.label}
                      </option>
                    ))}
                  </select>
                )}
                <button
                  className="iso-tooltip-btn danger"
                  disabled={hovered.wtMeta.isMain}
                  onClick={() => {
                    onIsoAction({
                      action: "wt_delete_prompt",
                      projectId: hovered.wtMeta!.projectId,
                      worktreePath: hovered.wtMeta!.path,
                      wtMeta: hovered.wtMeta,
                    });
                    hoverCardEnteredRef.current = false;
                    setHovered(null);
                  }}
                  title={
                    hovered.wtMeta.isMain
                      ? "Primary (main) worktree cannot be deleted"
                      : hovered.wtMeta.isPrunable
                        ? "Prune missing worktree metadata (asks confirmation)"
                        : "Delete this git worktree (asks confirmation)"
                  }
                >
                  {hovered.wtMeta.isPrunable ? "Prune…" : "Delete…"}
                </button>
              </div>
            )}
          </div>
        )}

        {/* Click-Pinned Bottom-Left Inspector & Building Game Menu Card */}
        {pinned && (
          <div
            className="pinned-inspector"
            style={{ borderLeftColor: pinned.accent }}
            onPointerDown={(e) => e.stopPropagation()}
            onWheel={(e) => e.stopPropagation()}
          >
            <div className="iso-tooltip-head">
              <strong>{pinned.title}</strong>
              <div className="row">
                <span
                  className="iso-tooltip-badge"
                  style={{ background: pinned.accent }}
                >
                  {pinned.badge}
                </span>
                <button
                  className="pin-close"
                  onClick={() => {
                    setPinned(null);
                    setPinnedNodeId(null);
                    setPinnedPrimId(null);
                    setPinnedModelTargetId(null);
                  }}
                  title="Close (Esc)"
                >
                  ×
                </button>
              </div>
            </div>
            {pinned.subtitle && <div className="iso-tooltip-sub">{pinned.subtitle}</div>}
            {pinned.body && <div className="iso-tooltip-body">{pinned.body}</div>}
            {pinned.fields && pinned.fields.length > 0 && (
              <div className="iso-tooltip-fields">
                {pinned.fields.map(([k, v]) => {
                  const displayVal =
                    k === "Model" && activeBuildingModelTarget
                      ? activeBuildingModelTarget.current_model
                      : k === "Harness" && activeBuildingModelTarget?.harness
                        ? activeBuildingModelTarget.harness
                        : v;
                  return (
                    <div className="iso-tooltip-field" key={k}>
                      <span>{k}</span>
                      <strong>{displayVal}</strong>
                    </div>
                  );
                })}
              </div>
            )}
            {activeBuildingModelTarget && onUpdateBuildingModel && (
              <div className="building-model-menu">
                <div className="building-model-menu-head">
                  <span>
                    {activeBuildingModelTarget.kind === "builder"
                      ? "Builder Harness & Model"
                      : "Building AI Model"}
                  </span>
                  <span>
                    {activeBuildingModelTarget.is_override ? "CUSTOM" : "DEFAULT"}
                  </span>
                </div>

                {activeBuildingModelTarget.kind === "builder" && (
                  <div className="building-model-pill-row">
                    {BUILDER_HARNESS_OPTIONS.map((h) => {
                      const isActive = draftHarness === h;
                      return (
                        <button
                          key={h}
                          type="button"
                          className={`building-model-chip harness-chip ${isActive ? "active" : ""}`}
                          disabled={!canEditBuildingModels || savingBuildingModel}
                          onClick={() => {
                            setDraftHarness(h);
                            const nextDef = builderDefaultModelByHarness[h] ?? "";
                            setDraftModel(nextDef);
                            void submitBuildingModelUpdate(
                              activeBuildingModelTarget,
                              nextDef,
                              h
                            );
                          }}
                          title={`Switch builder harness to ${h} (${builderDefaultModelByHarness[h]})`}
                        >
                          {h}
                        </button>
                      );
                    })}
                  </div>
                )}

                <div className="building-model-pill-row">
                  {(activeBuildingModelTarget.kind === "builder"
                    ? builderModelPresets[draftHarness] ?? []
                    : llmBuildingModelPresets
                  ).map((preset) => {
                    const currentCompared =
                      draftHarness === "master"
                        ? stripMasterAccessSuffix(activeBuildingModelTarget.current_model)
                        : activeBuildingModelTarget.current_model;
                    const isCurrent =
                      currentCompared === preset.model &&
                      (activeBuildingModelTarget.kind !== "builder" ||
                        (activeBuildingModelTarget.harness ?? "pi") === draftHarness);
                    return (
                      <button
                        key={preset.model}
                        type="button"
                        className={`building-model-chip ${isCurrent ? "active" : ""}`}
                        disabled={!canEditBuildingModels || savingBuildingModel}
                        onClick={() => {
                          const nextModel =
                            draftHarness === "master"
                              ? applyMasterAccessChoice(
                                  preset.model,
                                  extractMasterAccessChoice(draftModel)
                                )
                              : preset.model;
                          setDraftModel(nextModel);
                          void submitBuildingModelUpdate(
                            activeBuildingModelTarget,
                            nextModel,
                            activeBuildingModelTarget.kind === "builder"
                              ? draftHarness
                              : undefined
                          );
                        }}
                        title={`Set model to ${preset.model}`}
                      >
                        {preset.label}
                      </button>
                    );
                  })}
                  {activeBuildingModelTarget.kind !== "builder" &&
                    activeBuildingModelTarget.is_override && (
                      <button
                        type="button"
                        className="building-model-chip"
                        disabled={!canEditBuildingModels || savingBuildingModel}
                        onClick={() => {
                          setDraftModel(activeBuildingModelTarget.default_model ?? "");
                          void submitBuildingModelUpdate(activeBuildingModelTarget, null);
                        }}
                        title={`Reset to control-plane default (${activeBuildingModelTarget.default_model ?? "default"})`}
                      >
                        Reset Default
                      </button>
                    )}
                </div>

                {activeBuildingModelTarget.kind === "builder" && draftHarness === "master" && (
                  <div className="building-model-pill-row">
                    {MASTER_ACCESS_CHOICES.map((choice) => {
                      const activeChoice = extractMasterAccessChoice(draftModel);
                      const isActive = activeChoice === choice.value;
                      return (
                        <button
                          key={choice.value}
                          type="button"
                          className={`building-model-chip ${isActive ? "active" : ""}`}
                          disabled={!canEditBuildingModels || savingBuildingModel}
                          title={choice.title}
                          onClick={() => {
                            const nextSpec = applyMasterAccessChoice(draftModel, choice.value);
                            setDraftModel(nextSpec);
                            void submitBuildingModelUpdate(
                              activeBuildingModelTarget,
                              nextSpec,
                              "master"
                            );
                          }}
                        >
                          {choice.label}
                        </button>
                      );
                    })}
                  </div>
                )}

                <form
                  className="building-model-custom-row"
                  onSubmit={(ev) => {
                    ev.preventDefault();
                    const trimmed = draftModel.trim();
                    if (!trimmed && activeBuildingModelTarget.kind === "builder") return;
                    void submitBuildingModelUpdate(
                      activeBuildingModelTarget,
                      trimmed || null,
                      activeBuildingModelTarget.kind === "builder"
                        ? draftHarness
                        : undefined
                    );
                  }}
                >
                  <input
                    className="building-model-input"
                    type="text"
                    value={draftModel}
                    disabled={!canEditBuildingModels || savingBuildingModel}
                    placeholder={
                      activeBuildingModelTarget.kind === "builder"
                        ? draftHarness === "master"
                          ? "master:model -> sub:model (e.g. agy:gemini-4-neon-high -> codex:gpt-6.3-astra)"
                          : "provider/model (e.g. google-ai-ultra/gemini-4-neon:high)"
                        : "model ID (or local/<ollama-model>)"
                    }
                    onChange={(ev) => setDraftModel(ev.target.value)}
                  />
                  <button
                    type="submit"
                    className="iso-tooltip-btn primary"
                    disabled={
                      !canEditBuildingModels ||
                      savingBuildingModel ||
                      (activeBuildingModelTarget.kind === "builder" && !draftModel.trim())
                    }
                  >
                    {savingBuildingModel ? "…" : "Apply"}
                  </button>
                </form>
              </div>
            )}
            {pinnedContextQuery && (
              <div className="building-context-deck">
                <div className="building-context-deck-head">
                  <span>
                    Context Pieces &amp; System Prompts{" "}
                    {pinnedContextReport ? `(${pinnedContextPieces.length})` : ""}
                  </span>
                  <span className="building-context-deck-tok">
                    {pinnedContextLoading
                      ? "loading…"
                      : pinnedContextReport
                        ? `~${pinnedContextReport.token_breakdown.total_estimated_tokens.toLocaleString()} tok`
                        : "—"}
                  </span>
                </div>
                {pinnedContextPieces.length > 0 ? (
                  <div className="building-context-chip-grid">
                    {pinnedContextPieces.map((piece) => {
                      const st = getContextOriginStyle(piece);
                      const isActive = activeContextPiece?.id === piece.id;
                      const isLocked = lockedContextPiece?.id === piece.id;
                      const isSys = isSystemPromptPiece(piece);
                      return (
                        <button
                          key={piece.id}
                          type="button"
                          className={`building-context-chip ${isActive ? "active" : ""} ${isSys ? "sys" : ""}`}
                          style={{
                            borderColor: isActive ? st.color : st.border,
                            background: isActive ? st.bg : undefined,
                          }}
                          onMouseEnter={() => setHoveredContextPiece(piece)}
                          onMouseLeave={() =>
                            setHoveredContextPiece((cur) => (cur?.id === piece.id ? null : cur))
                          }
                          onFocus={() => setHoveredContextPiece(piece)}
                          onClick={() =>
                            setLockedContextPiece((cur) => (cur?.id === piece.id ? null : piece))
                          }
                          title={`From: ${st.label}${piece.origin_location ? ` (${piece.origin_location})` : ""} — click to lock & view full verbatim text`}
                        >
                          <span
                            className="building-context-chip-tag"
                            style={{ background: st.color }}
                          >
                            {st.shortTag}
                          </span>
                          <span className="building-context-chip-title">{piece.title}</span>
                          {isLocked && <span className="building-context-chip-pin">📌</span>}
                        </button>
                      );
                    })}
                  </div>
                ) : (
                  !pinnedContextLoading && (
                    <div className="building-context-empty">
                      No active context items reported for this building.
                    </div>
                  )
                )}
                {activeContextPiece && (() => {
                  const st = getContextOriginStyle(activeContextPiece);
                  const verbatim =
                    activeContextPiece.full_content ?? activeContextPiece.preview ?? "";
                  const isLocked = lockedContextPiece?.id === activeContextPiece.id;
                  return (
                    <div
                      className="building-context-popover"
                      style={{ borderLeftColor: st.color }}
                    >
                      <div className="building-context-popover-head">
                        <span
                          className="building-context-chip-tag"
                          style={{ background: st.color }}
                        >
                          {st.label}
                        </span>
                        <strong>{activeContextPiece.title}</strong>
                        <span className="building-context-popover-meta">
                          {activeContextPiece.chars.toLocaleString()} ch · ~
                          {activeContextPiece.estimated_tokens.toLocaleString()} tok
                        </span>
                        {verbatim && (
                          <button
                            type="button"
                            className="iso-tooltip-btn"
                            style={{ padding: "2px 6px", fontSize: 10 }}
                            onClick={() => {
                              void navigator.clipboard?.writeText(verbatim);
                              setCopiedContextPieceId(activeContextPiece.id);
                              window.setTimeout(
                                () =>
                                  setCopiedContextPieceId((id) =>
                                    id === activeContextPiece.id ? null : id
                                  ),
                                1500
                              );
                            }}
                          >
                            {copiedContextPieceId === activeContextPiece.id ? "Copied ✓" : "Copy"}
                          </button>
                        )}
                        {isLocked && (
                          <button
                            type="button"
                            className="pin-close"
                            onClick={() => setLockedContextPiece(null)}
                            title="Unlock popover"
                          >
                            ×
                          </button>
                        )}
                      </div>
                      <div className="building-context-provenance-grid">
                        <div>
                          <span>Where from:</span>{" "}
                          <code>
                            {activeContextPiece.origin_location || activeContextPiece.source}
                          </code>
                        </div>
                        {activeContextPiece.injection_channel && (
                          <div>
                            <span>Injected via:</span>{" "}
                            <code>{activeContextPiece.injection_channel}</code>
                          </div>
                        )}
                        <div>
                          <span>Why included:</span>{" "}
                          <InlineCodeText text={activeContextPiece.selection_reason} />
                        </div>
                      </div>
                      {verbatim && (
                        <pre className="building-context-verbatim">{verbatim}</pre>
                      )}
                      {!isLocked && (
                        <div className="building-context-hint">
                          Click chip to lock popover &amp; scroll full verbatim text
                        </div>
                      )}
                    </div>
                  );
                })()}
              </div>
            )}
            {pinnedNodeId && (onInspectBuilding || onInspectBuildingContext || onOpenAgentCockpit || onOpenIntervention || onOpenCapacity || onFocusOnlyProject || onToggleProjectHidden) && (() => {
              const allProjs = scene?.all_projects ?? [];
              const pinnedProject =
                allProjs.length > 1
                  ? allProjs.find(
                      (p) =>
                        p.node_id === pinnedNodeId ||
                        pinnedNodeId === `project:${p.id}` ||
                        pinnedNodeId === `proj:${p.id}` ||
                        pinnedNodeId === `fs:${p.id}` ||
                        pinnedNodeId.startsWith(`fs:${p.id}@`)
                    ) ?? null
                  : null;
              const hiddenCount = allProjs.filter((p) => p.hidden).length;
              const pinnedIsSolo =
                Boolean(pinnedProject) &&
                !pinnedProject!.hidden &&
                hiddenCount === allProjs.length - 1;
              return (
              <div className="pinned-workbench-actions">
                {onOpenAgentCockpit && (
                  <button
                    type="button"
                    className="iso-tooltip-btn fd-iso-cockpit-trigger"
                    onClick={() => onOpenAgentCockpit(pinnedNodeId)}
                    title="Open Forge Deck Agent Game Menu (Loadout, Live Context, Hot-Configurable Prompts, Switchboard & Efficiency Architect)"
                  >
                    ⚡ Agent Game Menu
                  </button>
                )}
                {onInspectBuilding && (
                  <button
                    type="button"
                    className="iso-tooltip-btn primary"
                    onClick={() =>
                      onInspectBuilding(pinnedNodeId, pinnedPrimId ?? pinnedNodeId, pinned)
                    }
                  >
                    Execution Debugger
                  </button>
                )}
                {onInspectBuildingContext && pinnedContextQuery && (
                  <button
                    type="button"
                    className="iso-tooltip-btn"
                    onClick={() =>
                      onInspectBuildingContext(pinnedNodeId, pinnedPrimId ?? pinnedNodeId, pinned)
                    }
                    title="Open full Context & System Prompt Breakdown in Debugger"
                  >
                    Prompts &amp; Context
                  </button>
                )}
                {pinnedProject && onFocusOnlyProject && (
                  <button
                    type="button"
                    className="iso-tooltip-btn"
                    onClick={() => {
                      if (pinnedIsSolo) {
                        onShowAllProjects?.();
                      } else {
                        onFocusOnlyProject(pinnedProject.id, pinnedProject.node_id);
                      }
                    }}
                    title={
                      pinnedIsSolo
                        ? "Restore all hidden project mats"
                        : `Hide all other project mats and focus on ${pinnedProject.name}`
                    }
                  >
                    {pinnedIsSolo ? "Show All Mats" : "Focus Only Mat"}
                  </button>
                )}
                {pinnedProject && onToggleProjectHidden && !pinnedProject.hidden && (
                  <button
                    type="button"
                    className="iso-tooltip-btn"
                    onClick={() => {
                      onToggleProjectHidden(pinnedProject.id);
                      setPinned(null);
                      setPinnedNodeId(null);
                      setPinnedPrimId(null);
                      setPinnedModelTargetId(null);
                    }}
                    title={`Hide "${pinnedProject.name}" mat visually (live tracking continues)`}
                  >
                    Hide Mat
                  </button>
                )}
                {onOpenIntervention &&
                  (pinnedNodeId.startsWith("project:") ||
                    pinnedNodeId.startsWith("proj:") ||
                    pinnedNodeId.startsWith("fs:") ||
                    pinnedNodeId === "lane_ops" ||
                    pinnedNodeId === "system_ops" ||
                    pinnedNodeId === "belt" ||
                    pinnedNodeId === "agent_hall" ||
                    pinnedNodeId === "goal_director" ||
                    pinnedNodeId === "quota_strategist" ||
                    pinnedNodeId === "scheduler") && (
                    <button
                      type="button"
                      className="iso-tooltip-btn"
                      onClick={() => onOpenIntervention(pinnedNodeId, pinned)}
                    >
                      Live Intervene
                    </button>
                  )}
                {onOpenCapacity && pinnedNodeId === "cluster_mesh" && (
                  <button
                    type="button"
                    className="iso-tooltip-btn"
                    onClick={onOpenCapacity}
                  >
                    Cluster Resources
                  </button>
                )}
              </div>
              );
            })()}
          </div>
        )}
      </div>
    );
  }
);

function roundRect(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number
) {
  const rr = Math.min(r, w * 0.5, h * 0.5);
  ctx.beginPath();
  ctx.moveTo(x + rr, y);
  ctx.arcTo(x + w, y, x + w, y + h, rr);
  ctx.arcTo(x + w, y + h, x, y + h, rr);
  ctx.arcTo(x, y + h, x, y, rr);
  ctx.arcTo(x, y, x + w, y, rr);
  ctx.closePath();
}

function drawFace(
  ctx: CanvasRenderingContext2D,
  pts: Pt[],
  fill: string,
  stroke: string,
  lineWidth: number,
  dashed: boolean
) {
  ctx.beginPath();
  ctx.moveTo(pts[0].x, pts[0].y);
  for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i].x, pts[i].y);
  ctx.closePath();
  ctx.fillStyle = fill;
  ctx.fill();
  if (dashed) ctx.setLineDash([4, 3]);
  ctx.strokeStyle = stroke;
  ctx.lineWidth = lineWidth;
  ctx.lineJoin = "round";
  ctx.stroke();
  if (dashed) ctx.setLineDash([]);
}

function drawIsoBox(
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => Pt,
  x: number,
  y: number,
  z: number,
  w: number,
  d: number,
  h: number,
  pal: PaletteStyle,
  opacity: number,
  dashed: boolean,
  struck: boolean,
  faceLabel: string | undefined,
  isHovered: boolean,
  zoom: number
): Pt[] {
  const p100 = toScreen(x + w, y, z);
  const p110 = toScreen(x + w, y + d, z);
  const p010 = toScreen(x, y + d, z);

  const p001 = toScreen(x, y, z + h);
  const p101 = toScreen(x + w, y, z + h);
  const p111 = toScreen(x + w, y + d, z + h);
  const p011 = toScreen(x, y + d, z + h);

  ctx.save();
  ctx.globalAlpha *= opacity;
  const lw = isHovered ? 2.1 : 1.25;
  const stroke = isHovered ? "#0f172a" : pal.stroke;

  // Front-left face
  drawFace(ctx, [p010, p110, p111, p011], pal.left, stroke, lw, dashed);
  // Front-right face
  drawFace(ctx, [p100, p110, p111, p101], pal.right, stroke, lw, dashed);
  // Top face
  drawFace(ctx, [p001, p101, p111, p011], pal.top, stroke, lw, dashed);

  // Subtle hover glow rim
  if (isHovered) {
    ctx.beginPath();
    ctx.moveTo(p001.x, p001.y);
    ctx.lineTo(p101.x, p101.y);
    ctx.lineTo(p100.x, p100.y);
    ctx.lineTo(p110.x, p110.y);
    ctx.lineTo(p010.x, p010.y);
    ctx.lineTo(p011.x, p011.y);
    ctx.closePath();
    ctx.strokeStyle = "#2563eb";
    ctx.lineWidth = 2.2;
    ctx.stroke();
  }

  // Optional red X strike across top face
  if (struck) {
    const a1 = toScreen(x + w * 0.16, y + d * 0.16, z + h + 0.02);
    const b1 = toScreen(x + w * 0.84, y + d * 0.84, z + h + 0.02);
    const a2 = toScreen(x + w * 0.84, y + d * 0.16, z + h + 0.02);
    const b2 = toScreen(x + w * 0.16, y + d * 0.84, z + h + 0.02);
    ctx.strokeStyle = "#dc2626";
    ctx.lineWidth = 2.1;
    ctx.beginPath();
    ctx.moveTo(a1.x, a1.y);
    ctx.lineTo(b1.x, b1.y);
    ctx.moveTo(a2.x, a2.y);
    ctx.lineTo(b2.x, b2.y);
    ctx.stroke();
  }

  // Minimalist centered micro-tag on the top diamond face
  if (faceLabel) {
    const center = toScreen(x + w * 0.5, y + d * 0.5, z + h + 0.04);
    const fs = Math.max(8.5, Math.min(13, 10.5 * zoom));
    ctx.font = `700 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillStyle = pal.text;
    ctx.fillText(faceLabel, center.x, center.y);
  }

  ctx.restore();

  // Outer 6-vertex silhouette hexagon for exact 2D hit-testing
  return [p001, p101, p100, p110, p010, p011];
}

function drawIsoBelt(
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => Pt,
  x: number,
  y: number,
  z: number,
  length: number,
  width: number,
  pal: PaletteStyle,
  activeFlow: boolean,
  now: number,
  isHovered: boolean
): Pt[] {
  const poly = drawIsoBox(
    ctx,
    toScreen,
    x,
    y,
    z,
    length,
    width,
    0.65,
    pal,
    0.98,
    false,
    false,
    undefined,
    isHovered,
    1
  );

  // Animated conveyor chevron ribs moving along +x!
  ctx.save();
  const phase = activeFlow ? ((now * 0.0022) % 1.8) : 0;
  ctx.strokeStyle = "rgba(248, 250, 252, 0.45)";
  ctx.lineWidth = 1.6;
  for (let cx = phase + 0.7; cx < length - 0.8; cx += 1.8) {
    const a = toScreen(x + cx - 0.35, y + 0.55, z + 0.67);
    const mid = toScreen(x + cx + 0.35, y + width * 0.5, z + 0.67);
    const b = toScreen(x + cx - 0.35, y + width - 0.55, z + 0.67);
    ctx.beginPath();
    ctx.moveTo(a.x, a.y);
    ctx.lineTo(mid.x, mid.y);
    ctx.lineTo(b.x, b.y);
    ctx.stroke();
  }
  ctx.restore();
  return poly;
}

function drawConnectorArrow(
  ctx: CanvasRenderingContext2D,
  a: Pt,
  b: Pt,
  color: string,
  dashed: boolean,
  animated: boolean,
  now: number,
  emphasized = false
) {
  ctx.save();
  ctx.lineCap = "round";

  if (emphasized) {
    // Soft light halo behind hover/pin-revealed conduits so they read cleanly over buildings.
    ctx.save();
    ctx.strokeStyle = "rgba(255, 255, 255, 0.86)";
    ctx.lineWidth = 4.8;
    ctx.beginPath();
    ctx.moveTo(a.x, a.y);
    ctx.lineTo(b.x, b.y);
    ctx.stroke();
    ctx.restore();
  }

  ctx.strokeStyle = color;
  ctx.fillStyle = color;
  ctx.lineWidth = emphasized ? 2.3 : 1.8;
  ctx.globalAlpha *= emphasized ? 0.94 : 0.72;
  if (dashed) {
    ctx.setLineDash([6, 4]);
    if (animated) ctx.lineDashOffset = -(now * 0.025);
  }
  ctx.beginPath();
  ctx.moveTo(a.x, a.y);
  ctx.lineTo(b.x, b.y);
  ctx.stroke();
  ctx.setLineDash([]);

  // Crisp arrowhead
  const ang = Math.atan2(b.y - a.y, b.x - a.x);
  const head = emphasized ? 8.5 : 7;
  ctx.beginPath();
  ctx.moveTo(b.x, b.y);
  ctx.lineTo(b.x - head * Math.cos(ang - 0.45), b.y - head * Math.sin(ang - 0.45));
  ctx.lineTo(b.x - head * Math.cos(ang + 0.45), b.y - head * Math.sin(ang + 0.45));
  ctx.closePath();
  ctx.fill();
  ctx.restore();
}

function drawContextWire(
  ctx: CanvasRenderingContext2D,
  p0: Pt,
  p1: Pt,
  p2: Pt,
  wire: Extract<RenderPrimitive, { kind: "context_wire" }>,
  now: number,
  zoom: number,
  isHovered: boolean,
  isSpotlighted: boolean,
  isDimmed: boolean
): Pt[][] {
  const emphasized = isHovered || isSpotlighted;
  const alpha = isDimmed ? 0.18 : emphasized ? 1.0 : 0.9;
  const baseWidth = Math.max(1.8, (emphasized ? 3.1 : 2.3) * Math.min(1.25, Math.max(0.82, zoom)));

  ctx.save();

  // 1. Soft halo underneath so the overhead conduit always reads crisply over buildings & grids
  ctx.beginPath();
  ctx.moveTo(p0.x, p0.y);
  ctx.quadraticCurveTo(p1.x, p1.y, p2.x, p2.y);
  ctx.strokeStyle = emphasized ? "rgba(255, 255, 255, 0.96)" : "rgba(255, 255, 255, 0.84)";
  ctx.globalAlpha = isDimmed ? 0.12 : 0.92;
  ctx.lineWidth = baseWidth + (emphasized ? 4.4 : 3.2);
  ctx.lineCap = "round";
  ctx.stroke();

  if (emphasized) {
    ctx.beginPath();
    ctx.moveTo(p0.x, p0.y);
    ctx.quadraticCurveTo(p1.x, p1.y, p2.x, p2.y);
    ctx.strokeStyle = wire.color;
    ctx.globalAlpha = 0.24;
    ctx.lineWidth = baseWidth + 7.5;
    ctx.stroke();
  }

  // 2. Primary colored conduit wire
  ctx.beginPath();
  ctx.moveTo(p0.x, p0.y);
  ctx.quadraticCurveTo(p1.x, p1.y, p2.x, p2.y);
  ctx.strokeStyle = wire.color;
  ctx.globalAlpha = alpha;
  ctx.lineWidth = baseWidth;
  ctx.lineCap = "round";
  if (wire.dashed) {
    ctx.setLineDash([7, 5]);
    ctx.lineDashOffset = -(now * 0.018);
  }
  ctx.stroke();
  ctx.setLineDash([]);

  // 3. Subtle traveling energy bead showing direction (Context Deck -> Target Harness)
  if (!isDimmed) {
    const phase = ((now * 0.00038) + (wire.target_role === "builder" ? 0.35 : 0.0)) % 1;
    const bead = evalQuadBezier(p0, p1, p2, phase);
    ctx.beginPath();
    ctx.arc(bead.x, bead.y, emphasized ? 4.4 : 3.3, 0, Math.PI * 2);
    ctx.fillStyle = "#ffffff";
    ctx.globalAlpha = 0.95;
    ctx.fill();
    ctx.beginPath();
    ctx.arc(bead.x, bead.y, emphasized ? 2.8 : 2.1, 0, Math.PI * 2);
    ctx.fillStyle = wire.color;
    ctx.globalAlpha = 1;
    ctx.fill();
  }

  // 4. Source pin dot on the Context slab socket
  ctx.beginPath();
  ctx.arc(p0.x, p0.y, emphasized ? 4.4 : 3.4, 0, Math.PI * 2);
  ctx.fillStyle = "#ffffff";
  ctx.globalAlpha = alpha;
  ctx.fill();
  ctx.beginPath();
  ctx.arc(p0.x, p0.y, emphasized ? 2.8 : 2.2, 0, Math.PI * 2);
  ctx.fillStyle = wire.color;
  ctx.fill();

  // 5. Destination target ring + crisp tangent-aligned arrowhead
  const tangX = p2.x - p1.x;
  const tangY = p2.y - p1.y;
  const ang = Math.atan2(tangY, tangX);
  const head = emphasized ? 9.5 : 8.0;

  ctx.beginPath();
  ctx.arc(p2.x, p2.y, emphasized ? 6.8 : 4.8, 0, Math.PI * 2);
  ctx.strokeStyle = wire.color;
  ctx.globalAlpha = isDimmed ? 0.14 : emphasized ? 0.72 : 0.42;
  ctx.lineWidth = emphasized ? 2.2 : 1.5;
  ctx.stroke();

  ctx.globalAlpha = alpha;
  ctx.fillStyle = wire.color;
  ctx.beginPath();
  ctx.moveTo(p2.x, p2.y);
  ctx.lineTo(p2.x - head * Math.cos(ang - 0.42), p2.y - head * Math.sin(ang - 0.42));
  ctx.lineTo(p2.x - head * Math.cos(ang + 0.42), p2.y - head * Math.sin(ang + 0.42));
  ctx.closePath();
  ctx.fill();

  // 6. Compact midpoint pill badge (`MASTER·LAW → PM` / `MASTER·LAW → PI`)
  const hitPolys: Pt[][] = [];
  const labelT =
    wire.target_role === "project_manager"
      ? 0.44
      : wire.target_role === "builder"
        ? 0.62
        : 0.5;
  const mid = evalQuadBezier(p0, p1, p2, labelT);
  const showPill = !isDimmed && (emphasized || zoom >= 0.55);
  if (showPill) {
    const shortTarget =
      wire.target_role === "project_manager"
        ? "PM"
        : wire.target_role === "system_ops"
          ? "OPS"
          : wire.target_label.split("·")[0]?.trim() || wire.target_label;
    const pillText = `${wire.context_label} → ${shortTarget}`;
    const fontSize = Math.round(Math.max(9.5, Math.min(11.5, 10.5 * Math.sqrt(Math.max(0.7, zoom)))));
    const font = `700 ${fontSize}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    const tw = measureTextCached(ctx, font, pillText);
    const padX = 7;
    const pw = tw + padX * 2 + 7;
    const ph = fontSize + 7;
    const rx = mid.x - pw * 0.5;
    const ry = mid.y - ph * 0.5;

    ctx.globalAlpha = emphasized ? 0.99 : 0.93;
    ctx.fillStyle = emphasized ? wire.color : "#ffffff";
    roundRect(ctx, rx, ry, pw, ph, ph * 0.5);
    ctx.fill();
    ctx.strokeStyle = wire.color;
    ctx.lineWidth = emphasized ? 1.9 : 1.35;
    ctx.stroke();

    // Small status dot on left of pill
    ctx.beginPath();
    ctx.arc(rx + 6.5, ry + ph * 0.5, 2.5, 0, Math.PI * 2);
    ctx.fillStyle = emphasized ? "#ffffff" : wire.color;
    ctx.fill();

    ctx.font = font;
    ctx.fillStyle = emphasized ? "#ffffff" : "#0f172a";
    ctx.textBaseline = "middle";
    ctx.fillText(pillText, rx + 12, ry + ph * 0.5 + 0.5);

    hitPolys.push([
      { x: rx - 2, y: ry - 2 },
      { x: rx + pw + 2, y: ry - 2 },
      { x: rx + pw + 2, y: ry + ph + 2 },
      { x: rx - 2, y: ry + ph + 2 },
    ]);
  }

  // 7. Sampled corridor hit ribbon along the Bézier curve so hovering anywhere on the line works
  const steps = 8;
  const halfW = 8;
  const upper: Pt[] = [];
  const lower: Pt[] = [];
  for (let i = 0; i <= steps; i++) {
    const t = 0.06 + (0.88 * i) / steps;
    const pt = evalQuadBezier(p0, p1, p2, t);
    const dt = 0.01;
    const nxt = evalQuadBezier(p0, p1, p2, Math.min(1, t + dt));
    const dx = nxt.x - pt.x;
    const dy = nxt.y - pt.y;
    const len = Math.hypot(dx, dy) || 1;
    const nx = (-dy / len) * halfW;
    const ny = (dx / len) * halfW;
    upper.push({ x: pt.x + nx, y: pt.y + ny });
    lower.push({ x: pt.x - nx, y: pt.y - ny });
  }
  hitPolys.push([...upper, ...lower.reverse()]);

  ctx.restore();
  return hitPolys;
}

function drawTimerDial(
  ctx: CanvasRenderingContext2D,
  center: Pt,
  r: number,
  prim: Extract<RenderPrimitive, { kind: "timer_dial" }>,
  isHovered: boolean
) {
  ctx.save();

  // Soft elevation shadow
  ctx.beginPath();
  ctx.arc(center.x, center.y + 3, r, 0, Math.PI * 2);
  ctx.fillStyle = "rgba(15, 23, 42, 0.12)";
  ctx.fill();

  // White studio dial face
  ctx.beginPath();
  ctx.arc(center.x, center.y, r, 0, Math.PI * 2);
  ctx.fillStyle = "#ffffff";
  ctx.fill();
  ctx.strokeStyle = isHovered ? "#2563eb" : prim.is_open ? "#ea580c" : "#cbd5e1";
  ctx.lineWidth = isHovered ? 2.4 : 1.5;
  ctx.stroke();

  const start = -Math.PI * 0.5;
  if (prim.is_open) {
    // Outer ring: max_window remaining
    ctx.beginPath();
    ctx.arc(center.x, center.y, r - 3.5, start, start + Math.PI * 2 * Math.max(0.03, prim.max_ratio));
    ctx.strokeStyle = "#cbd5e1";
    ctx.lineWidth = 2.5;
    ctx.stroke();

    // Inner fiery arc: quiet_window remaining
    ctx.beginPath();
    ctx.arc(
      center.x,
      center.y,
      r - 7,
      start,
      start + Math.PI * 2 * Math.max(0.03, prim.quiet_ratio)
    );
    ctx.strokeStyle = "#ea580c";
    ctx.lineWidth = 3.2;
    ctx.lineCap = "round";
    ctx.stroke();

    // Center count
    ctx.fillStyle = "#c2410c";
    ctx.font = `800 ${Math.max(9, r * 0.44)}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillText(`${prim.buffered_count}/${prim.max_messages}`, center.x, center.y);
  } else {
    ctx.fillStyle = prim.last_reason ? "#15803d" : "#64748b";
    ctx.font = `700 ${Math.max(8, r * 0.36)}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillText(prim.last_reason ? "CUT" : "IDLE", center.x, center.y);
  }

  ctx.restore();
}

function evalQuadBezier(p0: Pt, p1: Pt, p2: Pt, t: number): Pt {
  const u = 1 - t;
  return {
    x: u * u * p0.x + 2 * u * t * p1.x + t * t * p2.x,
    y: u * u * p0.y + 2 * u * t * p1.y + t * t * p2.y,
  };
}

function drawRoutingArc(
  ctx: CanvasRenderingContext2D,
  p0: Pt,
  p1: Pt,
  p2: Pt,
  route: RouteDecisionViz,
  isActive: boolean,
  hasAnySelection: boolean,
  now: number,
  ageMs: number,
  zoom: number
): Pt[] | null {
  ctx.save();
  const baseAlpha = ctx.globalAlpha;

  if (isActive) {
    // 1. Soft outer luminous ribbon
    ctx.beginPath();
    ctx.moveTo(p0.x, p0.y);
    ctx.quadraticCurveTo(p1.x, p1.y, p2.x, p2.y);
    ctx.strokeStyle = route.color;
    ctx.globalAlpha = baseAlpha * 0.22;
    ctx.lineWidth = 8.5;
    ctx.lineCap = "round";
    ctx.stroke();

    // 2. Crisp animated marching-dash flow line
    ctx.beginPath();
    ctx.moveTo(p0.x, p0.y);
    ctx.quadraticCurveTo(p1.x, p1.y, p2.x, p2.y);
    ctx.globalAlpha = baseAlpha * 0.96;
    ctx.strokeStyle = route.color;
    ctx.lineWidth = 2.7;
    ctx.setLineDash([7, 5]);
    ctx.lineDashOffset = -(now * 0.048);
    ctx.stroke();
    ctx.setLineDash([]);

    // 3. Arrowhead pointing cleanly into target along Bezier end tangent
    const ang = Math.atan2(p2.y - p1.y, p2.x - p1.x);
    const head = 9;
    ctx.fillStyle = route.color;
    ctx.beginPath();
    ctx.moveTo(p2.x, p2.y);
    ctx.lineTo(p2.x - head * Math.cos(ang - 0.45), p2.y - head * Math.sin(ang - 0.45));
    ctx.lineTo(p2.x - head * Math.cos(ang + 0.45), p2.y - head * Math.sin(ang + 0.45));
    ctx.closePath();
    ctx.fill();

    // 4. Target landing ring pulse
    const ringPhase = (now * 0.0018) % 1;
    ctx.beginPath();
    ctx.arc(p2.x, p2.y, 4 + ringPhase * 12, 0, Math.PI * 2);
    ctx.strokeStyle = route.color;
    ctx.globalAlpha = baseAlpha * (1 - ringPhase) * 0.65;
    ctx.lineWidth = 2;
    ctx.stroke();

    // 5. Animated 3D traveling packet orb (initial decisive launch + gentle continuous loop)
    const launchDur = 920;
    const t =
      ageMs < launchDur
        ? 1 - Math.pow(1 - ageMs / launchDur, 3)
        : ((now * 0.00045) % 1);
    const orb = evalQuadBezier(p0, p1, p2, t);
    const orbR = ageMs < launchDur ? 6.2 : 4.6;

    // Soft trail behind packet
    for (let k = 1; k <= 3; k++) {
      const tt = Math.max(0, t - k * 0.035);
      const tp = evalQuadBezier(p0, p1, p2, tt);
      ctx.beginPath();
      ctx.arc(tp.x, tp.y, orbR * (1 - k * 0.22), 0, Math.PI * 2);
      ctx.fillStyle = route.color;
      ctx.globalAlpha = baseAlpha * (0.45 - k * 0.11);
      ctx.fill();
    }

    ctx.beginPath();
    ctx.arc(orb.x, orb.y, orbR, 0, Math.PI * 2);
    ctx.fillStyle = "#ffffff";
    ctx.globalAlpha = baseAlpha;
    ctx.fill();
    ctx.strokeStyle = route.color;
    ctx.lineWidth = 2.6;
    ctx.stroke();

    // 6. Floating clickable route decision pill at apex B(0.5)
    const apex = evalQuadBezier(p0, p1, p2, 0.5);
    const fs = Math.max(9.5, Math.min(12, 10.5 * zoom));
    const badgeFont = `700 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    const tw = measureTextCached(ctx, badgeFont, route.short_badge);
    ctx.font = badgeFont;
    const padX = 9;
    const pw = tw + padX * 2;
    const ph = fs + 9;
    const left = apex.x - pw * 0.5;
    const top = apex.y - ph * 0.5 - 10;

    ctx.shadowColor = "rgba(15, 23, 42, 0.18)";
    ctx.shadowBlur = 10;
    ctx.shadowOffsetY = 3;
    ctx.fillStyle = route.color;
    roundRect(ctx, left, top, pw, ph, 99);
    ctx.fill();

    ctx.shadowBlur = 0;
    ctx.shadowOffsetY = 0;
    ctx.fillStyle = "#ffffff";
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillText(route.short_badge, apex.x, top + ph * 0.5 + 0.5);

    ctx.restore();
    return [
      { x: left, y: top },
      { x: left + pw, y: top },
      { x: left + pw, y: top + ph },
      { x: left, y: top + ph },
    ];
  } else {
    // Quiet grayed-out trail for past/non-selected steps (still clickable via tiny dot if desired!)
    ctx.beginPath();
    ctx.moveTo(p0.x, p0.y);
    ctx.quadraticCurveTo(p1.x, p1.y, p2.x, p2.y);
    ctx.strokeStyle = "#94a3b8";
    ctx.globalAlpha = baseAlpha * (hasAnySelection ? 0.16 : 0.28);
    ctx.lineWidth = 1.25;
    ctx.setLineDash([4, 5]);
    ctx.stroke();
    ctx.setLineDash([]);

    const apex = evalQuadBezier(p0, p1, p2, 0.5);
    const r = 4.2;
    ctx.beginPath();
    ctx.arc(apex.x, apex.y, r, 0, Math.PI * 2);
    ctx.fillStyle = "#f8fafc";
    ctx.globalAlpha = baseAlpha * (hasAnySelection ? 0.45 : 0.72);
    ctx.fill();
    ctx.strokeStyle = "#94a3b8";
    ctx.lineWidth = 1.2;
    ctx.stroke();

    ctx.restore();
    return [
      { x: apex.x - 8, y: apex.y - 8 },
      { x: apex.x + 8, y: apex.y - 8 },
      { x: apex.x + 8, y: apex.y + 8 },
      { x: apex.x - 8, y: apex.y + 8 },
    ];
  }
}

interface ScreenRect {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

interface ModelTagLayout {
  anchor: Pt;
  left: number;
  top: number;
  pw: number;
  ph: number;
  fs: number;
  padX: number;
  dotSpace: number;
  modelText: string;
  detailText: string;
  modelW: number;
}

function rectsOverlap(a: ScreenRect, b: ScreenRect, padX = 4, padY = 3): boolean {
  return (
    a.left < b.right + padX &&
    a.right + padX > b.left &&
    a.top < b.bottom + padY &&
    a.bottom + padY > b.top
  );
}

/**
 * Compact verbose ModelTag labels when zoomed out so wide multi-builder or host telemetry pills
 * don't blanket adjacent bays; hovered tags and zoomed-in views (>= 0.72) always show full text.
 */
function formatModelTagText(
  tag: Extract<RenderPrimitive, { kind: "model_tag" }>,
  zoom: number,
  isHovered: boolean
): { modelText: string; detailText: string } {
  const fullModel = tag.model_label;
  const fullDetail = tag.detail ? ` · ${tag.detail}` : "";
  if (isHovered || zoom >= 0.72) {
    return { modelText: fullModel, detailText: fullDetail };
  }

  const clip = (s: string, max: number) => (s.length > max ? `${s.slice(0, max - 1)}…` : s);

  let rawDetail = tag.detail ?? "";
  if (tag.node_id.startsWith("fs:")) {
    const atIdx = rawDetail.lastIndexOf(" @ ");
    if (atIdx > 0) rawDetail = rawDetail.slice(0, atIdx).trim();
  }

  if (zoom < 0.42) {
    const modelMax = tag.id.startsWith("pbuilder_model_tag_") ? 20 : 18;
    const shortStatus =
      tag.status === "calling"
        ? "busy"
        : tag.status === "failed"
          ? "err"
          : tag.status === "waiting"
            ? "wait"
            : "";
    return {
      modelText: clip(fullModel, modelMax),
      detailText: shortStatus ? ` · ${shortStatus}` : "",
    };
  }

  const modelMax = tag.id.startsWith("pbuilder_model_tag_") ? 26 : 24;
  const detailMax = 20;
  return {
    modelText: clip(fullModel, modelMax),
    detailText: rawDetail ? ` · ${clip(rawDetail, detailMax)}` : "",
  };
}

function computeModelTagLayouts(
  ctx: CanvasRenderingContext2D,
  tags: Extract<RenderPrimitive, { kind: "model_tag" }>[],
  getAnchor: (tag: Extract<RenderPrimitive, { kind: "model_tag" }>) => Pt,
  hoveredId: string | null,
  zoom: number,
  paneWidth: number
): Map<string, ModelTagLayout> {
  const layouts = new Map<string, ModelTagLayout>();
  if (tags.length === 0) return layouts;

  const fs = Math.max(8.0, Math.min(12, 11.0 * zoom));
  const compact = zoom < 0.55;
  const dotSpace = compact ? 11 : 13;
  const padX = compact ? 6 : 8;
  const ph = fs + (compact ? 6 : 9);
  const stemH = Math.max(8, 13 * zoom);
  const modelFont = `700 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
  const detailFont = `600 ${fs * 0.92}px ui-monospace, SFMono-Regular, Menlo, monospace`;

  const items = tags.map((tag) => {
    const isHovered = hoveredId === tag.id;
    const anchor = getAnchor(tag);
    const { modelText, detailText } = formatModelTagText(tag, zoom, isHovered);
    const modelW = measureTextCached(ctx, modelFont, modelText);
    const detailW = detailText ? measureTextCached(ctx, detailFont, detailText) : 0;
    const pw = dotSpace + modelW + detailW + padX * 2;
    const priority = isHovered ? 0 : tag.status === "calling" ? 1 : tag.status === "failed" ? 2 : 3;
    return { tag, anchor, modelText, detailText, modelW, pw, priority };
  });

  // Active/hovered tags claim their exact ideal spot first; remaining tags pack cleanly top-to-bottom.
  items.sort((a, b) => {
    if (a.priority !== b.priority) return a.priority - b.priority;
    if (Math.abs(a.anchor.y - b.anchor.y) > 4) return a.anchor.y - b.anchor.y;
    return a.anchor.x - b.anchor.x;
  });

  const placed: ScreenRect[] = [];
  const maxLift = compact ? 54 : 68;

  for (const item of items) {
    const idealLeft = containChipLeft(
      item.anchor.x - item.pw * 0.5,
      item.pw,
      item.anchor.x,
      paneWidth
    );
    if (idealLeft === null) continue;
    const idealTop = item.anchor.y - stemH - ph;
    let left = idealLeft;
    let top = idealTop;

    // 1. Lift straight up along the anchor stem to clear overlapping neighbor pills first.
    let cleared = false;
    for (let attempt = 0; attempt < 6; attempt++) {
      const cand: ScreenRect = { left, top, right: left + item.pw, bottom: top + ph };
      const blocker = placed.find((r) => rectsOverlap(cand, r, 4, 3));
      if (!blocker) {
        cleared = true;
        break;
      }
      const nextTop = blocker.top - 4 - ph;
      if (idealTop - nextTop <= maxLift) {
        top = nextTop;
      } else {
        break;
      }
    }

    // 2. If lifting straight up would stretch the stem too far, slide cleanly to the nearest clear side.
    if (!cleared) {
      top = idealTop;
      for (const offset of [1, -1, 2, -2]) {
        const candLeft = idealLeft + offset * (item.pw * 0.55 + 10);
        if (containChipLeft(candLeft, item.pw, item.anchor.x, paneWidth) !== candLeft) continue;
        const cand: ScreenRect = {
          left: candLeft,
          top,
          right: candLeft + item.pw,
          bottom: top + ph,
        };
        if (!placed.some((r) => rectsOverlap(cand, r, 4, 3))) {
          left = candLeft;
          cleared = true;
          break;
        }
      }
    }

    placed.push({ left, top, right: left + item.pw, bottom: top + ph });
    layouts.set(item.tag.id, {
      anchor: item.anchor,
      left,
      top,
      pw: item.pw,
      ph,
      fs,
      padX,
      dotSpace,
      modelText: item.modelText,
      detailText: item.detailText,
      modelW: item.modelW,
    });
  }

  return layouts;
}

function drawModelTag(
  ctx: CanvasRenderingContext2D,
  anchor: Pt,
  tag: Extract<RenderPrimitive, { kind: "model_tag" }>,
  now: number,
  zoom: number,
  isHovered: boolean,
  precomputed?: ModelTagLayout
): Pt[] {
  const isCalling = tag.status === "calling";
  const isCompleted = tag.status === "completed";
  const isFailed = tag.status === "failed";

  const compact = zoom < 0.55;
  const fs = precomputed?.fs ?? Math.max(8.0, Math.min(12, 11.0 * zoom));
  const formatted = precomputed
    ? { modelText: precomputed.modelText, detailText: precomputed.detailText }
    : formatModelTagText(tag, zoom, isHovered);
  const { modelText, detailText } = formatted;

  ctx.save();
  const modelFont = `700 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
  const detailFont = `600 ${fs * 0.92}px ui-monospace, SFMono-Regular, Menlo, monospace`;
  const modelW = precomputed?.modelW ?? measureTextCached(ctx, modelFont, modelText);
  const detailW = precomputed
    ? 0
    : detailText
      ? measureTextCached(ctx, detailFont, detailText)
      : 0;

  const dotSpace = precomputed?.dotSpace ?? (compact ? 11 : 13);
  const padX = precomputed?.padX ?? (compact ? 6 : 8);
  const pw = precomputed?.pw ?? dotSpace + modelW + detailW + padX * 2;
  const ph = precomputed?.ph ?? fs + (compact ? 6 : 9);
  const stemH = Math.max(8, 13 * zoom);
  const left = precomputed?.left ?? anchor.x - pw * 0.5;
  const top = precomputed?.top ?? anchor.y - stemH - ph;

  // Anchor stem connecting pill cleanly onto its building / reactor (vertical or neat leader elbow)
  const pillAttachX = Math.max(left + 10, Math.min(left + pw - 10, anchor.x));
  ctx.beginPath();
  ctx.moveTo(anchor.x, anchor.y);
  if (Math.abs(pillAttachX - anchor.x) > 1.5) {
    const midY = top + ph + Math.min(8, Math.max(4, (anchor.y - (top + ph)) * 0.35));
    ctx.lineTo(anchor.x, midY);
    ctx.lineTo(pillAttachX, top + ph);
  } else {
    ctx.lineTo(anchor.x, top + ph);
  }
  ctx.strokeStyle = isCalling
    ? "#15803d"
    : isFailed
      ? "#dc2626"
      : isCompleted
        ? "#16a34a"
        : "#94a3b8";
  ctx.lineWidth = isCalling ? 2 : 1.3;
  ctx.stroke();

  // Pill body
  if (isCalling) {
    const pulse = 0.5 + 0.5 * Math.sin(now * 0.008);
    ctx.shadowColor = `rgba(21, 128, 61, ${0.28 + pulse * 0.25})`;
    ctx.shadowBlur = 12;
    ctx.fillStyle = "#15803d";
    ctx.strokeStyle = "#86efac";
    ctx.lineWidth = 1.8;
  } else if (isFailed) {
    ctx.shadowColor = "rgba(220, 38, 38, 0.16)";
    ctx.shadowBlur = 6;
    ctx.fillStyle = "#fef2f2";
    ctx.strokeStyle = "#dc2626";
    ctx.lineWidth = 1.6;
  } else if (isCompleted) {
    ctx.shadowColor = "rgba(15, 23, 42, 0.12)";
    ctx.shadowBlur = 7;
    ctx.fillStyle = "rgba(255, 255, 255, 0.96)";
    ctx.strokeStyle = isHovered ? "#0f172a" : "#15803d";
    ctx.lineWidth = isHovered ? 2 : 1.6;
  } else {
    ctx.shadowColor = "rgba(15, 23, 42, 0.08)";
    ctx.shadowBlur = 4;
    ctx.fillStyle = "rgba(255, 255, 255, 0.9)";
    ctx.strokeStyle = isHovered ? "#2563eb" : "#cbd5e1";
    ctx.lineWidth = 1.2;
  }

  roundRect(ctx, left, top, pw, ph, 99);
  ctx.fill();
  ctx.shadowBlur = 0;
  ctx.stroke();

  // Live status indicator dot
  const dotX = left + padX + 3.5;
  const dotY = top + ph * 0.5;
  ctx.beginPath();
  ctx.arc(dotX, dotY, isCalling ? 3.2 : 2.7, 0, Math.PI * 2);
  ctx.fillStyle = isCalling
    ? "#bbf7d0"
    : isFailed
      ? "#dc2626"
      : isCompleted
        ? "#16a34a"
        : "#94a3b8";
  ctx.fill();

  // Model label + detail text
  ctx.textBaseline = "middle";
  ctx.textAlign = "left";
  ctx.font = `700 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
  ctx.fillStyle = isCalling ? "#ffffff" : isFailed ? "#991b1b" : "#0f172a";
  ctx.fillText(modelText, left + padX + dotSpace, dotY + 0.5);

  if (detailText) {
    ctx.font = `600 ${fs * 0.92}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    ctx.fillStyle = isCalling
      ? "#dcfce7"
      : isFailed
        ? "#b91c1c"
        : isCompleted
          ? "#15803d"
          : "#64748b";
    ctx.fillText(detailText, left + padX + dotSpace + modelW, dotY + 0.5);
  }

  ctx.restore();
  return [
    { x: left, y: top },
    { x: left + pw, y: top },
    { x: left + pw, y: top + ph },
    { x: left, y: top + ph },
  ];
}

function drawFsNode(
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => Pt,
  prim: Extract<RenderPrimitive, { kind: "fs_node" }>,
  ox: number,
  oy: number,
  dragZ: number,
  isHovered: boolean,
  now: number,
  editAge: number,
  zoom: number,
  traceHighlighted = false
): Pt[] {
  const pal = PALETTES[prim.palette];
  const isFreshEdit = editAge < 1800;
  const springLift = isFreshEdit
    ? Math.sin(Math.min(1, editAge / 500) * Math.PI) * 0.65
    : 0;
  const x = prim.x + ox;
  const y = prim.y + oy;
  const z = prim.z + dragZ + springLift;

  // Expanding isometric shockwave ripple ring right under a freshly edited file or folded ancestor folder!
  if (isFreshEdit) {
    const t = Math.min(1, editAge / 1500);
    const expand = t * 0.95;
    const alpha = Math.max(0, 1 - t) * 0.85;
    const r0 = toScreen(x - expand, y - expand * 0.5, z + 0.04);
    const r1 = toScreen(x + prim.w + expand, y - expand * 0.5, z + 0.04);
    const r2 = toScreen(x + prim.w + expand, y + prim.d + expand * 0.5, z + 0.04);
    const r3 = toScreen(x - expand, y + prim.d + expand * 0.5, z + 0.04);
    ctx.save();
    ctx.beginPath();
    ctx.moveTo(r0.x, r0.y);
    ctx.lineTo(r1.x, r1.y);
    ctx.lineTo(r2.x, r2.y);
    ctx.lineTo(r3.x, r3.y);
    ctx.closePath();
    ctx.strokeStyle =
      prim.status === "added"
        ? "#16a34a"
        : prim.status === "deleted"
          ? "#dc2626"
          : "#ea580c";
    ctx.globalAlpha *= alpha;
    ctx.lineWidth = 2.6;
    ctx.stroke();
    ctx.restore();
  }

  const label =
    zoom >= 0.34 || isHovered
      ? prim.is_dir
        ? `${prim.folded ? "▸" : "▾"} ${prim.name}`
        : prim.name
      : undefined;

  const poly = drawIsoBox(
    ctx,
    toScreen,
    x,
    y,
    z,
    prim.w,
    prim.d,
    prim.h,
    pal,
    prim.status === "deleted" ? 0.62 : 0.96,
    prim.status === "deleted",
    prim.status === "deleted",
    label,
    isHovered || isFreshEdit,
    zoom
  );

  // Classic 3D isometric folder tab raised on top-left corner when `is_dir`!
  if (prim.is_dir) {
    drawIsoBox(
      ctx,
      toScreen,
      x + 0.12,
      y + 0.06,
      z + prim.h,
      Math.min(1.65, prim.w * 0.34),
      0.34,
      0.22,
      pal,
      0.98,
      false,
      false,
      undefined,
      isHovered,
      zoom
    );
  } else {
    // Sleek left status accent stripe on isometric file slabs
    const stripeColor =
      prim.status === "added"
        ? "#16a34a"
        : prim.status === "modified"
          ? "#ea580c"
          : prim.status === "deleted"
            ? "#dc2626"
            : pal.stroke;
    const s0 = toScreen(x, y, z + prim.h + 0.01);
    const s1 = toScreen(x + 0.34, y, z + prim.h + 0.01);
    const s2 = toScreen(x + 0.34, y + prim.d, z + prim.h + 0.01);
    const s3 = toScreen(x, y + prim.d, z + prim.h + 0.01);
    ctx.save();
    ctx.beginPath();
    ctx.moveTo(s0.x, s0.y);
    ctx.lineTo(s1.x, s1.y);
    ctx.lineTo(s2.x, s2.y);
    ctx.lineTo(s3.x, s3.y);
    ctx.closePath();
    ctx.fillStyle = stripeColor;
    ctx.globalAlpha *= isFreshEdit ? 0.95 : 0.78;
    ctx.fill();
    ctx.restore();
  }

  // Subtle luminous pulse rim on freshly edited files OR files touched by active message trace (ANV-15)
  if (isFreshEdit || traceHighlighted) {
    const glowPulse = 0.55 + 0.45 * Math.sin(now * 0.012);
    const t0 = toScreen(x, y, z + prim.h);
    const t1 = toScreen(x + prim.w, y, z + prim.h);
    const t2 = toScreen(x + prim.w, y + prim.d, z + prim.h);
    const t3 = toScreen(x, y + prim.d, z + prim.h);
    ctx.save();
    ctx.beginPath();
    ctx.moveTo(t0.x, t0.y);
    ctx.lineTo(t1.x, t1.y);
    ctx.lineTo(t2.x, t2.y);
    ctx.lineTo(t3.x, t3.y);
    ctx.closePath();
    ctx.strokeStyle = traceHighlighted
      ? "#d97706"
      : prim.status === "added"
        ? "#16a34a"
        : prim.status === "deleted"
          ? "#dc2626"
          : "#ea580c";
    ctx.globalAlpha *= traceHighlighted ? 0.85 + 0.15 * glowPulse : glowPulse;
    ctx.lineWidth = traceHighlighted ? 2.8 : 2.4;
    ctx.shadowColor = ctx.strokeStyle;
    ctx.shadowBlur = 10;
    ctx.stroke();
    ctx.restore();
  }

  return poly;
}

function drawWorktreeNode(
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => Pt,
  prim: Extract<RenderPrimitive, { kind: "worktree_node" }>,
  ox: number,
  oy: number,
  dragZ: number,
  isHovered: boolean,
  _now: number,
  zoom: number
): Pt[] {
  const pal = PALETTES[prim.palette];
  const x = prim.x + ox;
  const y = prim.y + oy;
  const z = prim.z + dragZ;

  const prefix = prim.is_active_workspace
    ? "● "
    : prim.is_staged
      ? "▸ "
      : prim.is_prunable
        ? "× "
        : "⎇ ";
  const faceText = `${prefix}${prim.label}`;

  const poly = drawIsoBox(
    ctx,
    toScreen,
    x,
    y,
    z,
    prim.w,
    prim.d,
    prim.h,
    pal,
    prim.is_prunable ? 0.62 : prim.is_staged || prim.is_active_workspace ? 1.0 : 0.90,
    prim.is_prunable || prim.is_locked,
    prim.is_prunable,
    faceText,
    isHovered,
    zoom
  );

  // Left status stripe across the top face indicating active checkout / staged / dirty / prunable
  const stripeColor = prim.is_prunable
    ? "#dc2626"
    : prim.is_active_workspace
      ? "#15803d"
      : prim.is_staged
        ? "#0891b2"
        : prim.dirty_count > 0
          ? "#ea580c"
          : "#64748b";
  const s0 = toScreen(x, y, z + prim.h + 0.015);
  const s1 = toScreen(x + 0.42, y, z + prim.h + 0.015);
  const s2 = toScreen(x + 0.42, y + prim.d, z + prim.h + 0.015);
  const s3 = toScreen(x, y + prim.d, z + prim.h + 0.015);
  ctx.save();
  ctx.beginPath();
  ctx.moveTo(s0.x, s0.y);
  ctx.lineTo(s1.x, s1.y);
  ctx.lineTo(s2.x, s2.y);
  ctx.lineTo(s3.x, s3.y);
  ctx.closePath();
  ctx.fillStyle = stripeColor;
  ctx.globalAlpha *= 0.92;
  ctx.fill();
  ctx.restore();

  // Raised 3D pin/tab on top-left corner for the checked-out workspace (or primary main worktree)
  if (prim.is_active_workspace || prim.is_main) {
    const tabPal = prim.is_active_workspace ? PALETTES.green : PALETTES.blue;
    drawIsoBox(
      ctx,
      toScreen,
      x + 0.14,
      y + 0.08,
      z + prim.h,
      prim.is_active_workspace ? 1.45 : 1.15,
      0.34,
      0.20,
      tabPal,
      0.98,
      false,
      false,
      undefined,
      isHovered,
      zoom
    );
  }

  // Luminous stage engagement rim + east pointer tick when this worktree is staged on the FS Tree
  if (prim.is_staged) {
    const t0 = toScreen(x, y, z + prim.h + 0.02);
    const t1 = toScreen(x + prim.w, y, z + prim.h + 0.02);
    const t2 = toScreen(x + prim.w, y + prim.d, z + prim.h + 0.02);
    const t3 = toScreen(x, y + prim.d, z + prim.h + 0.02);
    const rimColor = prim.is_active_workspace ? "#15803d" : "#0891b2";
    ctx.save();
    ctx.beginPath();
    ctx.moveTo(t0.x, t0.y);
    ctx.lineTo(t1.x, t1.y);
    ctx.lineTo(t2.x, t2.y);
    ctx.lineTo(t3.x, t3.y);
    ctx.closePath();
    ctx.strokeStyle = rimColor;
    ctx.lineWidth = 2.2;
    ctx.shadowColor = rimColor;
    ctx.shadowBlur = 8;
    ctx.stroke();
    ctx.restore();
  }

  return poly;
}

function drawIsoActionChip(
  ctx: CanvasRenderingContext2D,
  anchor: Pt,
  chip: Extract<RenderPrimitive, { kind: "iso_action_chip" }>,
  isHovered: boolean,
  zoom: number
): Pt[] {
  const isWtArrow = chip.action === "wt_nav_up" || chip.action === "wt_nav_down";
  const fs = isWtArrow
    ? Math.max(8.5, Math.min(13, 10.8 * zoom))
    : Math.max(7.8, Math.min(11, 9.4 * zoom));
  ctx.save();
  const chipFont = `700 ${fs}px ui-sans-serif, system-ui, sans-serif`;
  const icon = chip.action === "fs_unfold_all" ? "▾ " : chip.action === "fs_fold_all" ? "▸ " : "";
  const fullLabel = `${icon}${chip.label}`;
  const tw = measureTextCached(ctx, chipFont, fullLabel);
  ctx.font = chipFont;
  const padX = isWtArrow ? 7.5 : zoom < 0.5 ? 5.5 : 7;
  const pw = isWtArrow ? Math.max(22, tw + padX * 2) : tw + padX * 2;
  const ph = isWtArrow ? Math.max(18, fs + 8) : fs + (zoom < 0.5 ? 6 : 8);
  const left = anchor.x - pw * 0.5;
  const top = anchor.y - ph * 0.5;

  ctx.globalAlpha *= chip.disabled ? 0.38 : 1;
  ctx.fillStyle = isHovered && !chip.disabled ? chip.accent : "rgba(255, 255, 255, 0.96)";
  ctx.strokeStyle = chip.disabled ? "#cbd5e1" : chip.accent;
  ctx.lineWidth = isHovered && !chip.disabled ? 1.9 : 1.3;
  ctx.shadowColor = "rgba(15, 23, 42, 0.18)";
  ctx.shadowBlur = 6;
  ctx.shadowOffsetY = 2;
  roundRect(ctx, left, top, pw, ph, isWtArrow ? 7 : 99);
  ctx.fill();
  ctx.shadowBlur = 0;
  ctx.shadowOffsetY = 0;
  ctx.stroke();

  ctx.textBaseline = "middle";
  ctx.textAlign = "center";
  ctx.fillStyle = isHovered && !chip.disabled ? "#ffffff" : isWtArrow ? chip.accent : "#0f172a";
  ctx.fillText(fullLabel, left + pw * 0.5, top + ph * 0.5 + 0.5);
  ctx.restore();

  return [
    { x: left, y: top },
    { x: left + pw, y: top },
    { x: left + pw, y: top + ph },
    { x: left, y: top + ph },
  ];
}

function drawIsoBadge(
  ctx: CanvasRenderingContext2D,
  anchor: Pt,
  badge: Extract<RenderPrimitive, { kind: "iso_badge" }>,
  now: number,
  zoom: number
) {
  const fs = Math.max(7.4, Math.min(10.5, 9.2 * zoom));
  ctx.save();
  const badgeFont = `800 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
  const tw = measureTextCached(ctx, badgeFont, badge.text);
  ctx.font = badgeFont;
  const padX = zoom < 0.5 ? 4.5 : 5.5;
  const pw = tw + padX * 2;
  const ph = fs + (zoom < 0.5 ? 4.5 : 6);
  const left = anchor.x - pw * 0.5;
  const top = anchor.y - ph * 0.5;

  // Live pulsing halo ring for notification badges on folded folders!
  const baseBadgeAlpha = ctx.globalAlpha;
  if (badge.pulse) {
    const p = (now % 1300) / 1300;
    const expand = p * 8;
    ctx.beginPath();
    roundRect(ctx, left - expand, top - expand * 0.65, pw + expand * 2, ph + expand * 1.3, 99);
    ctx.strokeStyle = badge.bg;
    ctx.globalAlpha = baseBadgeAlpha * Math.max(0, 1 - p) * 0.72;
    ctx.lineWidth = 2;
    ctx.stroke();
    ctx.globalAlpha = baseBadgeAlpha;
  }

  ctx.fillStyle = badge.bg;
  ctx.strokeStyle = "rgba(255, 255, 255, 0.92)";
  ctx.lineWidth = 1.4;
  ctx.shadowColor = "rgba(15, 23, 42, 0.22)";
  ctx.shadowBlur = 5;
  roundRect(ctx, left, top, pw, ph, 99);
  ctx.fill();
  ctx.shadowBlur = 0;
  ctx.stroke();

  ctx.textBaseline = "middle";
  ctx.textAlign = "left";
  ctx.fillStyle = badge.fg;
  ctx.fillText(badge.text, left + padX, top + ph * 0.5 + 0.5);
  ctx.restore();
}

function drawFileEditBeam(
  ctx: CanvasRenderingContext2D,
  p0: Pt,
  p1: Pt,
  p2: Pt,
  beam: Extract<RenderPrimitive, { kind: "file_edit_beam" }>,
  now: number,
  ageMs: number,
  zoom: number,
  emphasized = false
) {
  const isFresh = ageMs < 2400;
  ctx.save();
  const baseBeamAlpha = ctx.globalAlpha;

  // Base glowing curved tether
  ctx.beginPath();
  ctx.moveTo(p0.x, p0.y);
  ctx.quadraticCurveTo(p1.x, p1.y, p2.x, p2.y);
  ctx.strokeStyle = beam.color;
  ctx.globalAlpha = baseBeamAlpha * (isFresh ? 0.88 : emphasized ? 0.78 : 0.24);
  ctx.lineWidth = isFresh ? 2.6 : emphasized ? 2.0 : 1.25;
  ctx.setLineDash(isFresh ? [8, 5] : emphasized ? [7, 4] : [4, 5]);
  ctx.lineDashOffset = isFresh ? -(now * 0.06) : emphasized ? -(now * 0.035) : 0;
  if (isFresh) {
    ctx.shadowColor = beam.color;
    ctx.shadowBlur = 10;
  }
  ctx.stroke();
  ctx.setLineDash([]);
  ctx.shadowBlur = 0;

  if (isFresh) {
    // Traveling bright energy orb + twin sparks along the Bezier curve!
    const t = Math.min(1, ageMs / 950);
    const evalQuad = (u: number): Pt => ({
      x: (1 - u) * (1 - u) * p0.x + 2 * (1 - u) * u * p1.x + u * u * p2.x,
      y: (1 - u) * (1 - u) * p0.y + 2 * (1 - u) * u * p1.y + u * u * p2.y,
    });
    for (const [offset, rad, a] of [
      [0, 5.2, 1.0],
      [-0.07, 3.4, 0.65],
      [-0.14, 2.2, 0.35],
    ] as const) {
      const u = t + offset;
      if (u < 0 || u > 1) continue;
      const pt = evalQuad(u);
      ctx.beginPath();
      ctx.arc(pt.x, pt.y, rad * Math.max(0.75, Math.min(1.2, zoom)), 0, Math.PI * 2);
      ctx.fillStyle = offset === 0 ? "#ffffff" : beam.color;
      ctx.globalAlpha = baseBeamAlpha * a * (ageMs > 1800 ? Math.max(0, 1 - (ageMs - 1800) / 600) : 1);
      ctx.shadowColor = beam.color;
      ctx.shadowBlur = 12;
      ctx.fill();
    }
    ctx.shadowBlur = 0;

    // Floating edit callout pill above the arc peak
    const mid = evalQuad(0.54);
    const pillFade = ageMs > 1800 ? Math.max(0, 1 - (ageMs - 1800) / 600) : 1;
    const fs = Math.max(8.5, Math.min(10.5, 9.2 * zoom));
    ctx.globalAlpha = baseBeamAlpha * pillFade;
    ctx.font = `700 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    const tw = ctx.measureText(beam.label).width;
    const pw = tw + 12;
    const ph = fs + 7;
    const left = mid.x - pw * 0.5;
    const top = mid.y - ph - 6;
    ctx.fillStyle = beam.color;
    roundRect(ctx, left, top, pw, ph, 99);
    ctx.fill();
    ctx.textBaseline = "middle";
    ctx.textAlign = "left";
    ctx.fillStyle = "#ffffff";
    ctx.fillText(beam.label, left + 6, top + ph * 0.5 + 0.5);
  }

  ctx.restore();
}

function hexToRgba(hex: string, alpha: number): string {
  const clean = hex.replace("#", "").trim();
  if (clean.length === 6) {
    const r = parseInt(clean.slice(0, 2), 16);
    const g = parseInt(clean.slice(2, 4), 16);
    const b = parseInt(clean.slice(4, 6), 16);
    if (!Number.isNaN(r) && !Number.isNaN(g) && !Number.isNaN(b)) {
      return `rgba(${r}, ${g}, ${b}, ${alpha})`;
    }
  }
  return hex;
}

function evalPolylineAt(pts: Pt[], u: number): Pt {
  const segLens: number[] = [];
  let total = 0;
  for (let i = 0; i < pts.length - 1; i++) {
    const d = Math.hypot(pts[i + 1].x - pts[i].x, pts[i + 1].y - pts[i].y);
    segLens.push(d);
    total += d;
  }
  if (total <= 0.001) return pts[0];
  let dist = Math.max(0, Math.min(1, u)) * total;
  for (let i = 0; i < segLens.length; i++) {
    const l = segLens[i];
    if (dist <= l || i === segLens.length - 1) {
      const f = l > 0.001 ? dist / l : 0;
      return {
        x: pts[i].x + (pts[i + 1].x - pts[i].x) * f,
        y: pts[i].y + (pts[i + 1].y - pts[i].y) * f,
      };
    }
    dist -= l;
  }
  return pts[pts.length - 1];
}

function traceRoundedPolyline(ctx: CanvasRenderingContext2D, pts: Pt[], radius: number) {
  ctx.beginPath();
  ctx.moveTo(pts[0].x, pts[0].y);
  for (let i = 1; i < pts.length - 1; i++) {
    const prev = pts[i - 1];
    const curr = pts[i];
    const next = pts[i + 1];
    const d1 = Math.hypot(curr.x - prev.x, curr.y - prev.y);
    const d2 = Math.hypot(next.x - curr.x, next.y - curr.y);
    const r = Math.min(radius, d1 * 0.4, d2 * 0.4);
    if (r > 0.5) {
      const a = {
        x: curr.x - ((curr.x - prev.x) / d1) * r,
        y: curr.y - ((curr.y - prev.y) / d1) * r,
      };
      const b = {
        x: curr.x + ((next.x - curr.x) / d2) * r,
        y: curr.y + ((next.y - curr.y) / d2) * r,
      };
      ctx.lineTo(a.x, a.y);
      ctx.quadraticCurveTo(curr.x, curr.y, b.x, b.y);
    } else {
      ctx.lineTo(curr.x, curr.y);
    }
  }
  const last = pts[pts.length - 1];
  ctx.lineTo(last.x, last.y);
}

/**
 * Draw an off-grid external cable emerging from beyond the factory perimeter (`pts[0]`) and
 * plugging into the Leader Intake Port (`pts[3]`), with a horizon fade gradient, inline client
 * badge, metallic socket collar, and animated inbound/outbound signal pulse beads.
 */
function drawExternalCable(
  ctx: CanvasRenderingContext2D,
  pts: [Pt, Pt, Pt, Pt],
  cable: Extract<RenderPrimitive, { kind: "external_cable" }>,
  now: number,
  zoom: number,
  isHovered: boolean,
  paneWidth: number
): Pt[] | null {
  const [p0, p1, , p3] = pts;
  const isInbound = cable.flow === "inbound";
  const isOutbound = cable.flow === "outbound";
  const isFlowing = isInbound || isOutbound;
  const highlight = cable.active || isHovered || isFlowing;
  const cornerR = Math.max(4, 7 * zoom);

  ctx.save();
  ctx.lineCap = "round";
  ctx.lineJoin = "round";

  // Smooth horizon fade gradient from off-grid `p0` -> full cable opacity into Leader Port `p3`
  const grad = ctx.createLinearGradient(p0.x, p0.y, p3.x, p3.y);
  const baseAlpha = highlight ? 0.92 : 0.44;
  grad.addColorStop(0.0, hexToRgba(cable.color, 0.0));
  grad.addColorStop(0.32, hexToRgba(cable.color, baseAlpha * 0.72));
  grad.addColorStop(0.55, hexToRgba(cable.color, baseAlpha));
  grad.addColorStop(1.0, hexToRgba(cable.color, baseAlpha));

  // Subtle soft glow halo beneath active/hovered external cables
  if (highlight) {
    traceRoundedPolyline(ctx, pts, cornerR);
    const haloGrad = ctx.createLinearGradient(p0.x, p0.y, p3.x, p3.y);
    haloGrad.addColorStop(0.0, hexToRgba(cable.color, 0.0));
    haloGrad.addColorStop(0.45, hexToRgba(cable.color, 0.16));
    haloGrad.addColorStop(1.0, hexToRgba(cable.color, 0.22));
    ctx.strokeStyle = haloGrad;
    ctx.lineWidth = Math.max(4.5, 6.2 * zoom);
    ctx.stroke();
  }

  // Primary crisp isometric cable conduit
  traceRoundedPolyline(ctx, pts, cornerR);
  ctx.strokeStyle = grad;
  ctx.lineWidth = Math.max(1.3, (highlight ? 2.35 : 1.55) * zoom);
  if (!highlight) {
    ctx.setLineDash([6 * zoom, 4 * zoom]);
  }
  ctx.stroke();
  ctx.setLineDash([]);

  // Animated signal comet beads flowing inward (client -> leader) or outward (reply fan-out)
  if (isFlowing) {
    const beadCount = 2;
    const speed = isInbound ? 0.00052 : 0.00046;
    const beadColor = isOutbound ? "#15803d" : cable.color;
    for (let b = 0; b < beadCount; b++) {
      const phase = ((now * speed) + b / beadCount) % 1;
      const uHead = isInbound ? phase : 1 - phase;
      const edgeFade = Math.min(1, uHead * 4.5, (1 - uHead) * 6.0);
      if (edgeFade <= 0.02) continue;

      for (let k = 3; k >= 1; k--) {
        const uTrail = isInbound ? uHead - k * 0.028 : uHead + k * 0.028;
        if (uTrail <= 0 || uTrail >= 1) continue;
        const tp = evalPolylineAt(pts, uTrail);
        ctx.beginPath();
        ctx.arc(tp.x, tp.y, Math.max(1.8, (4.2 - k * 0.85) * zoom), 0, Math.PI * 2);
        ctx.fillStyle = hexToRgba(beadColor, (0.48 - k * 0.11) * edgeFade);
        ctx.fill();
      }

      const baseCableAlpha = ctx.globalAlpha;
      const hp = evalPolylineAt(pts, uHead);
      ctx.beginPath();
      ctx.arc(hp.x, hp.y, Math.max(2.8, 4.1 * zoom), 0, Math.PI * 2);
      ctx.fillStyle = "#ffffff";
      ctx.globalAlpha = baseCableAlpha * edgeFade;
      ctx.shadowColor = beadColor;
      ctx.shadowBlur = 9;
      ctx.fill();
      ctx.shadowBlur = 0;
      ctx.strokeStyle = beadColor;
      ctx.lineWidth = Math.max(1.5, 2.0 * zoom);
      ctx.stroke();
      ctx.globalAlpha = baseCableAlpha;
    }
  }

  // Plug-in socket collar + LED right on the west face of the Leader Intake Port (`p3`)
  const sockR = Math.max(3.2, 4.4 * zoom);
  ctx.beginPath();
  ctx.arc(p3.x, p3.y, sockR, 0, Math.PI * 2);
  ctx.fillStyle = "#ffffff";
  ctx.fill();
  ctx.strokeStyle = highlight ? cable.color : "#64748b";
  ctx.lineWidth = Math.max(1.4, 1.9 * zoom);
  ctx.stroke();

  const ledPulse = isFlowing ? 0.65 + 0.35 * Math.sin(now * 0.01) : 1;
  ctx.beginPath();
  ctx.arc(p3.x, p3.y, sockR * 0.48, 0, Math.PI * 2);
  ctx.fillStyle = isOutbound
    ? hexToRgba("#15803d", ledPulse)
    : hexToRgba(cable.color, highlight ? ledPulse : 0.6);
  ctx.fill();

  // Sleek inline connection pill mounted along the outer horizontal leg (`p0 -> p1`)
  const anchor = {
    x: p0.x + (p1.x - p0.x) * 0.56,
    y: p0.y + (p1.y - p0.y) * 0.56,
  };
  const fs = Math.max(9.0, Math.min(11.5, 10.0 * zoom));
  const dirGlyph = isInbound ? " ↙" : isOutbound ? " ↗" : "";
  const detailText = cable.detail ? ` · ${cable.detail}` : "";
  const labelFont = `700 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
  const detailFont = `600 ${fs * 0.9}px ui-monospace, SFMono-Regular, Menlo, monospace`;
  const labelW = measureTextCached(ctx, labelFont, cable.label);
  const detailW = detailText ? measureTextCached(ctx, detailFont, detailText) : 0;
  const dirW = dirGlyph ? measureTextCached(ctx, labelFont, dirGlyph) : 0;

  const dotSpace = 12;
  const padX = 8;
  const pw = dotSpace + labelW + detailW + dirW + padX * 2;
  const ph = fs + 8;
  const left = containChipLeft(anchor.x - pw * 0.5, pw, anchor.x, paneWidth);
  if (left === null) {
    ctx.restore();
    return null;
  }
  const top = anchor.y - ph * 0.5;

  ctx.shadowColor = highlight ? hexToRgba(cable.color, 0.22) : "rgba(15, 23, 42, 0.08)";
  ctx.shadowBlur = highlight ? 9 : 4;
  ctx.fillStyle = highlight ? "rgba(255, 255, 255, 0.98)" : "rgba(255, 255, 255, 0.91)";
  roundRect(ctx, left, top, pw, ph, ph * 0.5);
  ctx.fill();
  ctx.shadowBlur = 0;

  ctx.strokeStyle = isHovered ? "#0f172a" : highlight ? cable.color : hexToRgba(cable.color, 0.45);
  ctx.lineWidth = isHovered ? 2.0 : highlight ? 1.65 : 1.15;
  ctx.stroke();

  // Live status dot inside pill
  const dotX = left + padX + 3.5;
  const dotY = top + ph * 0.5;
  ctx.beginPath();
  ctx.arc(dotX, dotY, 3.1, 0, Math.PI * 2);
  ctx.fillStyle = isOutbound ? "#15803d" : cable.color;
  ctx.fill();

  ctx.textBaseline = "middle";
  ctx.textAlign = "left";
  let curX = left + padX + dotSpace;
  ctx.font = labelFont;
  ctx.fillStyle = "#0f172a";
  ctx.fillText(cable.label, curX, dotY + 0.5);
  curX += labelW;

  if (detailText) {
    ctx.font = detailFont;
    ctx.fillStyle = "#64748b";
    ctx.fillText(detailText, curX, dotY + 0.5);
    curX += detailW;
  }

  if (dirGlyph) {
    ctx.font = labelFont;
    ctx.fillStyle = isOutbound ? "#15803d" : cable.color;
    ctx.fillText(dirGlyph, curX, dotY + 0.5);
  }

  ctx.restore();

  return [
    { x: left, y: top },
    { x: left + pw, y: top },
    { x: left + pw, y: top + ph },
    { x: left, y: top + ph },
  ];
}
