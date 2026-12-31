import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ModelCatalogSnapshot } from "@anvil/ui";

import initWasm, { WasmIsoBridge } from "./wasm-pkg/anvil_iso";
import { bridgeApi, SERVER_WS_URL } from "./client";
import { IsoViewport, type IsoViewportHandle } from "./IsoViewport";
import type { ConveyorMotionMode } from "./conveyorRender";
import { FileDiffModal } from "./FileDiffModal";
import { AdoptRepoModal } from "./AdoptRepoModal";
import { ProfilesModal } from "./ProfilesModal";
import { DevicesSessionsModal } from "./DevicesSessionsModal";
import { SyncConflictsModal } from "./SyncConflictsModal";
import {
  QuotasResourcesModal,
  formatCompactQuotaPill,
  pickCompactQuotaWindow,
} from "./QuotasResourcesModal";
import {
  ClusterDoctorModal,
  CommandPalette,
  type CommandPaletteItem,
} from "./CommandPalette";
import { DeleteWorktreeModal } from "./DeleteWorktreeModal";
import { ChatMarkdown } from "./ChatMarkdown";
import {
  BrowserHandoffChatBanner,
  BrowserHandoffModal,
  upsertBrowserHandoff,
} from "./BrowserHandoffPanel";
import { ChatWidgetList, parseChatWidgets, parseQuestionPromptObject } from "./ChatWidgets";
import { ContextsPanel } from "./ContextsPanel";
import { SchedulerPanel } from "./SchedulerPanel";
import { GoalsPanel } from "./GoalsPanel";
import { AgentHallPanel } from "./AgentHallPanel";
import {
  OpsCodeInlineChatStream,
  OpsCodeTabView,
  applyOpsCodeStreamEvent,
} from "./OpsCodeStreamPanel";
import { BuildingDebuggerPanel, type DebuggerSubTab } from "./BuildingDebuggerPanel";
import { MessageTracePanel } from "./MessageTracePanel";
import {
  type BuilderProtocolSnapshot,
  createBuilderProtocolGate,
  describeWorkspaceEvidence,
  emptyBuilderProtocolSnapshot,
  hasGitEvidence,
  invalidateBuilderProtocolRequests,
  runBuilderProtocolRefresh,
  selectScopedBuilderProtocol,
  syncBuilderProtocolProject,
  type WorkspaceEvidenceStatus,
} from "./builderProtocolState";
import {
  BUILDER_MILESTONE_PAGE_STEP,
  BUILDER_VERBATIM_PAGE_STEP,
  CHAT_MESSAGE_PAGE_STEP,
  DEFAULT_BUILDER_MILESTONE_WINDOW,
  DEFAULT_BUILDER_VERBATIM_WINDOW,
  DEFAULT_CHAT_MESSAGE_WINDOW,
  DEFAULT_EVIDENCE_FILES_WINDOW,
  computeLimitToIncludeId,
  sliceLatestAscending,
  sliceLatestDescending,
  truncatePreview,
} from "./dockWindowing";
import {
  buildNodeLabelMap,
  resolveNodeDisplay,
  type NodeLabelSource,
} from "./studioFormatters";
import { ExecutionInboxView } from "./ExecutionInboxView";
import { WorkItemsView } from "./WorkItemsView";
import { SystemReplyPopover } from "./SystemReplyPopover";
import {
  parseStudioUrl,
  planHistoryWrite,
  type InboxFilter,
  type InboxLayout,
} from "./studioNavigation";
import { formatCompactTokens, formatTokenLaneLabel } from "./studioPolish";
import { ClusterCapacityView } from "./ClusterCapacityView";
import { ContextTransparencyView, type ContextViewMode } from "./ContextTransparencyView";
import { AgentCockpitModal, type CockpitTab, type RosterFilter } from "./AgentCockpitModal";
import { TimeTravelView } from "./TimeTravelView";
import { EventArchivesModal } from "./EventArchivesModal";
import { FloatingWindow } from "./FloatingWindow";
import { GlobalPauseBanner, GlobalPauseButton, useGlobalPause } from "./GlobalPauseControls";
import { projectPauseControl } from "./globalPause";
import { ProductSpecPanel } from "./ProductSpecPanel";
import {
  DOCK_SHEET_MAX_WIDTH,
  clampDockWidth,
  clampSplitFactoryWidth,
  defaultStudioLayoutPrefs,
  inspectedFirst,
  loadStudioLayoutPrefs,
  restoredMatFilterVerdict,
  saveStudioLayoutPrefs,
  type AutomationSubTab,
  type DetachedPanelId,
  type FloatingPanelRect,
  type StudioLayoutPrefs,
  type StudioWorkspaceView,
} from "./layoutPrefs";
import { IsoMotionOverlay, useIsoMotion } from "./iso-motion";
import { pickStoryboard } from "./showcase/storyboards";
import { createStudioHost } from "./showcase/studioHost";
import type {
  AgentProfileSnapshot,
  BehaviorRule,
  BrowserHandoffSessionDto,
  BuildingModelTarget,
  BurstConfigDto,
  ChatArchiveSearchHit,
  ChatMessageItem,
  ChatProcessingFailureDto,
  ChatStackSummary,
  ClusterCapacityReportDto,
  ClusterDoctorReport,
  ClusterResourcesSnapshot,
  ComposableContext,
  DaemonClusterSnapshot,
  DaemonHealthSnapshot,
  DaemonTopologyViz,
  EditorOption,
  ExecutionInboxDto,
  FileDiffPreviewViz,
  FileVisualDiff,
  GlobalProjectContextSnapshot,
  WorkItemSnapshot,
  GoalDirectorOverviewDto,
  GoalDispatchStatus,
  HarnessCapabilitiesSnapshot,
  InspectInfo,
  IsoTraceHighlight,
  LlmProviderStatus,
  OpsCodeRunDto,
  OutboundDeliveryTelemetry,
  PartCatalogEntry,
  ReconciliationStrategy,
  StudioRuntimeModeDto,
  TimeTravelStateSnapshot,
  WorkspaceSyncConflictDto,
  ProfileArchiveStateDto,
  ProfileCatalogDto,
  QuestionAnswer,
  QuestionPromptWidget,
  RecordedSimulation,
  RenderScene,
  ReplyContextDto,
  RouteDecisionViz,
  SavedRecordingMeta,
  SceneTelemetry,
  ScheduledTaskSnapshot,
  ServerWireMsg,
  SimulationStatus,
  SubscriptionQuotasSnapshot,
  TrackedThreadSnapshot,
  VizEvent,
  WorktreeHoverMeta,
} from "./types";

type StudioTab =
  | "chat"
  | "debugger"
  | "trace"
  | "ops"
  | "stacks"
  | "builder"
  | "behaviors"
  | "events";

const KNOWN_HARNESS_PREFIXES = ["master", "claude", "codex", "agy", "pi"] as const;

function inferHarnessFromThreadId(threadIdRaw: unknown, fallback: string): string {
  if (typeof threadIdRaw !== "string" || threadIdRaw.length < 3) return fallback;
  const tid = threadIdRaw.toLowerCase();
  for (let i = 0; i < KNOWN_HARNESS_PREFIXES.length; i++) {
    const h = KNOWN_HARNESS_PREFIXES[i];
    if (tid.startsWith(h)) {
      const sep = tid.charCodeAt(h.length);
      if (sep === 45 /* '-' */ || sep === 95 /* '_' */) return h;
    }
  }
  return fallback;
}

function ensureBuilderBay(curr: BuilderProjectTimeState, hRaw?: unknown): BuilderBayTimeState {
  const h = (typeof hRaw === "string" && hRaw.trim() ? hRaw : curr.harness)
    .trim()
    .toLowerCase();
  let bay = curr.bays[h];
  if (!bay) {
    bay = {
      harness: h,
      status: curr.gitState === "acquired" ? "idle" : "unbound",
    };
    curr.bays[h] = bay;
  }
  return bay;
}

const BUILDER_EVENT_TYPES = new Set([
  "project_properties_updated",
  "feeder_dispatched",
  "builder_thread_updated",
  "builder_tool_activity",
  "builder_checkpoint_received",
  "lease_updated",
  "specialist_agent_updated",
  "project_signal_emitted",
  "agent_profile_changed",
  "scheduled_task_changed",
  "scheduler_pinged_agent",
  "pm_inbox_updated",
  "read_only_pm_consult_updated",
  "work_activated",
  "work_completed",
]);

type BuilderBayTimeState = {
  harness: string;
  model?: string;
  status: string;
  activeTool?: string;
  role?: string;
  ownedPaths?: string[];
  worktreePath?: string;
  access?: string;
  skills?: string[];
  contextPolicy?: string;
  leaseState?: string;
  claimed?: string[];
  leaseNote?: string;
  requestedModel?: string;
  effectiveAccess?: string;
  effectiveSandbox?: string;
};

type BuilderSpecialistTimeState = {
  profileId: string;
  profileName: string;
  trigger: string;
  access: string;
  status: string;
  targetHarness?: string;
  skills?: string[];
  summary: string;
  findings: string[];
};

type BuilderProjectTimeState = {
  gitState: string;
  workerId: string;
  workspacePath?: string;
  harness: string;
  model: string;
  status: string;
  activeTool?: string;
  paused: boolean;
  lastNote?: string;
  leaseId?: string;
  leaseState?: string;
  leaseClaimed?: string[];
  leaseRev?: number;
  leaseRound?: number;
  leaseNote?: string;
  desiredWorktreeLimit?: number;
  worktreeCount?: number;
  bays: Record<string, BuilderBayTimeState>;
  specialists: Record<string, BuilderSpecialistTimeState>;
  triggers: Record<
    string,
    {
      profileId: string;
      profileName: string;
      hasStackDrained: boolean;
      hasAgentSettled: boolean;
      timerSecs?: number;
    }
  >;
  lastSignal?: {
    kind: string;
    label: string;
    reason: string;
    summary: string;
    proposed: string[];
  };
};

function formatRecordingAge(unixMs: number): string {
  const diffSec = Math.max(0, Math.floor((Date.now() - unixMs) / 1000));
  if (diffSec < 60) return "just now";
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr}h ago`;
  const diffDay = Math.floor(diffHr / 24);
  return `${diffDay}d old`;
}

function formatExactTokens(count: number): string {
  if (!Number.isFinite(count) || count <= 0) return "0";
  return Math.round(count).toLocaleString();
}

function formatChatStackLabel(dest: string, title?: string): string {
  const cleanTitle = title?.trim();
  if (cleanTitle && cleanTitle.length > 0 && cleanTitle !== dest) {
    return cleanTitle;
  }
  if (!dest || dest === "local_chat") return "Main Chat";
  if (dest.startsWith("chat:")) return `Chat · ${dest.slice(5)}`;
  return dest;
}

type PlaybackSpeed = "step" | "slow" | "medium" | "fast" | "live";

const SPEED_OPTIONS: { id: PlaybackSpeed; label: string; delayMs: number; title: string }[] = [
  { id: "step", label: "Step", delayMs: 0, title: "Manual step-by-step (use ← / → or ▶)" },
  { id: "slow", label: "0.5×", delayMs: 2200, title: "Slow motion (2.2s per event)" },
  { id: "medium", label: "1×", delayMs: 1200, title: "Calm pace (1.2s per event)" },
  { id: "fast", label: "2×", delayMs: 550, title: "Brisk playback (0.55s per event)" },
  { id: "live", label: "Live", delayMs: 0, title: "Real-time instant (no pacing delay)" },
];

function getStepDelayMs(speed: PlaybackSpeed): number {
  return SPEED_OPTIONS.find((s) => s.id === speed)?.delayMs ?? 1200;
}

type ScenarioFixtureMode = "clean_slate" | "seeded_workspace" | "local_repo" | "any";

const SEEDED_FIXTURE_PROJECTS = ["hazy-trade", "hazy-chat", "scout"] as const;

interface VerificationScenario {
  id: string;
  label: string;
  tag: string;
  fixture: ScenarioFixtureMode;
  expectation: string;
  preview: string;
  realRepoNotice?: string;
  recordingUrl?: string;
  isServerLiveSim?: boolean;
  run: () => Promise<void>;
}

/**
 * Real 1-by-1 verification scenarios — every single one runs against the live Rust backend
 * (`MessageIngress`, `ProjectRegistry`, `BurstPipeline`, `OutboundChatBus`) with zero fakes.
 * Workspace fixture seeding (`hazy-trade`, `hazy-chat`, `scout`) lives in its own separate
 * Workspace Seeding panel rather than inside this scenario list.
 */
const VERIFICATION_SCENARIOS: VerificationScenario[] = [
  {
    id: "daemon_multi_client_thumbprints",
    label: "Daemon · Multi-Client Input Thumbprints (STUDIO + CLI + MOBILE + TUI)",
    tag: "daemon · 4 client surfaces",
    fixture: "any",
    expectation:
      "Streams a rapid 4-client burst through the active anvil-agentd leader (STUDIO → CLI → MOBILE → TUI): each input stamps a color-coded 3D thumbprint cube (STU/CLI/MOB/TUI) onto the History Stack, updates the floating ◎ IN ingress tag with the client & origin daemon node, shows matching thumbprint badges in Chat, coalesces into one Burst Crate, and delivers a composed reply back to all attached clients.",
    preview:
      "[◎ STUDIO] First client check → [◎ CLI] Terminal follow-up → [◎ MOBILE] On-the-go check-in → [◎ TUI] Summarize all 4 surfaces in one reply",
    run: async () => {
      await bridgeApi.sendMessage(
        "Quick status check from Anvil Iso Studio — confirming our first live client surface.",
        "user",
        "studio"
      );
      await new Promise((r) => window.setTimeout(r, 320));
      await bridgeApi.sendMessage(
        "Following up from the terminal CLI client attached to the same daemon.",
        "user",
        "cli"
      );
      await new Promise((r) => window.setTimeout(r, 320));
      await bridgeApi.sendMessage(
        "Checking in from the mobile chat client on the go.",
        "user",
        "mobile"
      );
      await new Promise((r) => window.setTimeout(r, 320));
      await bridgeApi.sendMessage(
        "And from the TUI client: please confirm you received all 4 surfaces (Studio, CLI, Mobile, TUI) in one concise reply.",
        "user",
        "tui"
      );
      await bridgeApi.flushBurst();
    },
  },
  {
    id: "real_recorded_full_lifecycle",
    label: "Full Lifecycle · Real Recorded Simulation (Zero Skips)",
    tag: "real recording · 4 acts · FS tree",
    fixture: "clean_slate",
    expectation:
      "Starts from a 100% empty floor (0 projects, 0 history, zero seeding): unnamed CLI idea → ? Lookback Clarify → rapid 2-message self-correction burst (Python → Rust 2024) → creates pulsecheck + KB + scratch git + live 3D FS tree & visual diffs + 3-task Codex build → mid-build General Q + notes-cli + non-interrupting queue + Outbound Composer → real agent_settled checkpoints through completion.",
    preview:
      "Act 1: Unnamed CLI → ? Clarify · Act 2: 2-msg burst → pulsecheck + 3D FS tree + Codex · Act 3: Mid-build Q + notes-cli + Composer · Act 4: Real checkpoints → 3/3 Done",
    recordingUrl: "/recordings/real-full-lifecycle.json",
    isServerLiveSim: true,
    run: async () => {
      await bridgeApi.startFullLifecycleSim();
    },
  },
  {
    id: "live_hazy_sites_anvil_redesign",
    label: "Live Real Repo · Adopt hazy-sites & Redesign anvil-agents (Claude Opus 5.5)",
    tag: "real repo · claude opus 5.5 · 4 acts",
    fixture: "local_repo",
    realRepoNotice:
      "Touches your local hazy-sites repo (set ANVIL_HAZY_SITES_PATH; runs on branch feat/anvil-agents-rust-redesign; never deletes or pushes, main stays clean).",
    expectation:
      "Adopts your real local WSL Ubuntu `hazy-sites` monorepo via the Burst Belt (read-only first + live 3D FS Tree) → switches `hazy-sites` builder to Claude Code (`claude-opus-5-5`) for UI/visual design → creates/checks out `feat/anvil-agents-rust-redesign` → redesigns `apps/anvil-agents` (`src/site.ts`, `HomePage.tsx`, `globals.css`) from the legacy K8s operator into the new local-first Rust Anvil Agents harness → runs mid-build Q + non-interrupting `SiteHeader`/`SiteFooter` polish pass → verifies real `pnpm --filter @hazyforge/site-anvil-agents lint && build` with live 3D visual diffs!",
    preview:
      "Act 1: Adopt ~/CodingFiles/HAZYFORGE/hazy-sites → Act 2: Claude Opus 5.5 redesigns apps/anvil-agents on feat/anvil-agents-rust-redesign → Act 3: Mid-build Q + Header/Footer polish queue → Act 4: Real lint/build & 3D FS diffs",
    isServerLiveSim: true,
    run: async () => {
      await bridgeApi.startHazySitesRedesignSim();
    },
  },
  {
    id: "live_caveman_parallel_chats",
    label: "Live Caveman Chats · Vague & Terse Parallel (countr ∥ logz)",
    tag: "caveman · 5 acts · ∥ 2×",
    fixture: "clean_slate",
    expectation:
      "Stress-tests real messy, underspecified caveman voice/chat bursts across two parallel projects from a clean slate: Act 1 vague unnamed burst (“yo need tiny rust thing” + “counts words n lines idk”) → ? Clarify → Act 2 terse naming (“oh call it countr” + “rust only, scratch git, codex, go”) → Act 3 rapid 3-fragment burst launching `logz` in parallel → Act 4 messy multi-intent (`Q` + queue both) + pure fluff drop (“nice thx”) + casual tweak (“oh make logz show line nums too”) → Act 5 parallel drain.",
    preview:
      "“yo need tiny rust thing” → ? Clarify → “oh call it countr … go” → “also start logz …” → “how both doin? add json / ignore case” → “nice thx” (fluff) → “make logz show line nums too”",
    isServerLiveSim: true,
    run: async () => {
      await bridgeApi.startCavemanParallelSim();
    },
  },
  {
    id: "live_parallel_chats_two_projects",
    label: "Live Parallel Chats · Juggling 2 Projects (cronparse ∥ csvpeek)",
    tag: "live chat sim · 5 acts · ∥ 2×",
    fixture: "clean_slate",
    expectation:
      "Simulates realistic multi-turn operator chats from a clean slate: Act 1 rapid 2-msg burst kicks off `cronparse` on Codex → Act 2 pivots mid-build to launch `csvpeek` in parallel → Act 3 sends a mid-flight multi-intent chat (General Q + queueing `--json` on `cronparse` & `--delimiter` on `csvpeek` without interrupting active builders) → Act 4 natural status check-in → Act 5 drains both stacks concurrently via real checkpoints & 3D FS trees.",
    preview:
      "Chat 1–2: cronparse burst → Chat 3: spin up csvpeek in parallel → Chat 4: Q + follow-up tasks on both → Chat 5: check-in → both drain",
    isServerLiveSim: true,
    run: async () => {
      await bridgeApi.startParallelChatsSim();
    },
  },
  {
    id: "real_parallel_two_projects",
    label: "Parallel · 2 Projects Building Simultaneously (slugify-cli ∥ wordcount-cli)",
    tag: "∥ 2× parallel",
    fixture: "clean_slate",
    expectation:
      "Clean-slate multi-project burst launching TWO real Rust CLI projects simultaneously (`slugify-cli` & `wordcount-cli`): both init scratch git repos, mount live 3D FS Islands, run Codex builders in parallel with concurrent FS Edit beams & visual diffs, answer a mid-run non-blocking Q check, and show overlapping parallel swimlanes on the timeline!",
    preview:
      "1 burst → slugify-cli ∥ wordcount-cli coding & testing simultaneously → mid-run Q status → both finish via real checkpoints",
    recordingUrl: "/recordings/real-parallel-two.json",
    isServerLiveSim: true,
    run: async () => {
      await bridgeApi.startParallelTwoSim();
    },
  },
  {
    id: "adopt_existing_local_repo",
    label: "Burst Belt · Adopt Existing Local Git Repo (pulsecheck)",
    tag: "adopt local repo",
    fixture: "local_repo",
    expectation:
      "Sends an existing local git folder path through the Burst Belt: Categorizer emits NewProject with repo_path → LocalWorkspaceAdopter verifies the repo read-only (git branch + Rust stack + README) → registers project + binds git ws + mounts its 3D Isometric Filesystem Tree immediately without touching a single file!",
    preview:
      "“Adopt my existing local git repo at /tmp/anvil-agents-studio/workspaces/pulsecheck (read-only adoption, no tasks yet).”",
    run: async () => {
      await bridgeApi.sendMessage(
        "Adopt my existing local git repo at /tmp/anvil-agents-studio/workspaces/pulsecheck (read-only adoption, no tasks yet)."
      );
      await bridgeApi.flushBurst();
    },
  },
  {
    id: "general_q_projects",
    label: "General Q (Global Context + Bus Passthrough)",
    tag: "Q AI → bus direct",
    fixture: "seeded_workspace",
    expectation:
      "Categorizer routes to Q AI Building (green model box lights up) -> publishes 1 Result to Outbound Chat Bus -> direct passthrough (0 composer LLM calls) to Chat.",
    preview: "“what are the projects and their todo stacks?”",
    run: async () => {
      await bridgeApi.sendMessage("what are the projects and their todo stacks?");
      await bridgeApi.flushBurst();
    },
  },
  {
    id: "bus_passthrough_single",
    label: "Outbound Bus · 1 Background Item (Passthrough)",
    tag: "0 composer LLM",
    fixture: "seeded_workspace",
    expectation:
      "Background worker publishes 1 progress report from scout -> arrives on Outbound Chat Bus -> Composer stays idle -> delivered unchanged to Chat with zero input feedback.",
    preview: "worker:scout progress_report → unchanged in Chat",
    run: async () => {
      await bridgeApi.publishOutbound({
        source_component: "worker:scout",
        kind: "progress_report",
        project_id: "scout",
        work_id: "wi-1",
        title: "Scout Runner Preflight",
        content:
          "Background worker update (scout/wi-1): Facebook comment runner passed preflight check and queued 14 marked leads.",
        requires_reply: false,
      });
    },
  },
  {
    id: "bus_compose_two",
    label: "Outbound Bus · 2 Cross-Component Items (Compose)",
    tag: "1 composer LLM",
    fixture: "seeded_workspace",
    expectation:
      "Two different components (worker:scout progress + worker:hazy-trade blocker) arrive within the batching window -> Composer green model box lights up -> 1 combined reply preserves all facts & asks.",
    preview: "worker:scout PROG + worker:hazy-trade BLOCK → 1 composed Chat reply",
    run: async () => {
      await bridgeApi.publishOutbound({
        source_component: "worker:scout",
        kind: "progress_report",
        project_id: "scout",
        work_id: "wi-1",
        title: "Scout Comment Runner",
        content:
          "Scout background worker (wi-1) posted 6 of 14 verified Facebook comments with zero rate-limit warnings.",
        requires_reply: false,
      });
      await new Promise((r) => window.setTimeout(r, 120));
      await bridgeApi.publishOutbound({
        source_component: "worker:hazy-trade",
        kind: "blocker",
        project_id: "hazy-trade",
        title: "Market Feed Auth Blocker",
        content:
          "Hazy Trade live price-feed token expired during chart sync — should I refresh the API key or continue against cached replay ticks?",
        requires_reply: true,
      });
    },
  },
  {
    id: "clarify_new_project",
    label: "Unnamed New Project (? Clarify → Follow-Up)",
    tag: "? lookback AI",
    fixture: "any",
    expectation:
      "Refuses placeholder project creation, routes to ? Lookback AI Building, and asks you what to name the project in Chat.",
    preview: "“we should create a new project”",
    run: async () => {
      await bridgeApi.sendMessage("we should create a new project");
      await bridgeApi.flushBurst();
    },
  },
  {
    id: "s2_2_style_ref",
    label: "S2.2 · Style-Reference Trap (hazy-trade only)",
    tag: "target isolation",
    fixture: "seeded_workspace",
    expectation:
      "Mentions hazy-chat as a style reference but routes the work item strictly onto hazy-trade's todo stack without touching hazy-chat.",
    preview: "“in the same style of hazy chat I need a hazy trade icon”",
    run: async () => {
      await bridgeApi.sendMessage("in the same style of hazy chat I need a hazy trade icon");
      await bridgeApi.flushBurst();
    },
  },
  {
    id: "s2_1_multi_intent",
    label: "S2.1 · Multi-Intent Split + Urgent Todo",
    tag: "2 clauses → scout",
    fixture: "seeded_workspace",
    expectation:
      "Splits into a non-mutating Scout question (Scout Project AI Building answers) AND an urgent todo stacked onto Scout, then composes cleanly on Outbound Bus.",
    preview:
      "“How can I mark leadss ? I still dont see ? can you fix what's blocking the Facebook runner and trigger a run for the leads we marked? make sure it actually posts comments”",
    run: async () => {
      await bridgeApi.sendMessage(
        "How can I mark leadss ? I still dont see ? can you fix what's blocking the Facebook runner and trigger a run for the leads we marked? make sure it actually posts comments"
      );
      await bridgeApi.flushBurst();
    },
  },
  {
    id: "s2_3_new_project",
    label: "S2.3 · Named New Project + Initial Task",
    tag: "new stack",
    fixture: "any",
    expectation:
      "Creates new project floor `hazy-harness` and queues the initial Model trait task on its stack.",
    preview:
      "“create a new project in HAZYFORGE call it hazy-harness and it will be a rust based harness, and add a task to implement the core Model trait”",
    run: async () => {
      await bridgeApi.sendMessage(
        "create a new project in HAZYFORGE call it hazy-harness and it will be a rust based harness, and add a task to implement the core Model trait"
      );
      await bridgeApi.flushBurst();
    },
  },
  {
    id: "rapid_burst_self_correct",
    label: "Rapid 2-Msg Burst (Quiet-Window Cutoff)",
    tag: "coalesce → LLM",
    fixture: "seeded_workspace",
    expectation:
      "Two rapid messages coalesce into one Burst Crate (`m1` + `m2`), cut off automatically by quiet_window, and the self-correction wins.",
    preview:
      "“make a quick python script for scout alerts”  →  “actually make it a rust skill instead, urgent”",
    run: async () => {
      await bridgeApi.sendMessage("make a quick python script for scout alerts");
      await new Promise((r) => window.setTimeout(r, 450));
      await bridgeApi.sendMessage("actually make it a rust skill instead, urgent");
    },
  },
];

function describeTimelineEvent(
  ev: VizEvent,
  nodeLabelMap: Readonly<Record<string, string>> = {}
): { badge: string; detail: string; color: string } {
  const s = (k: string) => (typeof ev[k] === "string" ? (ev[k] as string) : "");
  const n = (k: string) => (typeof ev[k] === "number" ? (ev[k] as number) : 0);
  const host = (k: string) => resolveNodeDisplay(s(k), nodeLabelMap).display;

  switch (ev.type) {
    case "project_upserted":
      return {
        badge: "PROJECT",
        detail: `Registered ${s("project_id")} (${s("name") || s("project_id")})`,
        color: "#7e22ce",
      };
    case "message_stored":
      return {
        badge: `MSG m${n("seq")}`,
        detail: `${s("sender")}: "${s("content").slice(0, 68)}"`,
        color: "#e8590c",
      };
    case "history_message_seeded":
      return {
        badge: `HIST m${n("seq")}`,
        detail: `${s("sender")}: "${s("content").slice(0, 68)}"`,
        color: "#475569",
      };
    case "burst_flushed":
      return {
        badge: `BURST B${n("burst_seq")}`,
        detail: `Sealed m${n("first_seq")}..m${n("last_seq")} (${s("flush_reason")}) → belt`,
        color: "#dc2626",
      };
    case "categorization_started":
      return {
        badge: "CAT CALLING",
        detail: `Categorizer building calling ${s("model") || "unknown"}`,
        color: "#15803d",
      };
    case "burst_categorized":
      return {
        badge: "CAT DONE",
        detail: `${s("model") || "unknown"} extracted ${n("clause_count")} clause(s) (${n("output_tokens")} out)`,
        color: "#15803d",
      };
    case "clause_routed":
      return {
        badge: `ROUTE ${s("lane").toUpperCase()}`,
        detail: s("action_summary") || `${s("title")} → ${s("project_id") || s("lane")}`,
        color: "#0284c7",
      };
    case "responder_started": {
      const lane = s("lane");
      const pid = s("project_id");
      const isOps = lane === "system_ops";
      return {
        badge: isOps ? "SYSTEM OPS CALLING" : `${(pid || lane).toUpperCase()} CALLING`,
        detail: isOps && pid
          ? `System Ops calling ${s("model") || "unknown"} (delegated by ${pid})`
          : `AI building calling ${s("model") || "unknown"}`,
        color: isOps ? "#0891b2" : "#15803d",
      };
    }
    case "responder_completed": {
      const lane = s("lane");
      const pid = s("project_id");
      const isOps = lane === "system_ops";
      return {
        badge: isOps ? "SYSTEM OPS DONE" : `${(pid || lane).toUpperCase()} DONE`,
        detail: isOps && pid
          ? `System Ops answered for ${pid} on ${s("model") || "unknown"} (${n("output_tokens")} out tokens)`
          : `${s("model") || "unknown"} answered (${n("output_tokens")} out tokens)`,
        color: isOps ? "#0891b2" : "#15803d",
      };
    }
    case "project_tool_call_started":
      return {
        badge: `AI TOOL · ${s("tool_name")}`,
        detail: `${s("project_id")} LLM chose tool ${s("tool_name")}(${s("arguments_summary").slice(0, 52)})`,
        color: "#ea580c",
      };
    case "project_tool_call_completed": {
      const toolName = s("tool_name");
      const summary = s("result_summary");
      const isBlockedDupResult =
        !ev.success &&
        toolName === "publish_update" &&
        summary.toUpperCase().includes("BLOCKED DUPLICATE RESULT");
      return {
        badge: isBlockedDupResult
          ? "RESULT BLOCKED · publish_update"
          : `AI TOOL ${ev.success ? "✓" : "!"} · ${toolName}`,
        detail: isBlockedDupResult
          ? `${s("project_id")}: ${summary.slice(0, 76)}`
          : `${s("project_id")} tool result: ${summary.slice(0, 62)}`,
        color: ev.success ? "#15803d" : isBlockedDupResult ? "#b45309" : "#dc2626",
      };
    }
    case "factory_capability_started": {
      const kind = s("capability_kind").toLowerCase();
      const tag = kind === "tool" ? "AI TOOL" : kind === "contract" ? "CTX" : "HOOK";
      return {
        badge: `${tag} · ${s("capability_name")}`,
        detail: `${s("factory_id")}: ${s("arguments_summary").slice(0, 64)}`,
        color: "#ea580c",
      };
    }
    case "factory_capability_completed": {
      const kind = s("capability_kind").toLowerCase();
      const tag = kind === "tool" ? "AI TOOL" : kind === "contract" ? "CTX" : "HOOK";
      return {
        badge: `${tag} ${ev.success ? "✓" : "!"} · ${s("capability_name")}`,
        detail: `${s("factory_id")}: ${s("result_summary").slice(0, 64)}`,
        color: ev.success ? "#15803d" : "#dc2626",
      };
    }
    case "responder_failed":
    case "categorization_failed":
    case "outbound_compose_failed":
      return {
        badge: "LLM FAILED",
        detail: s("error").slice(0, 80) || "Call failed",
        color: "#dc2626",
      };
    case "outbound_queued": {
      const item = ev.item as { source_component?: string; kind?: string } | undefined;
      const rawKind = (item?.kind ?? "item").toLowerCase();
      const kindLabel =
        rawKind === "progress_report"
          ? "PROGRESS"
          : rawKind === "result"
            ? "RESULT"
            : rawKind === "blocker"
              ? "BLOCKER"
              : rawKind === "question"
                ? "QUESTION"
                : rawKind.toUpperCase();
      return {
        badge: `BUS IN · ${kindLabel}`,
        detail: `${item?.source_component ?? "component"} published ${rawKind} (${n("pending_count")} queued)`,
        color:
          rawKind === "result"
            ? "#15803d"
            : rawKind === "blocker"
              ? "#dc2626"
              : rawKind === "question"
                ? "#d97706"
                : "#0f766e",
      };
    }
    case "outbound_compose_started":
      return {
        badge: "BUS COMPOSING",
        detail: `Outbound Composer calling ${s("model") || "unknown"}`,
        color: "#15803d",
      };
    case "outbound_compose_completed":
      return {
        badge: "BUS COMPOSED",
        detail: `${s("model") || "unknown"} grouped ${n("item_count")}→1 (${n("output_tokens")} out)`,
        color: "#15803d",
      };
    case "outbound_delivered": {
      const items = Array.isArray(ev.items) ? (ev.items as { kind?: string }[]) : [];
      const kinds = Array.from(
        new Set(
          items
            .map((it) => (it.kind ?? "").toLowerCase())
            .filter(Boolean)
            .map((k) => (k === "progress_report" ? "PROGRESS" : k.toUpperCase()))
        )
      );
      const kindSuffix = kinds.length > 0 ? ` · ${kinds.join("+")}` : "";
      return {
        badge: ev.composed
          ? `CHAT a${n("seq")} (COMPOSED${kindSuffix})`
          : `CHAT a${n("seq")} (DIRECT${kindSuffix})`,
        detail: ev.composed
          ? `Delivered grouped update on ${s("model") || "unknown"} → local Chat`
          : `Delivered unchanged passthrough (0 composer LLM calls) → local Chat`,
        color: ev.composed ? "#15803d" : "#0e7490",
      };
    }
    case "assistant_replied":
      return {
        badge: `CHAT a${n("seq")}`,
        detail: `Assistant replied on ${s("lane")}`,
        color: "#15803d",
      };
    case "work_queued":
      return {
        badge: `TODO ${s("work_id")}`,
        detail: `Queued on ${s("project_id")} (p=${n("priority")}): ${s("title")}`,
        color: "#7e22ce",
      };
    case "work_activated":
      return {
        badge: `ACTIVE ${s("work_id")}`,
        detail: `Claimed on ${s("project_id")}: ${s("title")}`,
        color: "#ea580c",
      };
    case "project_properties_updated":
      return {
        badge: `PROP ${s("git_repo_state").toUpperCase()}`,
        detail: `${s("project_id")} git_repo=${s("git_repo_state")}${s("workspace_path") ? ` (${host("worker_id")}:${s("workspace_path")})` : ""}${ev.builder_paused ? " [PAUSED]" : ""}`,
        color: s("git_repo_state") === "acquired" ? "#15803d" : "#b45309",
      };
    case "builder_thread_updated":
      return {
        badge: `${s("harness").toUpperCase() || "PI"} ${s("status").toUpperCase()}`,
        detail: `${s("project_id")} [${s("ownership")} @ ${host("worker_id")}] ${s("model") || ""}`,
        color: s("status") === "busy" ? "#ea580c" : s("status") === "error" ? "#dc2626" : "#0e7490",
      };
    case "builder_tool_activity":
      return {
        badge: `TOOL ${s("phase") === "started" ? "▶" : ev.is_error ? "!" : "✓"} ${s("tool_name")}`,
        detail: `${s("project_id")}: ${s("summary").slice(0, 72)}`,
        color: s("phase") === "started" ? "#ea580c" : ev.is_error ? "#dc2626" : "#0e7490",
      };
    case "feeder_dispatched":
      return {
        badge: `FEED ${s("mode").toUpperCase()}`,
        detail: `${s("project_id")} AI → ${s("harness")} (${host("worker_id")}): ${s("prompt_preview").slice(0, 64)}`,
        color: s("mode") === "steer" ? "#dc2626" : "#0e7490",
      };
    case "builder_checkpoint_received": {
      const reason = s("reason");
      const shortReason =
        reason === "scheduled_tick"
          ? "TICK"
          : reason === "agent_settled"
            ? "SETTLED"
            : reason.toUpperCase();
      return {
        badge: shortReason ? `CHECKPOINT · ${shortReason}` : "CHECKPOINT",
        detail: `${s("project_id")} ${s("harness")} (${reason}) → Project Floor AI`,
        color: reason === "scheduled_tick" ? "#0e7490" : "#15803d",
      };
    }
    case "lease_updated": {
      const state = s("state") || "active";
      const harness = s("harness");
      const role = s("role");
      const access = s("access");
      const claimed = Array.isArray(ev.claimed_work_ids)
        ? (ev.claimed_work_ids as string[]).join(", ")
        : "";
      const owned = Array.isArray(ev.owned_paths)
        ? (ev.owned_paths as string[]).join(", ")
        : "";
      const skills = Array.isArray(ev.skills)
        ? (ev.skills as string[]).join(", ")
        : "";
      const note = s("note");
      const leaseColor =
        access === "read_only" && state === "active"
          ? "#0284c7"
          : state === "active"
            ? "#0e7490"
            : state === "negotiating"
              ? "#ea580c"
              : state === "waiting_for_user"
                ? "#d97706"
                : state === "settled"
                  ? "#15803d"
                  : "#64748b";
      const roTag = access === "read_only" ? " [RO]" : "";
      const targetPrefix = harness ? ` ${harness}${role ? `[${role}]` : ""}${roTag}` : roTag;
      const tid = s("thread_id");
      const tidPart = tid ? ` · tid=${tid.length > 14 ? tid.slice(0, 8) : tid}` : "";
      const scopePart = owned ? ` · scope=${owned}` : "";
      const skillsPart = skills ? ` · skills=[${skills}]` : "";
      return {
        badge: `LEASE ${state.toUpperCase()}`,
        detail: `${s("project_id")}${targetPrefix} r${n("stack_revision")} [${claimed || "none"}]${tidPart}${scopePart}${skillsPart}${note ? ` · ${note.slice(0, 64)}` : ""}`,
        color: leaseColor,
      };
    }
    case "specialist_agent_updated": {
      const status = (s("status") || "running").toLowerCase();
      const pid = s("project_id");
      const name = s("profile_name") || s("profile_id") || "agent";
      const targetH = s("target_harness");
      const summary = s("summary");
      const findings = Array.isArray(ev.findings) ? (ev.findings as string[]) : [];
      const badge =
        status === "running"
          ? "AGENT RUNNING"
          : status === "pass"
            ? "AGENT PASS"
            : status === "findings"
              ? `AGENT FINDINGS (${findings.length || 1})`
              : status === "escalate"
                ? "AGENT ESCALATE"
                : "AGENT ERROR";
      const color =
        status === "running"
          ? "#ea580c"
          : status === "pass"
            ? "#15803d"
            : status === "findings" || status === "escalate"
              ? "#d97706"
              : "#dc2626";
      const detailTail =
        findings.length > 0 ? findings[0] : summary || s("trigger");
      return {
        badge,
        detail: `${pid} · ${name}${targetH ? ` (${targetH})` : ""} → PM${detailTail ? ` · ${truncatePreview(detailTail, 96)}` : ""}`,
        color,
      };
    }
    case "project_signal_emitted": {
      const kind = (s("source_kind") || "listener").toLowerCase();
      const pid = s("project_id");
      const label = s("source_label") || s("source_id") || "signal";
      const reason = s("trigger_reason");
      const proposed = Array.isArray(ev.proposed_work_titles)
        ? (ev.proposed_work_titles as string[])
        : [];
      const doneIds = Array.isArray(ev.completed_work_ids)
        ? (ev.completed_work_ids as string[])
        : [];
      const badge =
        kind === "quota_strategist"
          ? "QUOTA STRATEGIST → DOCK"
          : kind === "goal_director"
            ? "GOAL DIRECTOR → DOCK"
            : kind === "scheduler"
              ? "SCHEDULER → DOCK"
              : kind === "timer"
                ? "TIMER → DOCK"
                : kind === "agent"
                  ? "AGENT → DOCK"
                  : "HOOK → DOCK";
      const color =
        kind === "quota_strategist"
          ? "#0d9488"
          : kind === "goal_director"
            ? "#d97706"
            : kind === "scheduler" || kind === "timer"
              ? "#1d4ed8"
              : kind === "agent"
                ? "#7e22ce"
                : "#0e7490";
      const tail =
        proposed.length > 0
          ? `proposes: ${proposed.join(", ")}`
          : doneIds.length > 0
            ? `done=[${doneIds.join(", ")}]`
            : s("summary");
      return {
        badge,
        detail: `${pid} · ${label} (${reason}) → DOCK${tail ? ` · ${truncatePreview(tail, 96)}` : ""}`,
        color,
      };
    }
    case "question_prompt_updated": {
      const promptObj =
        ev.prompt && typeof ev.prompt === "object"
          ? (ev.prompt as Record<string, unknown>)
          : {};
      const status = String(promptObj.status ?? "pending").toLowerCase();
      const title = String(promptObj.title ?? "Question");
      const harness = typeof promptObj.harness === "string" ? promptObj.harness : "";
      const badge =
        status === "pending"
          ? harness
            ? `${harness.toUpperCase()} · ASK`
            : "QUESTION · ASK"
          : status === "answered_by_pm"
            ? "QUESTION · PM"
            : status === "answered"
              ? "QUESTION · ANS"
              : "QUESTION · CLOSED";
      const color =
        status === "pending"
          ? "#d97706"
          : status === "answered" || status === "answered_by_pm"
            ? "#15803d"
            : "#64748b";
      return {
        badge,
        detail: `${title} (${status})`,
        color,
      };
    }
    case "goal_director_status": {
      const status = (s("status") || "updated").toLowerCase();
      const summary = s("summary");
      const model = s("model");
      const outTok = n("output_tokens");
      const badge =
        status === "started" || status === "calling"
          ? "GOAL DIRECTOR · RUN"
          : status === "completed"
            ? "GOAL DIRECTOR · DONE"
            : status === "failed"
              ? "GOAL DIRECTOR · ERR"
              : status === "pending_veto"
                ? "GOAL VETO · COUNTDOWN"
                : status === "awaiting_approval"
                  ? "GOAL PROPOSAL"
                  : status === "vetoed"
                    ? "GOAL VETOED"
                    : status === "dispatched"
                      ? "GOAL DISPATCHED"
                      : status === "goal_updated"
                        ? "GLOBAL GOAL"
                        : status === "goal_deleted"
                          ? "GOAL DELETED"
                          : status === "policy_updated"
                            ? "GOAL POLICY"
                            : "GOAL DIRECTOR";
      const color =
        status === "started" ||
        status === "calling" ||
        status === "pending_veto" ||
        status === "awaiting_approval"
          ? "#d97706"
          : status === "completed"
            ? "#15803d"
            : status === "dispatched"
              ? "#0284c7"
              : status === "failed"
                ? "#dc2626"
                : status === "goal_updated"
                  ? "#7c3aed"
                  : "#475569";
      const tokPart = outTok > 0 ? ` (${outTok} out)` : "";
      const modelPart = model ? `${model}${tokPart} · ` : "";
      return {
        badge,
        detail: `${modelPart}${summary ? summary.slice(0, 120) : status}`,
        color,
      };
    }
    case "scheduler_pinged_agent": {
      const pid = s("project_id");
      const prof = s("profile_id");
      const srcKind = (s("source_kind") || "scheduler").toLowerCase();
      const reason = s("trigger_reason");
      const req = [s("required_harness"), s("required_model")].filter(Boolean).join(" · ");
      return {
        badge: srcKind === "listener" ? "HOOK → AGENT" : "SCHEDULER → AGENT",
        detail: `${prof} woken for ${pid} (${reason})${req ? ` [${req}]` : ""}`,
        color: "#ea580c",
      };
    }
    case "pm_inbox_updated": {
      const pid = s("project_id");
      const act =
        ev.active && typeof ev.active === "object"
          ? (ev.active as { source_kind?: string; label?: string })
          : null;
      const queued = Array.isArray(ev.queued)
        ? (ev.queued as Array<{ source_kind?: string; label?: string }>)
        : [];
      const actStr = act
        ? `active=[${(act.source_kind || "msg").toUpperCase()}] ${act.label || ""}`
        : "idle";
      const qStr =
        queued.length > 0
          ? ` · queued(${queued.length}): ${queued
              .map((q) => `[${(q.source_kind || "msg").toUpperCase()}]`)
              .join(", ")}`
          : "";
      return {
        badge: queued.length > 0 ? `PM INBOX Q·${queued.length}` : act ? "PM INBOX" : "PM INBOX IDLE",
        detail: `${pid} · ${actStr}${qStr}`,
        color: queued.length > 0 ? "#ea580c" : act ? "#0e7490" : "#64748b",
      };
    }
    case "read_only_pm_consult_updated": {
      const pid = s("project_id");
      const req = s("requester_profile_id") || "agent";
      const st = s("status") || "running";
      const q = s("question_preview");
      const ans = s("answer_preview");
      const toks =
        typeof ev.input_tokens === "number" && (ev.input_tokens > 0 || (typeof ev.output_tokens === "number" && ev.output_tokens > 0))
          ? ` (${ev.input_tokens}/${ev.output_tokens} tok)`
          : "";
      return {
        badge: st === "running" ? "RO·PM CONSULT" : st === "failed" ? "RO·PM ERR" : "RO·PM ANSWER",
        detail: `${req} ↔ RO·PM(${pid})${toks}: ${ans || q}`,
        color: st === "failed" ? "#dc2626" : st === "running" ? "#06b6d4" : "#0e7490",
      };
    }
    case "scheduled_task_changed": {
      const pid = s("project_id");
      const title = s("title") || s("task_id");
      const action = s("action") || "upserted";
      const kind = s("schedule_kind") === "interval"
        ? `↻ ${ev.interval_secs ?? 0}s`
        : "1× one-shot";
      const reqH = s("required_harness");
      const reqM = s("required_model");
      const req = [reqH, reqM].filter(Boolean).join(" · ");
      return {
        badge:
          action === "deleted"
            ? "SCHEDULE REMOVED"
            : action === "fired"
              ? "SCHEDULER FIRED"
              : action === "self_tuned"
                ? "AGENT SELF-TUNED"
                : action === "skipped_unchanged"
                  ? "SCHEDULER SKIP (UNCHANGED)"
                  : action === "skipped_in_flight"
                    ? "SCHEDULER SKIP (IN-FLIGHT)"
                    : "SCHEDULE ARMED",
        detail: `${pid} · ${title} (${kind})${req ? ` [${req}]` : ""}`,
        color:
          action === "fired"
            ? "#ea580c"
            : action === "self_tuned"
              ? "#15803d"
              : action === "deleted" || action === "skipped_unchanged" || action === "skipped_in_flight"
                ? "#64748b"
                : "#1d4ed8",
      };
    }
    case "agent_profile_changed": {
      const pid = s("project_id");
      const name = s("profile_name") || s("profile_id");
      const action = s("action") || "upserted";
      const parts: string[] = [];
      if (ev.has_stack_drained_listener) parts.push("on_stack_drained");
      if (ev.has_agent_settled_listener) parts.push("on_agent_settled");
      if (typeof ev.timer_interval_secs === "number" && ev.timer_interval_secs > 0) {
        parts.push(`timer:${ev.timer_interval_secs}s`);
      }
      return {
        badge: action === "deleted" ? "AGENT REMOVED" : "TRIGGER ARMED",
        detail: `${pid} · ${name}${parts.length > 0 ? ` [${parts.join(", ")}]` : ""}`,
        color: action === "deleted" ? "#64748b" : "#0f766e",
      };
    }
    case "workspace_tree_snapshot": {
      const count = Array.isArray(ev.entries) ? ev.entries.length : 0;
      return {
        badge: "FS TREE",
        detail: `${s("project_id")} workspace synced (${count} entries)`,
        color: "#0f766e",
      };
    }
    case "workspace_worktrees_snapshot": {
      const count = Array.isArray(ev.worktrees) ? ev.worktrees.length : 0;
      return {
        badge: "WORKTREES",
        detail: `${s("project_id")} (${count} git worktree${count === 1 ? "" : "s"})`,
        color: "#1d4ed8",
      };
    }
    case "workspace_replicated": {
      const bytes = n("bytes_transferred");
      const sizeStr =
        bytes === 0
          ? "0 B (up-to-date)"
          : bytes < 1024
            ? `${bytes} B`
            : `${(bytes / 1024).toFixed(1)} KB`;
      const dirty = ev.dirty_snapshot ? " · dirty" : "";
      return {
        badge: "JIT SYNC",
        detail: `${s("project_id")}: ${host("source_worker_id")} → ${host("target_worker_id")} (${sizeStr}${dirty})`,
        color: "#7c3aed",
      };
    }
    case "workspace_file_edited": {
      const paths = Array.isArray(ev.paths) ? (ev.paths as string[]) : [];
      const add = n("added_lines");
      const rem = n("removed_lines");
      const delta = add > 0 || rem > 0 ? ` (+${add} -${rem})` : "";
      return {
        badge: "FS EDIT",
        detail: `${s("project_id")} [${s("harness")}/${s("tool_name")}]: ${paths.join(", ")}${delta}`,
        color: "#ea580c",
      };
    }
    case "llm_usage_recorded": {
      const inp = n("input_tokens");
      const out = n("output_tokens");
      const cached = n("cached_input_tokens");
      const label = s("source_label") || formatTokenLaneLabel(s("lane"));
      const model = s("model") ? ` · ${s("model")}` : "";
      const cacheStr = cached > 0 ? `, ${formatCompactTokens(cached)} cached` : "";
      return {
        badge: "LLM TOK",
        detail: `${label}${model}: ${formatCompactTokens(inp + out)} tok (${formatCompactTokens(inp)} in / ${formatCompactTokens(out)} out${cacheStr})`,
        color: "#0284c7",
      };
    }
    case "builder_token_usage": {
      const inp = n("input_tokens");
      const out = n("output_tokens");
      const cached = n("cached_input_tokens");
      const harness = s("harness") || "builder";
      const model = s("model") ? ` · ${s("model")}` : "";
      const cacheStr = cached > 0 ? `, ${formatCompactTokens(cached)} cached` : "";
      return {
        badge: `${harness.toUpperCase()} TOK`,
        detail: `${s("project_id")}${model}: +${formatCompactTokens(inp + out)} tok (${formatCompactTokens(inp)} in / ${formatCompactTokens(out)} out${cacheStr})`,
        color: "#7c3aed",
      };
    }
    case "composable_context_updated": {
      const name = s("name") || s("context_id") || "context";
      const kind = s("kind") || "law";
      const scope = s("scope") || "global";
      const action = s("action") || "updated";
      return {
        badge: "CONTEXT",
        detail: `${action} ${kind} "${name}" (${scope})`,
        color: "#0f766e",
      };
    }
    case "placement_decision_recorded": {
      const dec =
        ev.decision && typeof ev.decision === "object"
          ? (ev.decision as Record<string, unknown>)
          : null;
      const chosen =
        (dec && typeof dec.chosen_label === "string" && dec.chosen_label) ||
        (dec && typeof dec.chosen_node_id === "string" && dec.chosen_node_id) ||
        s("chosen_label") ||
        s("target_node") ||
        "cluster";
      const proj =
        (dec && typeof dec.project_id === "string" && dec.project_id) ||
        s("project_id") ||
        "";
      const reason =
        (dec && typeof dec.task_summary === "string" && dec.task_summary) ||
        s("reason") ||
        "";
      return {
        badge: "PLACEMENT",
        detail: `${proj ? `${proj} → ` : ""}${chosen}${reason ? ` · ${reason.slice(0, 64)}` : ""}`,
        color: "#2563eb",
      };
    }
    default:
      return {
        badge: ev.type.toUpperCase(),
        detail: s("project_id") || s("title") || s("summary") || "",
        color: "#64748b",
      };
  }
}

function parseReplyContext(raw: unknown): ReplyContextDto | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  const str = (k: string): string | null =>
    typeof obj[k] === "string" && (obj[k] as string).trim().length > 0
      ? (obj[k] as string).trim()
      : null;
  const ctx: ReplyContextDto = {
    reply_to_message_id: str("reply_to_message_id"),
    prompt_id: str("prompt_id"),
    project_id: str("project_id"),
    question_title: str("question_title"),
    question_preview: str("question_preview"),
  };
  if (
    !ctx.reply_to_message_id &&
    !ctx.prompt_id &&
    !ctx.project_id &&
    !ctx.question_title &&
    !ctx.question_preview
  ) {
    return null;
  }
  return ctx;
}

function buildStudioReplyContextFromMsg(m: ChatMessageItem): ReplyContextDto {
  const qp = (m.widgets ?? []).find((w) => w.kind === "question_prompt");
  const projectId =
    m.project_id ?? (qp && qp.kind === "question_prompt" ? qp.project_id : null) ?? null;
  const title =
    (qp && qp.kind === "question_prompt" ? qp.title : null) ||
    (projectId ? `Project Floor (${projectId})` : m.lane ? `Anvil (${m.lane})` : "Anvil Question");
  const rawPreview =
    (qp && qp.kind === "question_prompt" && qp.questions?.[0]?.question) || m.content || "";
  const cleaned = rawPreview.replace(/[`*#]+/g, "").replace(/\s+/g, " ").trim();
  const preview = cleaned.length > 180 ? `${cleaned.slice(0, 179).trimEnd()}…` : cleaned;
  return {
    reply_to_message_id: m.id,
    prompt_id: qp && qp.kind === "question_prompt" ? qp.prompt_id : null,
    project_id: projectId,
    question_title: title,
    question_preview: preview || null,
  };
}

function extractChatItem(ev: VizEvent): ChatMessageItem | null {
  if (ev.type === "message_stored") {
    const seq = Number(ev.seq ?? 0);
    const id = String(ev.id ?? `m-${seq}`);
    const sender = String(ev.sender ?? "user");
    const content = String(ev.content ?? "");
    const source_surface =
      typeof ev.source_surface === "string" && ev.source_surface.trim().length > 0
        ? ev.source_surface.trim()
        : null;
    const origin_node =
      typeof ev.origin_node === "string" && ev.origin_node.trim().length > 0
        ? ev.origin_node.trim()
        : null;
    const destination =
      typeof ev.destination === "string" && ev.destination.trim().length > 0
        ? ev.destination.trim()
        : "local_chat";
    const reply_context = parseReplyContext(ev.reply_context);
    return {
      id,
      seq,
      sender,
      content,
      source_surface,
      origin_node,
      destination,
      project_id: reply_context?.project_id ?? null,
      reply_context,
    };
  }
  if (ev.type === "history_message_seeded") {
    const seq = Number(ev.seq ?? 0);
    const id = String(ev.id ?? `hist-${seq}`);
    const sender = String(ev.sender ?? "user");
    const content = String(ev.content ?? "");
    const project_id = typeof ev.project_id === "string" ? ev.project_id : null;
    return {
      id,
      seq,
      sender,
      content,
      lane: sender === "assistant" ? "project" : undefined,
      project_id,
    };
  }
  if (ev.type === "assistant_replied") {
    const seq = Number(ev.seq ?? 0);
    const id = String(ev.message_id ?? `a-${seq}`);
    const content = String(ev.content ?? "");
    const lane = typeof ev.lane === "string" ? ev.lane : undefined;
    const project_id = typeof ev.project_id === "string" ? ev.project_id : null;
    const burst_id = typeof ev.burst_id === "string" ? ev.burst_id : undefined;
    return { id, seq, sender: "assistant", content, lane, project_id, burst_id };
  }
  if (ev.type === "outbound_delivered") {
    const seq = Number(ev.seq ?? 0);
    const id = String(ev.message_id ?? `a-${seq}`);
    const content = String(ev.content ?? "");
    const lane = typeof ev.lane === "string" ? ev.lane : "bus";
    const project_id = typeof ev.project_id === "string" ? ev.project_id : null;
    const burst_id = typeof ev.burst_id === "string" ? ev.burst_id : undefined;
    const batch_id = typeof ev.batch_id === "string" ? ev.batch_id : undefined;
    const delivery_mode = typeof ev.mode === "string" ? ev.mode : undefined;
    const model = typeof ev.model === "string" ? ev.model : null;
    const items = Array.isArray(ev.items)
      ? (ev.items as { source_component?: string; requires_reply?: boolean; kind?: string }[])
      : [];
    const sources = items
      .map((i) => i.source_component)
      .filter((s): s is string => typeof s === "string" && s.length > 0);
    const item_kinds = Array.from(
      new Set(
        items
          .map((i) => (typeof i.kind === "string" ? i.kind.toLowerCase() : ""))
          .filter((k) => k.length > 0)
      )
    );
    const requires_reply =
      items.some((i) => Boolean(i.requires_reply)) ||
      lane === "unsure" ||
      lane === "bus_clarify";
    const widgets = parseChatWidgets(ev.widgets);
    const telemetry =
      ev.telemetry && typeof ev.telemetry === "object"
        ? (ev.telemetry as OutboundDeliveryTelemetry)
        : null;
    const destination =
      typeof ev.destination === "string" && ev.destination.trim().length > 0
        ? ev.destination.trim()
        : "local_chat";
    return {
      id,
      seq,
      sender: "assistant",
      content,
      lane,
      project_id,
      burst_id,
      batch_id,
      delivery_mode,
      composed_count: items.length,
      model,
      requires_reply,
      sources,
      item_kinds: item_kinds.length > 0 ? item_kinds : undefined,
      widgets: widgets.length > 0 ? widgets : undefined,
      telemetry,
      destination,
    };
  }
  return null;
}

interface TimelineDisplayItem {
  key: string;
  isStack: boolean;
  stackKey?: string;
  parentStackKey?: string;
  /** 1-based inclusive raw event cursor bounds (`1..=timelineEvents.length`). */
  startStep: number;
  endStep: number;
  count: number;
  projectId?: string;
  badge: string;
  detail: string;
  color: string;
  event: VizEvent;
}

function isStackableBuilderEvent(ev: VizEvent): boolean {
  return (
    ev.type === "builder_tool_activity" ||
    ev.type === "builder_thread_updated" ||
    ev.type === "workspace_tree_snapshot" ||
    ev.type === "workspace_worktrees_snapshot"
  );
}

interface ProjectTimelineSpan {
  startStep: number;
  endStep: number;
  active: boolean;
  kind?: "running" | "waiting";
  workId?: string;
  backoffReason?: string;
  backoffAttempt?: number;
  backoffMaxAttempts?: number;
  backoffNextRetryAt?: string;
}

interface ProjectTimelineMilestone {
  step: number;
  kind: "edit" | "done" | "checkpoint" | "feed" | "backoff";
  label: string;
  color: string;
}

interface ProjectSwimlaneTrack {
  projectId: string;
  slotIdx: number;
  color: string;
  spans: ProjectTimelineSpan[];
  milestones: ProjectTimelineMilestone[];
  totalEvents: number;
}

interface ParallelOverlapBand {
  startStep: number;
  endStep: number;
  count: number;
  projects: string[];
}

const PROJECT_LANE_COLORS = ["#15803d", "#2563eb", "#7e22ce", "#db2777", "#0e7490", "#ea580c"];

function buildParallelTimeline(events: VizEvent[]): {
  tracks: ProjectSwimlaneTrack[];
  overlapBands: ParallelOverlapBand[];
  maxParallel: number;
} {
  const trackOrder: string[] = [];
  const trackMap = new Map<string, ProjectSwimlaneTrack>();
  const openSpanByProject = new Map<string, ProjectTimelineSpan>();

  const ensureTrack = (pid: string): ProjectSwimlaneTrack => {
    let tr = trackMap.get(pid);
    if (!tr) {
      const slotIdx = trackOrder.length;
      trackOrder.push(pid);
      tr = {
        projectId: pid,
        slotIdx,
        color: PROJECT_LANE_COLORS[slotIdx % PROJECT_LANE_COLORS.length],
        spans: [],
        milestones: [],
        totalEvents: 0,
      };
      trackMap.set(pid, tr);
    }
    return tr;
  };

  for (let i = 0; i < events.length; i++) {
    const ev = events[i];
    const step = i + 1;
    const pid = typeof ev.project_id === "string" && ev.project_id ? ev.project_id : null;
    if (!pid) continue;

    const tr = ensureTrack(pid);
    tr.totalEvents += 1;

    const isBuilderWait =
      ev.type === "builder_thread_updated" && ev.status === "waiting";
    const isBuilderStart =
      ev.type === "feeder_dispatched" ||
      ev.type === "work_activated" ||
      (ev.type === "builder_thread_updated" && ev.status === "busy");
    const isBuilderActivity =
      ev.type === "builder_tool_activity" || ev.type === "workspace_file_edited";
    const isBuilderEnd =
      ev.type === "work_completed" ||
      ev.type === "work_cancelled" ||
      ev.type === "work_failed" ||
      (ev.type === "builder_thread_updated" &&
        (ev.status === "idle" || ev.status === "error")) ||
      (ev.type === "builder_checkpoint_received" &&
        typeof ev.reason === "string" &&
        (ev.reason.includes("settled") || ev.reason.includes("idle")));

    if (isBuilderWait) {
      const existing = openSpanByProject.get(pid);
      if (existing && existing.kind !== "waiting") {
        existing.endStep = Math.max(existing.startStep, step - 1);
        existing.active = false;
        openSpanByProject.delete(pid);
      }
      const waitSpan = openSpanByProject.get(pid);
      const bReason = typeof ev.backoff_reason === "string" ? ev.backoff_reason : undefined;
      const bAtt = typeof ev.backoff_attempt === "number" ? ev.backoff_attempt : undefined;
      const bMax = typeof ev.backoff_max_attempts === "number" ? ev.backoff_max_attempts : undefined;
      const bNext =
        typeof ev.backoff_next_retry_at === "string" ? ev.backoff_next_retry_at : undefined;
      if (!waitSpan) {
        const span: ProjectTimelineSpan = {
          startStep: step,
          endStep: step,
          active: true,
          kind: "waiting",
          backoffReason: bReason,
          backoffAttempt: bAtt,
          backoffMaxAttempts: bMax,
          backoffNextRetryAt: bNext,
        };
        tr.spans.push(span);
        openSpanByProject.set(pid, span);
      } else {
        waitSpan.endStep = step;
        waitSpan.backoffReason = bReason ?? waitSpan.backoffReason;
        waitSpan.backoffAttempt = bAtt ?? waitSpan.backoffAttempt;
        waitSpan.backoffMaxAttempts = bMax ?? waitSpan.backoffMaxAttempts;
        waitSpan.backoffNextRetryAt = bNext ?? waitSpan.backoffNextRetryAt;
      }
      tr.milestones.push({
        step,
        kind: "backoff",
        label: `#${step} WAIT (${bReason ?? "provider backoff"}${
          bAtt != null ? (bMax != null ? ` ${bAtt}/${bMax}` : ` #${bAtt}`) : ""
        })`,
        color: "#d97706",
      });
    } else if (isBuilderStart || (isBuilderActivity && !openSpanByProject.has(pid))) {
      const existing = openSpanByProject.get(pid);
      if (existing && existing.kind === "waiting") {
        existing.endStep = Math.max(existing.startStep, step - 1);
        existing.active = false;
        openSpanByProject.delete(pid);
      }
      if (!openSpanByProject.has(pid)) {
        const span: ProjectTimelineSpan = {
          startStep: step,
          endStep: step,
          active: true,
          kind: "running",
          workId: typeof ev.work_id === "string" ? ev.work_id : undefined,
        };
        tr.spans.push(span);
        openSpanByProject.set(pid, span);
      }
    }

    const curSpan = openSpanByProject.get(pid);
    if (curSpan) {
      curSpan.endStep = step;
    }

    if (isBuilderEnd && curSpan) {
      curSpan.endStep = step;
      curSpan.active = false;
      openSpanByProject.delete(pid);
    }

    if (ev.type === "workspace_file_edited") {
      const paths = Array.isArray(ev.paths) ? (ev.paths as string[]).join(", ") : "files";
      tr.milestones.push({
        step,
        kind: "edit",
        label: `#${step} FS EDIT: ${paths}`,
        color: "#ea580c",
      });
    } else if (ev.type === "work_completed") {
      const wid = typeof ev.work_id === "string" ? ev.work_id : "task";
      tr.milestones.push({
        step,
        kind: "done",
        label: `#${step} DONE: ${wid}`,
        color: "#15803d",
      });
    } else if (
      ev.type === "builder_checkpoint_received" &&
      typeof ev.reason === "string" &&
      ev.reason.includes("settled")
    ) {
      tr.milestones.push({
        step,
        kind: "checkpoint",
        label: `#${step} CHECKPOINT (${ev.reason})`,
        color: "#0f766e",
      });
    } else if (ev.type === "feeder_dispatched") {
      tr.milestones.push({
        step,
        kind: "feed",
        label: `#${step} DISPATCH (${typeof ev.harness === "string" ? ev.harness : "builder"})`,
        color: "#0284c7",
      });
    }
  }

  for (const span of openSpanByProject.values()) {
    span.endStep = Math.max(span.endStep, events.length);
  }

  const tracks = trackOrder.map((id) => trackMap.get(id)!);

  const overlapBands: ParallelOverlapBand[] = [];
  let maxParallel = 0;

  // O(S log S) sweep-line over span boundaries instead of O(N * T * S) per-step scan
  type Boundary = { step: number; delta: 1 | -1; projectId: string };
  const boundaries: Boundary[] = [];
  for (const tr of tracks) {
    for (const sp of tr.spans) {
      if (sp.endStep >= sp.startStep) {
        boundaries.push({ step: sp.startStep, delta: 1, projectId: tr.projectId });
        boundaries.push({ step: sp.endStep + 1, delta: -1, projectId: tr.projectId });
      }
    }
  }
  boundaries.sort((a, b) => a.step - b.step);

  const activeCounts = new Map<string, number>();
  let bi = 0;
  let curBand: ParallelOverlapBand | null = null;
  while (bi < boundaries.length) {
    const step = boundaries[bi].step;
    while (bi < boundaries.length && boundaries[bi].step === step) {
      const { projectId, delta } = boundaries[bi];
      const next = (activeCounts.get(projectId) ?? 0) + delta;
      if (next <= 0) activeCounts.delete(projectId);
      else activeCounts.set(projectId, next);
      bi++;
    }
    const nextStep = bi < boundaries.length ? boundaries[bi].step : events.length + 1;
    const segEnd = Math.min(events.length, nextStep - 1);
    if (step <= segEnd && activeCounts.size > 0) {
      const count = activeCounts.size;
      if (count > maxParallel) maxParallel = count;
      if (count >= 2) {
        const activeHere = Array.from(activeCounts.keys());
        if (curBand && curBand.endStep === step - 1) {
          curBand.endStep = segEnd;
          curBand.count = Math.max(curBand.count, count);
          for (const p of activeHere) {
            if (!curBand.projects.includes(p)) curBand.projects.push(p);
          }
        } else {
          curBand = {
            startStep: step,
            endStep: segEnd,
            count,
            projects: activeHere,
          };
          overlapBands.push(curBand);
        }
      } else {
        curBand = null;
      }
    } else if (activeCounts.size < 2) {
      curBand = null;
    }
  }

  return { tracks, overlapBands, maxParallel };
}

function buildTimelineDisplayItems(
  events: VizEvent[],
  stackBuilder: boolean,
  expandedStacks: Record<string, boolean>
): TimelineDisplayItem[] {
  const out: TimelineDisplayItem[] = [];
  let i = 0;
  while (i < events.length) {
    const ev = events[i];
    if (stackBuilder && isStackableBuilderEvent(ev)) {
      let j = i + 1;
      while (j < events.length && isStackableBuilderEvent(events[j])) {
        j++;
      }
      const runLen = j - i;
      if (runLen >= 2) {
        const startStep = i + 1;
        const endStep = j;
        const projectCounts = new Map<string, number>();
        for (let k = i; k < j; k++) {
          const p = typeof events[k].project_id === "string" ? (events[k].project_id as string) : "builder";
          projectCounts.set(p, (projectCounts.get(p) ?? 0) + 1);
        }
        const distinctProjects = Array.from(projectCounts.keys());
        const isParallelRun = distinctProjects.length >= 2;
        const primaryPid = distinctProjects[0] ?? "builder";
        const stackKey = `bstack-${startStep}-${isParallelRun ? "parallel" : primaryPid}`;

        if (expandedStacks[stackKey]) {
          for (let k = i; k < j; k++) {
            const raw = events[k];
            const info = describeTimelineEvent(raw);
            out.push({
              key: `raw-${k + 1}-${raw.type}`,
              isStack: false,
              parentStackKey: stackKey,
              startStep: k + 1,
              endStep: k + 1,
              count: 1,
              projectId: typeof raw.project_id === "string" ? raw.project_id : undefined,
              badge: info.badge,
              detail: info.detail,
              color: info.color,
              event: raw,
            });
          }
        } else {
          const toolCounts = new Map<string, number>();
          let errorCount = 0;
          let toolOps = 0;
          let lastSummary = "";
          for (let k = i; k < j; k++) {
            const r = events[k];
            if (r.type === "builder_tool_activity") {
              if (r.phase === "started") {
                const tn = typeof r.tool_name === "string" && r.tool_name ? r.tool_name : "tool";
                toolCounts.set(tn, (toolCounts.get(tn) ?? 0) + 1);
                toolOps++;
              }
              if (r.is_error) errorCount++;
              if (typeof r.summary === "string" && r.summary.trim()) {
                lastSummary = r.summary.trim().slice(0, 48);
              }
            }
          }
          const topTools = Array.from(toolCounts.entries())
            .sort((a, b) => b[1] - a[1])
            .slice(0, 3)
            .map(([name, cnt]) => `${cnt} ${name}`)
            .join(", ");
          const lastEv = events[j - 1];
          const isLiveRunning =
            lastEv.type === "builder_tool_activity" && lastEv.phase === "started";
          const color = errorCount > 0
            ? "#dc2626"
            : isParallelRun
              ? "#7e22ce"
              : isLiveRunning
                ? "#ea580c"
                : "#0e7490";
          const projSummary = isParallelRun
            ? Array.from(projectCounts.entries())
                .map(([p, c]) => `${p} ×${c}`)
                .join(" ∥ ")
            : primaryPid;
          const detailParts = [
            projSummary,
            topTools || `${runLen} builder updates`,
            errorCount > 0 ? `${errorCount} err` : "",
            !isParallelRun && lastSummary ? `last: ${lastSummary}` : "",
          ].filter(Boolean);
          out.push({
            key: stackKey,
            isStack: true,
            stackKey,
            startStep,
            endStep,
            count: runLen,
            projectId: isParallelRun ? undefined : primaryPid,
            badge: isParallelRun
              ? `∥ PARALLEL ×${toolOps > 0 ? toolOps : runLen}`
              : `BUILDER ×${toolOps > 0 ? toolOps : runLen}`,
            detail: `${detailParts.join(" · ")} (#${startStep}..#${endStep})`,
            color,
            event: lastEv,
          });
        }
        i = j;
        continue;
      }
    }
    const info = describeTimelineEvent(ev);
    out.push({
      key: `raw-${i + 1}-${ev.type}`,
      isStack: false,
      startStep: i + 1,
      endStep: i + 1,
      count: 1,
      projectId: typeof ev.project_id === "string" ? ev.project_id : undefined,
      badge: info.badge,
      detail: info.detail,
      color: info.color,
      event: ev,
    });
    i++;
  }
  return out;
}

function reconcileChatLists(
  prev: ChatMessageItem[],
  next: ChatMessageItem[]
): ChatMessageItem[] {
  if (prev.length === 0) return next;
  const prevByKey = new Map<string, ChatMessageItem>();
  for (const item of prev) {
    prevByKey.set(`${item.id}:${item.seq}`, item);
  }
  let allSame = prev.length === next.length;
  const merged = next.map((item, idx) => {
    const existing = prevByKey.get(`${item.id}:${item.seq}`);
    if (
      existing &&
      existing.sender === item.sender &&
      existing.content === item.content &&
      existing.destination === item.destination &&
      existing.lane === item.lane &&
      existing.requires_reply === item.requires_reply &&
      (existing.widgets?.length ?? 0) === (item.widgets?.length ?? 0)
    ) {
      if (allSame && prev[idx] !== existing) allSame = false;
      return existing;
    }
    allSame = false;
    return item;
  });
  return allSame ? prev : merged;
}

function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState(() => window.matchMedia(query).matches);
  useEffect(() => {
    const media = window.matchMedia(query);
    const update = () => setMatches(media.matches);
    update();
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, [query]);
  return matches;
}

export default function App() {
  const bridgeRef = useRef<WasmIsoBridge | null>(null);
  const viewportRef = useRef<IsoViewportHandle | null>(null);
  const chatMessagesRef = useRef<HTMLDivElement | null>(null);
  const chatMessagesContentRef = useRef<HTMLDivElement | null>(null);
  const detachedChatMessagesRef = useRef<HTMLDivElement | null>(null);
  const detachedChatMessagesContentRef = useRef<HTMLDivElement | null>(null);
  const chatStickToBottomRef = useRef<boolean>(true);
  const detachedChatStickToBottomRef = useRef<boolean>(true);
  const chatPrevDockedVisibleRef = useRef<boolean>(false);
  const chatPrevDockedDestRef = useRef<string>("local_chat");
  const chatPrevDockedCountRef = useRef<number>(0);
  const chatPrevDetachedVisibleRef = useRef<boolean>(false);
  const chatPrevDetachedDestRef = useRef<string>("local_chat");
  const chatPrevDetachedCountRef = useRef<number>(0);
  const chatInputRef = useRef<HTMLInputElement | null>(null);

  const [wasmReady, setWasmReady] = useState(false);
  const [wasmError, setWasmError] = useState<string | null>(null);
  const [connectedToRustServer, setConnectedToRustServer] = useState(false);
  const [llmStatus, setLlmStatus] = useState<LlmProviderStatus | null>(null);

  // `?showcase` plays a scripted iso-motion edit of a real recording offline (`&cut=promo` for
  // the promo cut); `?showcase=hold` waits for `window.__isoMotion.play()` (used by the recorder).
  const showcaseParams = useMemo(() => new URLSearchParams(window.location.search), []);
  const showcaseMode = showcaseParams.has("showcase");
  const initialLiveIso =
    !showcaseMode &&
    (window.location.pathname === "/live" ||
      window.location.pathname === "/live/" ||
      showcaseParams.get("mode") === "live" ||
      showcaseParams.has("live"));
  const [liveIsoMode, setLiveIsoMode] = useState<boolean>(initialLiveIso);
  const showcaseBoard = useMemo(() => pickStoryboard(showcaseParams.get("cut")), [showcaseParams]);
  const showcaseAutoplay = showcaseMode && showcaseParams.get("showcase") !== "hold";
  // `&speed=0.85` slows the whole edit evenly (1 = as scripted).
  const showcaseSpeed = Math.min(2, Math.max(0.25, Number(showcaseParams.get("speed")) || 1));
  const [showcaseReady, setShowcaseReady] = useState(false);
  // Showcase renders as if connected so the chat composer and status chips look live.
  const liveUi = connectedToRustServer || showcaseMode;

  const initialUrlParams = useMemo(() => parseStudioUrl(window.location.search), []);

  const initialLayoutPrefs = useMemo<StudioLayoutPrefs>(
    () =>
      showcaseMode || initialLiveIso
        ? defaultStudioLayoutPrefs()
        : loadStudioLayoutPrefs("default"),
    [showcaseMode, initialLiveIso]
  );

  const [activeView, setActiveView] = useState<StudioWorkspaceView>(
    showcaseMode || initialLiveIso
      ? "factory"
      : initialUrlParams.view ?? initialLayoutPrefs.activeView
  );
  const [dockWidth, setDockWidth] = useState<number>(initialLayoutPrefs.dockWidth);
  const [factorySplitMode, setFactorySplitMode] = useState<boolean>(
    showcaseMode || initialLiveIso ? false : initialLayoutPrefs.factorySplitMode
  );
  const [splitFactoryWidth, setSplitFactoryWidth] = useState<number>(
    initialLayoutPrefs.splitFactoryWidth
  );
  const [detachedPanels, setDetachedPanels] = useState<Record<DetachedPanelId, FloatingPanelRect>>(
    showcaseMode || initialLiveIso
      ? defaultStudioLayoutPrefs().detachedPanels
      : initialLayoutPrefs.detachedPanels
  );
  const [floatingZOrder, setFloatingZOrder] = useState<DetachedPanelId[]>(
    initialLayoutPrefs.floatingZOrder
  );
  const viewNavRef = useRef<HTMLElement | null>(null);
  const [adminMenuOpen, setAdminMenuOpen] = useState(false);
  const adminMenuRef = useRef<HTMLDivElement | null>(null);
  const adminButtonRef = useRef<HTMLButtonElement | null>(null);
  const cmdPaletteBtnRef = useRef<HTMLButtonElement | null>(null);
  const [devToolsModalOpen, setDevToolsModalOpen] = useState(false);
  const [automationSubTab, setAutomationSubTab] = useState<"schedules" | "goals" | "agents">(
    initialUrlParams.automationSubTab ??
      (initialLayoutPrefs.automationSubTab === "schedules"
        ? "schedules"
        : initialLayoutPrefs.automationSubTab === "agents"
          ? "agents"
          : "goals")
  );

  const [renderScene, setRenderScene] = useState<RenderScene | null>(null);
  const [showGrid, setShowGrid] = useState(initialLayoutPrefs.showGrid);
  const [showFsTree, setShowFsTree] = useState(initialLayoutPrefs.showFsTree);
  const [hiddenProjects, setHiddenProjects] = useState<string[]>(
    initialLayoutPrefs.hiddenProjects
  );
  const hiddenProjectsRef = useRef<string[]>(initialLayoutPrefs.hiddenProjects);
  hiddenProjectsRef.current = hiddenProjects;
  /** A restored mat filter not yet checked against the live projects; an empty floor is never restored. */
  const restoredMatFilterRef = useRef(initialLayoutPrefs.hiddenProjects.length > 0);
  const [conveyorMotion, setConveyorMotion] = useState<ConveyorMotionMode>(
    initialLayoutPrefs.conveyorMotion
  );
  const [adoptModalOpen, setAdoptModalOpen] = useState(false);
  const [availableEditors, setAvailableEditors] = useState<EditorOption[]>([]);
  const [modelCatalog, setModelCatalog] = useState<ModelCatalogSnapshot | null>(null);
  const [preferredEditor, setPreferredEditor] = useState<string>(() => {
    try {
      return window.localStorage.getItem("anvil_preferred_editor_v1") || "auto";
    } catch {
      return "auto";
    }
  });
  const [diffModal, setDiffModal] = useState<{
    projectId: string;
    path: string;
    worktreePath?: string;
    diff: FileVisualDiff | null;
    loading: boolean;
    error: string | null;
    sourceNote?: string;
  } | null>(null);
  const [deleteWorktreeModal, setDeleteWorktreeModal] = useState<WorktreeHoverMeta | null>(null);
  const [snapStep, setSnapStep] = useState<number>(1);
  // Only the desktop column's open state is remembered. Narrow screens show the dock as a sheet over
  // the Factory, and Live Iso hides it; both start closed and never change the remembered choice.
  const [dockColumnOpen, setDockColumnOpen] = useState(
    showcaseMode ? true : initialLayoutPrefs.dockOpen
  );
  const [dockSheetOpen, setDockSheetOpen] = useState(false);
  const dockIsSheet = useMediaQuery(`(max-width: ${DOCK_SHEET_MAX_WIDTH}px)`) && !showcaseMode;
  const dockIsTransient = dockIsSheet || liveIsoMode;
  const dockIsTransientRef = useRef(dockIsTransient);
  dockIsTransientRef.current = dockIsTransient;
  const studioOpen = dockIsTransient ? dockSheetOpen : dockColumnOpen;
  const setStudioOpen = useCallback((next: React.SetStateAction<boolean>) => {
    (dockIsTransientRef.current ? setDockSheetOpen : setDockColumnOpen)(next);
  }, []);
  const dockRef = useRef<HTMLElement | null>(null);
  const dockToggleRef = useRef<HTMLButtonElement | null>(null);
  const [tab, setTab] = useState<StudioTab>(
    showcaseMode ? "chat" : (initialLayoutPrefs.dockTab as StudioTab)
  );

  // ANV-14..ANV-24 Workbench state
  const [workbenchEpoch, setWorkbenchEpoch] = useState(0);
  const [executionInbox, setExecutionInbox] = useState<ExecutionInboxDto | null>(null);
  const [inboxLoading, setInboxLoading] = useState(false);
  const [inboxError, setInboxError] = useState<string | null>(null);
  const [inboxFilter, setInboxFilter] = useState<InboxFilter>(initialUrlParams.inboxFilter);
  const [inboxLayout, setInboxLayout] = useState<InboxLayout>(initialUrlParams.inboxLayout);
  const [inboxProject, setInboxProject] = useState(initialUrlParams.inboxProject);
  const [inboxQuery, setInboxQuery] = useState(initialUrlParams.inboxQuery);
  const [chatReplyTarget, setChatReplyTarget] = useState<ReplyContextDto | null>(null);
  const [highlightedChatMsgId, setHighlightedChatMsgId] = useState<string | null>(null);
  const chatHighlightTimerRef = useRef<number | null>(null);
  const [chatMessageLimit, setChatMessageLimit] = useState<number>(DEFAULT_CHAT_MESSAGE_WINDOW);
  const chatMessageLimitRef = useRef<number>(DEFAULT_CHAT_MESSAGE_WINDOW);
  chatMessageLimitRef.current = chatMessageLimit;
  const visibleChatMessagesRef = useRef<ChatMessageItem[]>([]);
  const pendingChatScrollAnchorRef = useRef<{
    target: "docked" | "detached";
    prevScrollHeight: number;
    prevScrollTop: number;
  } | null>(null);
  const pendingChatJumpIdRef = useRef<string | null>(null);
  const [builderMilestoneLimit, setBuilderMilestoneLimit] = useState<number>(
    DEFAULT_BUILDER_MILESTONE_WINDOW
  );
  const [builderVerbatimLimit, setBuilderVerbatimLimit] = useState<number>(
    DEFAULT_BUILDER_VERBATIM_WINDOW
  );
  const [showAllEvidenceFiles, setShowAllEvidenceFiles] = useState<boolean>(false);

  const focusAndHighlightChatDomNode = useCallback((messageId: string): boolean => {
    const target =
      document.getElementById(`studio-chat-msg-${messageId}`) ||
      document.getElementById(`det-chat-msg-${messageId}`);
    if (!target) return false;
    chatStickToBottomRef.current = false;
    detachedChatStickToBottomRef.current = false;
    target.scrollIntoView({ behavior: "smooth", block: "center" });
    setHighlightedChatMsgId(messageId);
    if (chatHighlightTimerRef.current !== null) {
      window.clearTimeout(chatHighlightTimerRef.current);
    }
    chatHighlightTimerRef.current = window.setTimeout(() => {
      setHighlightedChatMsgId((cur) => (cur === messageId ? null : cur));
      chatHighlightTimerRef.current = null;
    }, 2400);
    return true;
  }, []);

  const jumpToStudioChatMessage = useCallback(
    (messageId: string) => {
      if (focusAndHighlightChatDomNode(messageId)) return;
      const needed = computeLimitToIncludeId(
        visibleChatMessagesRef.current,
        messageId,
        chatMessageLimitRef.current
      );
      if (needed > chatMessageLimitRef.current) {
        chatStickToBottomRef.current = false;
        detachedChatStickToBottomRef.current = false;
        pendingChatJumpIdRef.current = messageId;
        setChatMessageLimit(needed);
      }
    },
    [focusAndHighlightChatDomNode]
  );

  const handleLoadOlderChatMessages = useCallback((target: "docked" | "detached") => {
    const el = target === "docked" ? chatMessagesRef.current : detachedChatMessagesRef.current;
    if (target === "docked") {
      chatStickToBottomRef.current = false;
    } else {
      detachedChatStickToBottomRef.current = false;
    }
    if (el) {
      pendingChatScrollAnchorRef.current = {
        target,
        prevScrollHeight: el.scrollHeight,
        prevScrollTop: el.scrollTop,
      };
    }
    setChatMessageLimit((prev) => prev + CHAT_MESSAGE_PAGE_STEP);
  }, []);

  const handleResetChatWindow = useCallback((target: "docked" | "detached") => {
    pendingChatScrollAnchorRef.current = null;
    if (target === "docked") {
      chatStickToBottomRef.current = true;
    } else {
      detachedChatStickToBottomRef.current = true;
    }
    setChatMessageLimit(DEFAULT_CHAT_MESSAGE_WINDOW);
  }, []);
  const [capacityReport, setCapacityReport] = useState<ClusterCapacityReportDto | null>(null);
  const [capacityLoading, setCapacityLoading] = useState(false);
  const [debuggerBuildingId, setDebuggerBuildingId] = useState<string>("belt");
  const [debuggerInitialTab, setDebuggerInitialTab] = useState<DebuggerSubTab>("debug");
  const [debuggerInspectHint, setDebuggerInspectHint] = useState<InspectInfo | null>(null);
  const [traceMessageId, setTraceMessageId] = useState<string | null>(null);
  const [traceHighlight, setTraceHighlight] = useState<IsoTraceHighlight | null>(null);
  const [selectedWorkItem, setSelectedWorkItem] = useState<{
    projectId: string;
    workItemId: string;
  } | null>(initialUrlParams.workSelection);
  const [timeTravelSnapshot, setTimeTravelSnapshot] = useState<TimeTravelStateSnapshot | null>(
    null
  );

  const [telemetry, setTelemetry] = useState<SceneTelemetry | null>(null);
  const [parts, setParts] = useState<PartCatalogEntry[]>([]);
  const [rules, setRules] = useState<BehaviorRule[]>([]);
  const [macroSource, setMacroSource] = useState("");
  const [globalPrompt, setGlobalPrompt] = useState("(no tracked projects yet)\n");
  const [globalContext, setGlobalContext] = useState<GlobalProjectContextSnapshot>({
    projects: [],
  });
  const [eventFeed, setEventFeed] = useState<VizEvent[]>([]);
  const [timelineEvents, setTimelineEvents] = useState<VizEvent[]>([]);
  const [timelineCursor, setTimelineCursor] = useState<number>(0);
  const [playbackSpeed, setPlaybackSpeed] = useState<PlaybackSpeed>(
    initialLiveIso ? "live" : "medium"
  );
  const [isPlaying, setIsPlaying] = useState<boolean>(true);
  const [stackBuilderEvents, setStackBuilderEvents] = useState<boolean>(
    initialLayoutPrefs.stackBuilderEvents
  );
  const [expandedBuilderStacks, setExpandedBuilderStacks] = useState<Record<string, boolean>>({});
  const [showParallelTracks, setShowParallelTracks] = useState<boolean>(
    initialLayoutPrefs.showParallelTracks
  );
  const [eventProjectFilter, setEventProjectFilter] = useState<string>("all");
  const [showAllDockEvents, setShowAllDockEvents] = useState<boolean>(false);
  const [builderRefreshNonce, setBuilderRefreshNonce] = useState<number>(0);
  const [contextsRefreshNonce, setContextsRefreshNonce] = useState<number>(0);
  const [composableContexts, setComposableContexts] = useState<ComposableContext[]>([]);
  const [agentProfiles, setAgentProfiles] = useState<AgentProfileSnapshot[]>([]);
  const [schedulesRefreshNonce, setSchedulesRefreshNonce] = useState<number>(0);
  const [scheduledTasks, setScheduledTasks] = useState<ScheduledTaskSnapshot[]>([]);
  const [schedulesHydrated, setSchedulesHydrated] = useState<boolean>(false);
  const [snapshotHydrated, setSnapshotHydrated] = useState<boolean>(showcaseMode);
  const [highlightedContextId, setHighlightedContextId] = useState<string | null>(null);
  const [buildingModels, setBuildingModels] = useState<Record<string, string>>({});
  const composableContextsCount = composableContexts.length;
  const armedSchedulesCount = useMemo(
    () => scheduledTasks.filter((t) => t.enabled).length,
    [scheduledTasks]
  );

  const timelineRef = useRef<VizEvent[]>([]);
  const cursorRef = useRef<number>(0);
  const speedRef = useRef<PlaybackSpeed>("medium");
  speedRef.current = playbackSpeed;
  const isPlayingRef = useRef<boolean>(true);
  isPlayingRef.current = isPlaying;
  const lastStepAtRef = useRef<number>(0);
  const lastGlobalPromptRef = useRef<string>("");
  const pendingSceneSyncRafRef = useRef<number | null>(null);
  const pendingScrubRafRef = useRef<number | null>(null);
  const pendingScrubTargetRef = useRef<number | null>(null);
  const lastBuilderHttpRefreshRef = useRef<number>(0);
  const pendingBuilderHttpTimerRef = useRef<number | null>(null);

  const displayTimeline = useMemo(
    () => buildTimelineDisplayItems(timelineEvents, stackBuilderEvents, expandedBuilderStacks),
    [timelineEvents, stackBuilderEvents, expandedBuilderStacks]
  );
  const displayTimelineRef = useRef<TimelineDisplayItem[]>(displayTimeline);
  displayTimelineRef.current = displayTimeline;

  const parallelTimeline = useMemo(
    () => buildParallelTimeline(timelineEvents),
    [timelineEvents]
  );
  const activeParallelAtCursor = useMemo(() => {
    if (timelineCursor <= 0) return [];
    return parallelTimeline.tracks
      .filter((tr) =>
        tr.spans.some((s) => timelineCursor >= s.startStep && timelineCursor <= s.endStep)
      )
      .map((tr) => tr.projectId);
  }, [parallelTimeline.tracks, timelineCursor]);
  const filteredEventTimeline = useMemo(() => {
    if (eventProjectFilter === "all") return displayTimeline;
    return displayTimeline.filter(
      (it) =>
        it.projectId === eventProjectFilter ||
        (it.event.project_id as string | undefined) === eventProjectFilter ||
        (it.isStack && it.detail.includes(eventProjectFilter))
    );
  }, [displayTimeline, eventProjectFilter]);

  const [chatMessages, setChatMessages] = useState<ChatMessageItem[]>([]);
  const [activeChatDestination, setActiveChatDestination] = useState<string>("local_chat");
  const [chatStacks, setChatStacks] = useState<ChatStackSummary[]>([]);
  const [creatingChat, setCreatingChat] = useState(false);
  const [archiveSearchOpen, setArchiveSearchOpen] = useState(false);
  const [archiveSearchQuery, setArchiveSearchQuery] = useState("");
  const [archiveSearchHits, setArchiveSearchHits] = useState<ChatArchiveSearchHit[]>([]);
  const [archiveSearchLoading, setArchiveSearchLoading] = useState(false);
  const [archiveSearchSubmitted, setArchiveSearchSubmitted] = useState<string | null>(null);
  const [tokenPopoverOpen, setTokenPopoverOpen] = useState(false);
  useEffect(() => {
    if (!tokenPopoverOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        setTokenPopoverOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [tokenPopoverOpen]);
  const [commandPaletteOpen, setCommandPaletteOpen] = useState(false);
  const [agentCockpit, setAgentCockpit] = useState<{
    open: boolean;
    entityId: string | null;
    tab: CockpitTab;
    forgeMode: boolean;
    rosterFilter: RosterFilter;
  }>({
    open: false,
    entityId: null,
    tab: "loadout",
    forgeMode: false,
    rosterFilter: "all",
  });
  const openAgentCockpit = useCallback(
    (
      entityId: string | null = null,
      tab: CockpitTab = "loadout",
      forgeMode = false,
      rosterFilter: RosterFilter = "all"
    ) => {
      setAgentCockpit({ open: true, entityId, tab, forgeMode, rosterFilter });
    },
    []
  );
  const openAgentHallDeck = useCallback(
    () => openAgentCockpit(null, "loadout", false, "agent_hall"),
    [openAgentCockpit]
  );
  const [doctorModalOpen, setDoctorModalOpen] = useState(false);
  const [doctorReport, setDoctorReport] = useState<ClusterDoctorReport | null>(null);
  const [doctorLoading, setDoctorLoading] = useState(false);
  const [doctorError, setDoctorError] = useState<string | null>(null);
  const [quotasModalOpen, setQuotasModalOpen] = useState(false);
  const [quotasSnapshot, setQuotasSnapshot] = useState<SubscriptionQuotasSnapshot | null>(null);
  const [resourcesSnapshot, setResourcesSnapshot] = useState<ClusterResourcesSnapshot | null>(null);
  const [quotasLoading, setQuotasLoading] = useState(false);
  const [quotasError, setQuotasError] = useState<string | null>(null);
  const [goalsRefreshNonce, setGoalsRefreshNonce] = useState(0);
  const [activeGoalsCount, setActiveGoalsCount] = useState(0);
  const [goalsHydrated, setGoalsHydrated] = useState(false);
  const [pendingGoalVetosCount, setPendingGoalVetosCount] = useState(0);
  const [liveGoalDispatchStatuses, setLiveGoalDispatchStatuses] = useState<
    Record<string, GoalDispatchStatus>
  >({});
  const [localQuestionPromptOverrides, setLocalQuestionPromptOverrides] = useState<
    Record<string, QuestionPromptWidget>
  >({});
  const liveQuestionPrompts = useMemo(() => {
    const out: Record<string, QuestionPromptWidget> = {};
    const limit = timelineCursor > 0 ? Math.min(timelineCursor, timelineEvents.length) : timelineEvents.length;
    for (let i = 0; i < limit; i += 1) {
      const ev = timelineEvents[i];
      if (ev.type === "question_prompt_updated" && ev.prompt) {
        const parsed = parseQuestionPromptObject(ev.prompt);
        if (parsed) {
          out[parsed.prompt_id] = parsed;
        }
      }
    }
    for (const [pid, override] of Object.entries(localQuestionPromptOverrides)) {
      if (!out[pid] || out[pid].status === "pending") {
        out[pid] = override;
      }
    }
    return out;
  }, [timelineEvents, timelineCursor, localQuestionPromptOverrides]);

  const settleQuestionPrompt = useCallback((prompt: unknown) => {
    const parsed = parseQuestionPromptObject(prompt);
    if (parsed) {
      setLocalQuestionPromptOverrides((prev) => ({ ...prev, [parsed.prompt_id]: parsed }));
    }
  }, []);
  const [contextViewMode, setContextViewMode] = useState<ContextViewMode>(
    initialUrlParams.contextMode
  );
  const [productSpecProjectId, setProductSpecProjectId] = useState("");
  const openProductSpec = useCallback((projectId?: string) => {
    if (projectId) setProductSpecProjectId(projectId);
    setContextViewMode("product_spec");
    setActiveView("context");
  }, []);

  const applyGoalsOverviewState = useCallback((ov: GoalDirectorOverviewDto) => {
    setActiveGoalsCount(ov.goals.filter((g) => g.status === "active").length);
    setGoalsHydrated(true);
    setPendingGoalVetosCount(
      ov.dispatches.filter(
        (d) => d.status === "pending_veto" || d.status === "awaiting_approval"
      ).length
    );
    const statuses: Record<string, GoalDispatchStatus> = {};
    for (const d of ov.dispatches) {
      statuses[d.id] = d.status;
    }
    setLiveGoalDispatchStatuses(statuses);
  }, []);

  const goalsSyncInFlightRef = useRef(false);
  const goalsSyncQueuedRef = useRef(false);
  const syncGoalsBadge = useCallback(async () => {
    if (goalsSyncInFlightRef.current) {
      goalsSyncQueuedRef.current = true;
      return;
    }
    goalsSyncInFlightRef.current = true;
    try {
      do {
        goalsSyncQueuedRef.current = false;
        const res = await bridgeApi.getGoalsOverview(7);
        if (res?.overview) {
          applyGoalsOverviewState(res.overview);
        }
      } while (goalsSyncQueuedRef.current);
    } catch {
      // ignore offline
    } finally {
      goalsSyncInFlightRef.current = false;
    }
  }, [applyGoalsOverviewState]);

  useEffect(() => {
    if (!connectedToRustServer) return;
    const timer = window.setTimeout(() => {
      void syncGoalsBadge();
    }, goalsRefreshNonce === 0 ? 0 : 350);
    return () => window.clearTimeout(timer);
  }, [connectedToRustServer, goalsRefreshNonce, syncGoalsBadge]);

  const loadQuotasAndResources = useCallback(async (forceRefresh = false) => {
    setQuotasLoading(true);
    setQuotasError(null);
    try {
      const [qRes, rRes] = await Promise.all([
        bridgeApi.getQuotas(forceRefresh),
        bridgeApi.getResources(),
      ]);
      if (qRes?.quotas) setQuotasSnapshot(qRes.quotas);
      if (rRes?.resources) setResourcesSnapshot(rRes.resources);
    } catch (err) {
      setQuotasError(err instanceof Error ? err.message : String(err));
    } finally {
      setQuotasLoading(false);
    }
  }, []);

  const loadClusterDoctor = useCallback(async () => {
    setDoctorLoading(true);
    setDoctorError(null);
    try {
      const res = await bridgeApi.getClusterDoctor();
      setDoctorReport(res.report);
    } catch (err) {
      setDoctorError(err instanceof Error ? err.message : String(err));
    } finally {
      setDoctorLoading(false);
    }
  }, []);

  const inboxRefreshInFlightRef = useRef(false);
  const inboxRefreshQueuedRef = useRef(false);
  const refreshExecutionInbox = useCallback(async () => {
    if (!connectedToRustServer || showcaseMode) return;
    if (inboxRefreshInFlightRef.current) {
      inboxRefreshQueuedRef.current = true;
      return;
    }
    inboxRefreshInFlightRef.current = true;
    setInboxLoading(true);
    try {
      do {
        inboxRefreshQueuedRef.current = false;
        const res = await bridgeApi.getExecutionInbox();
        if (!res?.inbox) throw new Error("the server sent no inbox");
        setExecutionInbox(res.inbox);
        setInboxError(null);
      } while (inboxRefreshQueuedRef.current);
    } catch (err) {
      // Only shown while there is no earlier inbox to keep displaying.
      setInboxError(err instanceof Error ? err.message : String(err));
    } finally {
      inboxRefreshInFlightRef.current = false;
      setInboxLoading(false);
    }
  }, [connectedToRustServer, showcaseMode]);

  const capacityRefreshInFlightRef = useRef(false);
  const capacityRefreshQueuedRef = useRef<"none" | "cached" | "force">("none");
  const refreshCapacityReport = useCallback(
    async (force = false) => {
      if (!connectedToRustServer || showcaseMode) return;
      if (capacityRefreshInFlightRef.current) {
        if (force || capacityRefreshQueuedRef.current === "none") {
          capacityRefreshQueuedRef.current = force ? "force" : "cached";
        }
        return;
      }
      capacityRefreshInFlightRef.current = true;
      setCapacityLoading(true);
      let nextForce = force;
      try {
        while (true) {
          capacityRefreshQueuedRef.current = "none";
          const res = await bridgeApi.getClusterCapacityReport(nextForce);
          setCapacityReport(res.report);
          const queued = capacityRefreshQueuedRef.current;
          if (queued === "none") break;
          nextForce = queued === "force";
        }
      } catch {
        // ignore transient network errors
      } finally {
        capacityRefreshInFlightRef.current = false;
        setCapacityLoading(false);
      }
    },
    [connectedToRustServer, showcaseMode]
  );

  // Close Admin disclosure on outside pointerdown or Escape key (ANV-17)
  useEffect(() => {
    if (!adminMenuOpen) return;
    const onPointerDown = (ev: PointerEvent) => {
      if (adminMenuRef.current && !adminMenuRef.current.contains(ev.target as Node)) {
        setAdminMenuOpen(false);
      }
    };
    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === "Escape") {
        ev.preventDefault();
        ev.stopPropagation();
        setAdminMenuOpen(false);
        adminButtonRef.current?.focus();
      }
    };
    window.addEventListener("pointerdown", onPointerDown);
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [adminMenuOpen]);

  // Refresh Inbox & Cluster Capacity on connect and debounced workbench updates
  // (never fire unthrottled per-event HTTP storms that starve browser HTTP/1.1 slots).
  const activeViewRef = useRef(activeView);
  activeViewRef.current = activeView;
  const hasCapacityReportRef = useRef(false);
  hasCapacityReportRef.current = capacityReport !== null;

  useEffect(() => {
    if (!connectedToRustServer || showcaseMode) return;
    const inboxDelay = workbenchEpoch === 0 ? 0 : 350;
    const inboxTimer = window.setTimeout(() => {
      void refreshExecutionInbox();
    }, inboxDelay);
    const shouldRefreshCap =
      workbenchEpoch === 0 ||
      !hasCapacityReportRef.current ||
      activeViewRef.current === "resources";
    const capTimer = shouldRefreshCap
      ? window.setTimeout(() => {
          void refreshCapacityReport(false);
        }, workbenchEpoch === 0 ? 0 : 1000)
      : null;
    return () => {
      window.clearTimeout(inboxTimer);
      if (capTimer !== null) window.clearTimeout(capTimer);
    };
  }, [connectedToRustServer, showcaseMode, workbenchEpoch, refreshExecutionInbox, refreshCapacityReport]);

  useEffect(() => {
    if (!connectedToRustServer || showcaseMode) return;
    const timer = window.setInterval(() => {
      void refreshExecutionInbox();
      if (activeViewRef.current === "resources") {
        void refreshCapacityReport(false);
      }
    }, 20_000);
    return () => window.clearInterval(timer);
  }, [connectedToRustServer, showcaseMode, refreshExecutionInbox, refreshCapacityReport]);

  const focusFloatingPanel = useCallback((id: DetachedPanelId) => {
    setFloatingZOrder((prev) => [...prev.filter((k) => k !== id), id]);
  }, []);

  const detachPanel = useCallback(
    (id: DetachedPanelId) => {
      setDetachedPanels((prev) => ({
        ...prev,
        [id]: { ...prev[id], open: true },
      }));
      focusFloatingPanel(id);
    },
    [focusFloatingPanel]
  );

  const dockPanelBack = useCallback((id: DetachedPanelId) => {
    setDetachedPanels((prev) => ({
      ...prev,
      [id]: { ...prev[id], open: false },
    }));
    if (id === "time_travel") {
      setActiveView("time_travel");
    } else {
      setActiveView("factory");
      setStudioOpen(true);
      setTab(id);
    }
  }, []);

  const closeDetachedPanel = useCallback((id: DetachedPanelId) => {
    setDetachedPanels((prev) => ({
      ...prev,
      [id]: { ...prev[id], open: false },
    }));
  }, []);

  const updateDetachedRect = useCallback((id: DetachedPanelId, next: FloatingPanelRect) => {
    setDetachedPanels((prev) => ({ ...prev, [id]: next }));
  }, []);

  const startDockResize = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (e.button !== 0) return;
      e.preventDefault();
      const startX = e.clientX;
      const startW = clampDockWidth(dockWidth);
      const onMove = (ev: PointerEvent) => {
        const dx = startX - ev.clientX;
        setDockWidth(clampDockWidth(startW + dx));
      };
      const onUp = () => {
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
      };
      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
    },
    [dockWidth]
  );

  const startSplitFactoryResize = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (e.button !== 0) return;
      e.preventDefault();
      const startX = e.clientX;
      const startW = clampSplitFactoryWidth(splitFactoryWidth);
      const onMove = (ev: PointerEvent) => {
        const dx = ev.clientX - startX;
        setSplitFactoryWidth(clampSplitFactoryWidth(startW + dx));
      };
      const onUp = () => {
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
      };
      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
    },
    [splitFactoryWidth]
  );

  // Keep Time-Travel snapshot synced with WASM cursor when Time-Travel view or floating panel is visible
  useEffect(() => {
    const b = bridgeRef.current;
    if (!wasmReady || !b || typeof b.inspect_state_at_cursor_json !== "function") return;
    if (activeView !== "time_travel" && !detachedPanels.time_travel.open) return;
    try {
      const parsed = JSON.parse(b.inspect_state_at_cursor_json()) as TimeTravelStateSnapshot;
      setTimeTravelSnapshot(parsed);
    } catch {
      // ignore transient parse errors
    }
  }, [wasmReady, timelineCursor, timelineEvents.length, renderScene, activeView, detachedPanels.time_travel.open]);

  useEffect(() => {
    if (!connectedToRustServer || showcaseMode) return;
    void loadQuotasAndResources(false);
  }, [connectedToRustServer, showcaseMode, loadQuotasAndResources]);
  const [opsRuns, setOpsRuns] = useState<OpsCodeRunDto[]>([]);
  const [browserHandoffs, setBrowserHandoffs] = useState<BrowserHandoffSessionDto[]>([]);
  const [activeHandoffId, setActiveHandoffId] = useState<string | null>(null);
  const [unreadReplies, setUnreadReplies] = useState(0);
  const [floatingReply, setFloatingReply] = useState<ChatMessageItem | null>(null);
  const [quickReplyInput, setQuickReplyInput] = useState("");
  const [textFallbackPreview, setTextFallbackPreview] = useState(false);
  const [runningReceiptDemo, setRunningReceiptDemo] = useState(false);

  const [snapToast, setSnapToast] = useState<string | null>(null);
  const [snapToastIsError, setSnapToastIsError] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [sendingPromptId, setSendingPromptId] = useState<string | null>(null);
  const [seedingAction, setSeedingAction] = useState<
    "seed" | "reset" | "snapshot" | "fixture_profile" | "clean_profile" | null
  >(null);
  const [profilesCatalog, setProfilesCatalog] = useState<ProfileCatalogDto | null>(null);
  const [profilesModalOpen, setProfilesModalOpen] = useState(false);
  const [eventArchivesModalOpen, setEventArchivesModalOpen] = useState(false);
  const [archiveState, setArchiveState] = useState<ProfileArchiveStateDto | null>(null);
  const [baselineEventCount, setBaselineEventCount] = useState<number>(0);
  const [devicesModalOpen, setDevicesModalOpen] = useState(false);
  const [syncConflictsModalOpen, setSyncConflictsModalOpen] = useState(false);
  const [runtimeMode, setRuntimeMode] = useState<StudioRuntimeModeDto>({ kind: "live" });
  const [workspaceSyncConflicts, setWorkspaceSyncConflicts] = useState<WorkspaceSyncConflictDto[]>([]);
  const [chatProcessingFailures, setChatProcessingFailures] = useState<ChatProcessingFailureDto[]>([]);
  const [reconcilingCluster, setReconcilingCluster] = useState(false);
  const [retryingMessageId, setRetryingMessageId] = useState<string | null>(null);
  const lastStateEpochRef = useRef<number | null>(null);
  const [promptsOpen, setPromptsOpen] = useState(true);
  const [scenarioIdx, setScenarioIdx] = useState<number>(0);
  const [activeRecording, setActiveRecording] = useState<{
    id?: string;
    name: string;
    eventCount: number;
    durationMs: number;
    model: string;
    daemonTopology?: DaemonTopologyViz | null;
  } | null>(null);
  const activeRecordingRef = useRef(activeRecording);
  activeRecordingRef.current = activeRecording;
  const [savedRecordings, setSavedRecordings] = useState<SavedRecordingMeta[]>([]);
  const [recordingNameDraft, setRecordingNameDraft] = useState("");
  const [savingRecording, setSavingRecording] = useState(false);
  const [loadingRecordingId, setLoadingRecordingId] = useState<string | null>(null);
  const [armedDeleteRecId, setArmedDeleteRecId] = useState<string | null>(null);
  const urlRecordingLoadedRef = useRef(false);
  const [simStatus, setSimStatus] = useState<SimulationStatus | null>(null);
  const [acceptedScenarios, setAcceptedScenarios] = useState<Record<string, boolean>>(() => {
    try {
      const raw = window.localStorage.getItem("anvil_accepted_scenarios_v1");
      return raw ? (JSON.parse(raw) as Record<string, boolean>) : {};
    } catch {
      return {};
    }
  });

  // Interactive routing choice state
  const [selectedRouteId, setSelectedRouteId] = useState<string | null>(null);
  const [previewRouteId, setPreviewRouteId] = useState<string | null>(null);
  const [routeDockOpen, setRouteDockOpen] = useState(true);
  const [replayNonce, setReplayNonce] = useState(0);
  const [rerouteTarget, setRerouteTarget] = useState<string>("");
  const lastSeenRouteIdRef = useRef<string | null>(null);

  const studioOpenRef = useRef(studioOpen);
  studioOpenRef.current = studioOpen;
  const tabRef = useRef(tab);
  tabRef.current = tab;

  // Live controls state
  const [burstConfig, setBurstConfig] = useState<BurstConfigDto>({
    quiet_window_ms: 1800,
    max_window_ms: 6000,
    max_messages: 4,
    checkpoint_interval_secs: 90,
  });
  const [msgInput, setMsgInput] = useState("");
  const [projId, setProjId] = useState("hazy-trade");
  const [projName, setProjName] = useState("Hazy Trade");
  const [projSummary, setProjSummary] = useState("Rust trading engine migration");
  const [workTitle, setWorkTitle] = useState("Promote hazy-trade-next");
  const [workPriority, setWorkPriority] = useState(10);
  const [activeWorkId, setActiveWorkId] = useState("wi-1");
  const [progressText, setProgressText] = useState("Moved Cargo.toml; verifying master branch");
  const [steerText, setSteerText] = useState("Use master as default branch and update KB");
  const [kbSlug, setKbSlug] = useState("conventions");
  const [bindOpenFor, setBindOpenFor] = useState<string | null>(null);
  const [bindPathInput, setBindPathInput] = useState("");
  const [bindWorkerInput, setBindWorkerInput] = useState("local");
  const [threadsByProject, setThreadsByProject] = useState<Record<string, TrackedThreadSnapshot[]>>({});
  const [openThreadsFor, setOpenThreadsFor] = useState<string | null>(null);
  const [piSelectedProject, setPiSelectedProject] = useState<string | null>(null);
  const [revealBuilderProjectId, setRevealBuilderProjectId] = useState<string | null>(null);
  /** Project pinned to the top of Builders by an explicit Inspect. */
  const [inspectedProjectId, setInspectedProjectId] = useState<string | null>(null);
  const [piViewMode, setPiViewMode] = useState<"milestones" | "verbatim">("milestones");
  const [piProtocolSnapshot, setPiProtocolSnapshot] = useState<BuilderProtocolSnapshot>(() =>
    emptyBuilderProtocolSnapshot(null)
  );
  const [piEvidenceStatus, setPiEvidenceStatus] = useState<WorkspaceEvidenceStatus | null>(null);
  const [piRefreshingFor, setPiRefreshingFor] = useState<string | null>(null);
  const [expandedVerbatimSeqs, setExpandedVerbatimSeqs] = useState<Record<string, boolean>>({});
  const [registeredHarnesses, setRegisteredHarnesses] = useState<HarnessCapabilitiesSnapshot[]>([]);
  const [daemonAttached, setDaemonAttached] = useState(false);
  const [daemonHealth, setDaemonHealth] = useState<DaemonHealthSnapshot | null>(null);
  const [daemonCluster, setDaemonCluster] = useState<DaemonClusterSnapshot | null>(null);
  const [selectedTargetWorker, setSelectedTargetWorker] = useState<string | null>(null);

  // Persist per-user/node Studio layout preferences (ANV-17). Until the node is known, "default"
  // (always the latest layout) applies, so an older layout never shows or overwrites it meanwhile.
  const layoutUserScope = daemonHealth?.node?.node_id?.trim() || "default";

  /** Live Iso and showcase start from built-in defaults, so leaving Live still has a layout to load. */
  const hydratedLayoutScopeRef = useRef<string | null>(
    showcaseMode || initialLiveIso ? null : "default"
  );
  /** A view Studio opened on its own (restored layout, recording link): not a Back/Forward step. */
  const replaceHistoryForViewRef = useRef<StudioWorkspaceView | null>(null);
  useEffect(() => {
    if (showcaseMode || liveIsoMode) return;
    if (layoutUserScope === hydratedLayoutScopeRef.current) return;
    hydratedLayoutScopeRef.current = layoutUserScope;
    const loaded = loadStudioLayoutPrefs(layoutUserScope);
    if (!initialUrlParams.view && loaded.activeView !== activeViewRef.current) {
      replaceHistoryForViewRef.current = loaded.activeView;
      setActiveView(loaded.activeView);
    }
    setDockColumnOpen(loaded.dockOpen);
    setDockWidth(loaded.dockWidth);
    setTab(loaded.dockTab as StudioTab);
    setFactorySplitMode(loaded.factorySplitMode);
    setSplitFactoryWidth(loaded.splitFactoryWidth);
    setDetachedPanels(loaded.detachedPanels);
    setFloatingZOrder(loaded.floatingZOrder);
    setShowGrid(loaded.showGrid);
    setShowFsTree(loaded.showFsTree);
    setHiddenProjects(loaded.hiddenProjects);
    restoredMatFilterRef.current = loaded.hiddenProjects.length > 0;
    const b = bridgeRef.current;
    if (b) {
      try {
        const nextSceneJson = b.set_hidden_projects_json(JSON.stringify(loaded.hiddenProjects));
        setRenderScene(JSON.parse(nextSceneJson) as RenderScene);
      } catch {
        // ignore if WASM bridge is not ready yet
      }
    }
    setConveyorMotion(loaded.conveyorMotion);
    setStackBuilderEvents(loaded.stackBuilderEvents);
    setShowParallelTracks(loaded.showParallelTracks);
    if (
      !initialUrlParams.automationSubTab &&
      (loaded.automationSubTab === "schedules" ||
        loaded.automationSubTab === "goals" ||
        loaded.automationSubTab === "agents")
    ) {
      setAutomationSubTab(loaded.automationSubTab);
    }
  }, [
    layoutUserScope,
    showcaseMode,
    liveIsoMode,
    initialUrlParams.view,
    initialUrlParams.automationSubTab,
  ]);

  useEffect(() => {
    if (showcaseMode || liveIsoMode) return;
    const dockTabSafe: StudioLayoutPrefs["dockTab"] =
      tab === "chat" ||
      tab === "debugger" ||
      tab === "trace" ||
      tab === "stacks" ||
      tab === "builder" ||
      tab === "ops" ||
      tab === "events" ||
      tab === "behaviors"
        ? tab
        : "chat";
    const payload: StudioLayoutPrefs = {
      activeView,
      automationSubTab: automationSubTab as AutomationSubTab,
      dockOpen: dockColumnOpen,
      dockWidth,
      dockTab: dockTabSafe,
      factorySplitMode,
      splitFactoryWidth,
      detachedPanels,
      floatingZOrder,
      showGrid,
      showFsTree,
      hiddenProjects,
      conveyorMotion,
      stackBuilderEvents,
      showParallelTracks,
    };
    saveStudioLayoutPrefs(payload, layoutUserScope);
    if (layoutUserScope !== "default") {
      saveStudioLayoutPrefs(payload, "default");
    }
  }, [
    showcaseMode,
    liveIsoMode,
    layoutUserScope,
    activeView,
    automationSubTab,
    dockColumnOpen,
    dockWidth,
    tab,
    factorySplitMode,
    splitFactoryWidth,
    detachedPanels,
    floatingZOrder,
    showGrid,
    showFsTree,
    hiddenProjects,
    conveyorMotion,
    stackBuilderEvents,
    showParallelTracks,
  ]);

  // Each view and sub-tab is a Back/Forward step; refinements inside a view update it in place.
  useEffect(() => {
    if (showcaseMode || liveIsoMode) return;
    try {
      const write = planHistoryWrite(window.location.href, {
        activeView,
        automationSubTab,
        contextMode: contextViewMode,
        workSelection: selectedWorkItem,
        inboxFilter,
        inboxLayout,
        inboxProject,
        inboxQuery,
      });
      const openedByStudio = replaceHistoryForViewRef.current === activeView;
      if (openedByStudio) replaceHistoryForViewRef.current = null;
      if (!write) return;
      if (write.kind === "push" && !openedByStudio) {
        window.history.pushState({}, "", write.url);
      } else {
        window.history.replaceState({}, "", write.url);
      }
    } catch {
      // ignore history errors in restricted environments
    }
  }, [
    showcaseMode,
    liveIsoMode,
    activeView,
    automationSubTab,
    contextViewMode,
    selectedWorkItem,
    inboxFilter,
    inboxLayout,
    inboxProject,
    inboxQuery,
  ]);

  useEffect(() => {
    if (showcaseMode) return;
    const onPopState = () => {
      const live = /^\/live\/?$/.test(window.location.pathname);
      setLiveIsoMode(live);
      if (live) {
        setDockSheetOpen(false);
        return;
      }
      // Applied in one batch, so the sync effect above sees a URL that already matches.
      const next = parseStudioUrl(window.location.search);
      const view = next.view ?? "factory";
      setActiveView(view);
      if (next.automationSubTab) setAutomationSubTab(next.automationSubTab);
      if (view === "context") setContextViewMode(next.contextMode);
      if (view === "work") setSelectedWorkItem(next.workSelection);
      if (view === "inbox") {
        setInboxFilter(next.inboxFilter);
        setInboxLayout(next.inboxLayout);
        setInboxProject(next.inboxProject);
        setInboxQuery(next.inboxQuery);
        void refreshExecutionInbox();
      }
      if (view === "resources") void refreshCapacityReport(false);
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, [showcaseMode, refreshExecutionInbox, refreshCapacityReport]);

  const availableChatNodes = useMemo(() => {
    const isSandboxPlat = (
      plat?: { sandbox?: boolean; capabilities?: string[] },
      role?: string,
    ) =>
      Boolean(
        plat?.sandbox ||
          (role ?? "").toLowerCase() === "sandbox" ||
          (plat?.capabilities ?? []).some((c) => c.toLowerCase() === "sandbox"),
      );
    const shortBadge = (plat?: {
      os?: string;
      environment?: string;
      capabilities?: string[];
      sandbox?: boolean;
    }) => {
      if (!plat) return "";
      const env = (plat.environment ?? "").toLowerCase();
      const os = (plat.os ?? "").toLowerCase();
      const caps = (plat.capabilities ?? []).map((c) => c.toLowerCase());
      const base =
        env === "macos" || os === "macos" || os === "darwin"
          ? "mac"
          : env === "wsl"
            ? "wsl"
            : env === "archlinux" || env === "arch"
              ? "arch"
              : env || os || "";
      if (plat.sandbox || caps.includes("sandbox")) return base ? `${base}·sandbox` : "sandbox";
      if (caps.includes("ios") || caps.includes("xcode")) return base ? `${base}·ios` : "ios";
      if (caps.includes("gpu") || caps.includes("cuda")) return base ? `${base}·gpu` : "gpu";
      return base;
    };

    const nodes: Array<{
      nodeId: string;
      label: string;
      role: string;
      online: boolean;
      isSelf: boolean;
      sandbox: boolean;
      sandboxRoot: string | null;
      badge: string;
      capabilities: string[];
    }> = [];

    if (daemonCluster) {
      const selfPlat = daemonCluster.self_platform ?? daemonHealth?.platform;
      const selfSandbox = isSandboxPlat(selfPlat, daemonCluster.role.role);
      nodes.push({
        nodeId: daemonCluster.self_node.node_id,
        label: daemonCluster.self_node.label || daemonCluster.self_node.node_id,
        role: selfSandbox ? "sandbox" : daemonCluster.role.role,
        online: true,
        isSelf: true,
        sandbox: selfSandbox,
        sandboxRoot: selfPlat?.sandbox_root ?? null,
        badge: shortBadge(selfPlat),
        capabilities: selfPlat?.capabilities ?? [],
      });
      for (const p of daemonCluster.peers ?? []) {
        if (p.node_id === daemonCluster.self_node.node_id) continue;
        const peerSandbox = isSandboxPlat(p.platform, p.role);
        nodes.push({
          nodeId: p.node_id,
          label: p.label || p.node_id,
          role: peerSandbox ? "sandbox" : p.role || "peer",
          online: Boolean(p.online),
          isSelf: false,
          sandbox: peerSandbox,
          sandboxRoot: p.platform?.sandbox_root ?? null,
          badge: shortBadge(p.platform),
          capabilities: p.platform?.capabilities ?? [],
        });
      }
    } else if (daemonHealth) {
      const selfSandbox = isSandboxPlat(daemonHealth.platform, daemonHealth.role.role);
      nodes.push({
        nodeId: daemonHealth.node.node_id,
        label: daemonHealth.node.label || daemonHealth.node.node_id,
        role: selfSandbox ? "sandbox" : daemonHealth.role.role,
        online: true,
        isSelf: true,
        sandbox: selfSandbox,
        sandboxRoot: daemonHealth.platform?.sandbox_root ?? null,
        badge: shortBadge(daemonHealth.platform),
        capabilities: daemonHealth.platform?.capabilities ?? [],
      });
    }

    nodes.sort((a, b) => Number(b.online) - Number(a.online) || a.label.localeCompare(b.label));
    return nodes;
  }, [daemonCluster, daemonHealth]);

  const nodeLabelMap = useMemo(() => {
    const sources: NodeLabelSource[] = [];
    if (daemonHealth?.node) sources.push(daemonHealth.node);
    if (daemonCluster?.self_node) sources.push(daemonCluster.self_node);
    for (const p of daemonCluster?.peers ?? []) sources.push(p);
    for (const m of capacityReport?.machines ?? []) sources.push(m);
    for (const entry of globalContext.projects) {
      for (const rep of entry.project.properties?.workspace_replicas ?? []) {
        sources.push(rep);
      }
    }
    return buildNodeLabelMap(sources);
  }, [daemonHealth, daemonCluster, capacityReport, globalContext.projects]);

  useEffect(() => {
    if (!connectedToRustServer) {
      setDaemonAttached(false);
      setDaemonHealth(null);
      setDaemonCluster(null);
      return;
    }
    bridgeApi
      .getHarnesses()
      .then((res) => {
        if (Array.isArray(res?.harnesses)) setRegisteredHarnesses(res.harnesses);
      })
      .catch(() => {});
    bridgeApi
      .listProcessContexts()
      .then((res) => {
        if (Array.isArray(res?.contexts)) setComposableContexts(res.contexts);
      })
      .catch(() => {});
    bridgeApi
      .getBuildingModels()
      .then((res) => {
        if (res?.models && typeof res.models === "object") setBuildingModels(res.models);
      })
      .catch(() => {});
    bridgeApi
      .listRecordings()
      .then((res) => {
        if (Array.isArray(res?.recordings)) setSavedRecordings(res.recordings);
      })
      .catch(() => {});
    bridgeApi
      .listChats(50)
      .then((res) => {
        if (Array.isArray(res?.chats)) setChatStacks(res.chats);
      })
      .catch(() => {});
    bridgeApi
      .listProfiles()
      .then((res) => {
        if (res?.catalog) {
          lastStateEpochRef.current = res.catalog.state_epoch;
          setProfilesCatalog(res.catalog);
        }
      })
      .catch(() => {});

    const refreshDaemon = () => {
      Promise.all([
        bridgeApi.getDaemonStatus().catch(() => null),
        bridgeApi.getDaemonCluster().catch(() => null),
      ]).then(([st, cl]) => {
        if (st) {
          setDaemonAttached(Boolean(st.attached));
          setDaemonHealth(st.daemon ?? null);
        }
        if (cl) {
          setDaemonCluster(cl.cluster ?? null);
        }
      });
    };
    refreshDaemon();
    const timer = window.setInterval(refreshDaemon, 5000);
    return () => window.clearInterval(timer);
  }, [connectedToRustServer]);

  const activePiProjectId = useMemo(() => {
    const ids = globalContext.projects.map((p) => p.project.id);
    if (piSelectedProject && ids.includes(piSelectedProject)) {
      return piSelectedProject;
    }
    return ids[0] ?? null;
  }, [globalContext.projects, piSelectedProject]);

  const scopedPiProtocol = useMemo(
    () => selectScopedBuilderProtocol(piProtocolSnapshot, activePiProjectId),
    [piProtocolSnapshot, activePiProjectId]
  );
  const piHarnessEvents = scopedPiProtocol.events;
  const piEvidence = scopedPiProtocol.evidence;
  const piLeaseData = scopedPiProtocol.leaseData;
  const piEvidenceNotice = describeWorkspaceEvidence({
    evidence: piEvidence,
    status: piEvidenceStatus?.projectId === activePiProjectId ? piEvidenceStatus : null,
    connected: connectedToRustServer,
    bound:
      globalContext.projects.find((p) => p.project.id === activePiProjectId)?.project.properties
        ?.git_repo?.state === "acquired",
  });

  const piProtocolGateRef = useRef(createBuilderProtocolGate(null));
  const lastBuilderRefreshNonceRef = useRef(builderRefreshNonce);

  const refreshPiProtocol = useCallback(
    async (projectId: string | null) => {
      await runBuilderProtocolRefresh({
        gate: piProtocolGateRef.current,
        projectId,
        connected: connectedToRustServer,
        fetcher: bridgeApi,
        setSnapshot: setPiProtocolSnapshot,
        setEvidenceStatus: setPiEvidenceStatus,
      });
    },
    [connectedToRustServer]
  );

  // Background refreshes overlap while builders stream, so only an operator's own click is shown
  // on the button; otherwise it would stay disabled for as long as a builder is busy.
  const handleRefreshEvidence = useCallback(
    async (projectId: string) => {
      setPiRefreshingFor(projectId);
      try {
        await refreshPiProtocol(projectId);
      } finally {
        setPiRefreshingFor((cur) => (cur === projectId ? null : cur));
      }
    },
    [refreshPiProtocol]
  );

  // Immediately invalidate in-flight requests and clear stale snapshot whenever
  // the selected project changes or the server disconnects, even off the Builders tab.
  useEffect(() => {
    const switched = syncBuilderProtocolProject(piProtocolGateRef.current, activePiProjectId);
    if (switched) {
      if (pendingBuilderHttpTimerRef.current !== null) {
        window.clearTimeout(pendingBuilderHttpTimerRef.current);
        pendingBuilderHttpTimerRef.current = null;
      }
      setPiProtocolSnapshot(emptyBuilderProtocolSnapshot(activePiProjectId));
      setPiEvidenceStatus(null);
      setPiRefreshingFor(null);
    }
    if (!connectedToRustServer) {
      invalidateBuilderProtocolRequests(piProtocolGateRef.current);
      setPiProtocolSnapshot(emptyBuilderProtocolSnapshot(activePiProjectId));
      setPiEvidenceStatus(null);
      setPiRefreshingFor(null);
    }
  }, [activePiProjectId, connectedToRustServer]);

  // Immediate refresh whenever the user switches to the Builders tab or selects another project
  useEffect(() => {
    if (tab !== "builder" || !connectedToRustServer) return;
    if (pendingBuilderHttpTimerRef.current !== null) {
      window.clearTimeout(pendingBuilderHttpTimerRef.current);
      pendingBuilderHttpTimerRef.current = null;
    }
    lastBuilderHttpRefreshRef.current = Date.now();
    lastBuilderRefreshNonceRef.current = builderRefreshNonce;
    void refreshPiProtocol(activePiProjectId);
  }, [tab, connectedToRustServer, activePiProjectId, refreshPiProtocol]);

  // Throttled refresh on incoming builder events while viewing the Builders tab
  useEffect(() => {
    if (builderRefreshNonce === lastBuilderRefreshNonceRef.current) return;
    lastBuilderRefreshNonceRef.current = builderRefreshNonce;
    if (tab !== "builder" || !connectedToRustServer) return;
    const now = Date.now();
    const elapsed = now - lastBuilderHttpRefreshRef.current;
    if (elapsed >= 1800) {
      lastBuilderHttpRefreshRef.current = now;
      void refreshPiProtocol(activePiProjectId);
      return;
    }
    if (pendingBuilderHttpTimerRef.current !== null) {
      window.clearTimeout(pendingBuilderHttpTimerRef.current);
    }
    pendingBuilderHttpTimerRef.current = window.setTimeout(() => {
      pendingBuilderHttpTimerRef.current = null;
      lastBuilderHttpRefreshRef.current = Date.now();
      void refreshPiProtocol(activePiProjectId);
    }, 1800 - elapsed);
    return () => {
      if (pendingBuilderHttpTimerRef.current !== null) {
        window.clearTimeout(pendingBuilderHttpTimerRef.current);
        pendingBuilderHttpTimerRef.current = null;
      }
    };
  }, [tab, connectedToRustServer, activePiProjectId, builderRefreshNonce, refreshPiProtocol]);

  const showToast = useCallback((msg: string, isError = false) => {
    setSnapToast(msg);
    setSnapToastIsError(Boolean(isError));
    window.setTimeout(() => {
      setSnapToast((curr) => (curr === msg ? null : curr));
    }, isError ? 4200 : 2600);
  }, []);

  const globalPause = useGlobalPause(showToast);
  const { receive: receiveGlobalPause, refresh: refreshGlobalPause } = globalPause;
  const allPaused = Boolean(globalPause.state?.global_paused);
  const playingRecording = Boolean(activeRecording);
  useEffect(() => {
    // Live updates are ignored during playback, so catch up when it ends.
    if (connectedToRustServer && !playingRecording) void refreshGlobalPause();
  }, [connectedToRustServer, playingRecording, refreshGlobalPause]);

  const applyBundleJson = useCallback((bundleJson: string) => {
    const parsed = JSON.parse(bundleJson) as {
      scene: RenderScene;
      telemetry: SceneTelemetry;
    };
    setRenderScene(parsed.scene);
    setTelemetry(parsed.telemetry);
  }, []);

  // Sync live daemon role, mesh peer topology, and ANV-22 capacity/pressure metrics into the Rust WASM scene
  useEffect(() => {
    const bridge = bridgeRef.current;
    if (!wasmReady || !bridge || typeof bridge.set_daemon_topology_bundle_json !== "function") {
      return;
    }
    const machineByKey = new Map<string, NonNullable<typeof capacityReport>["machines"][number]>();
    for (const m of capacityReport?.machines ?? []) {
      machineByKey.set(m.node_id.toLowerCase(), m);
      if (m.node_label) machineByKey.set(m.node_label.toLowerCase(), m);
    }
    const selfCap = daemonHealth
      ? machineByKey.get(daemonHealth.node.node_id.toLowerCase()) ??
        machineByKey.get(daemonHealth.node.label.toLowerCase())
      : undefined;
    const formatNodeQuotaSummary = (
      cap?: NonNullable<typeof capacityReport>["machines"][number]
    ): string | null => {
      const qs = cap?.provider_quotas ?? [];
      if (qs.length === 0) return null;
      const parts = qs
        .map((q) => {
          if (q.status !== "ok" || q.windows.length === 0) return null;
          const short = q.display_name.split(" ")[0] || q.provider;
          const picked = pickCompactQuotaWindow(q.windows, 20);
          if (!picked) {
            return q.windows.some((w) => w.metered === false) ? `${short} active` : null;
          }
          const suffix = picked.isLowBurst ? " (5h!)" : "";
          return `${short} ${Math.round(picked.window.remaining_percent)}%${suffix}`;
        })
        .filter((s): s is string => Boolean(s));
      return parts.length > 0 ? parts.slice(0, 3).join(" · ") : null;
    };

    const payload = activeRecording
      ? activeRecording.daemonTopology ?? null
      : daemonAttached && daemonHealth
        ? {
            attached: true,
            role: daemonHealth.role.role,
            term: daemonHealth.role.term,
            node_id: daemonHealth.node.node_id,
            node_label: daemonHealth.node.label,
            mesh_provider: daemonHealth.mesh_provider,
            self_os: daemonCluster?.self_platform?.os ?? daemonHealth.platform?.os ?? "",
            self_environment:
              daemonCluster?.self_platform?.environment ?? daemonHealth.platform?.environment ?? "",
            self_capabilities:
              daemonCluster?.self_platform?.capabilities ?? daemonHealth.platform?.capabilities ?? [],
            self_harnesses: daemonCluster?.self_harnesses ?? [],
            self_cpu_pct:
              typeof selfCap?.cpu_usage_percent === "number"
                ? Math.round(selfCap.cpu_usage_percent)
                : null,
            self_mem_pct:
              typeof selfCap?.mem_used_percent === "number"
                ? Math.round(selfCap.mem_used_percent)
                : null,
            self_disk_pct:
              typeof selfCap?.disk_used_percent === "number"
                ? Math.round(selfCap.disk_used_percent)
                : null,
            self_active_builders: selfCap
              ? Math.max(selfCap.active_agents.length, selfCap.active_builders ?? 0)
              : 0,
            self_active_builders_known: selfCap?.active_builders_known ?? true,
            self_waiting_agents: selfCap?.waiting_agents_count ?? 0,
            self_pressure_level: selfCap?.pressure_level ?? null,
            self_availability_label: selfCap?.estimated_availability ?? null,
            self_quota_summary: formatNodeQuotaSummary(selfCap),
            peers: (daemonCluster?.peers ?? []).map((p) => {
              const pCap =
                machineByKey.get(p.node_id.toLowerCase()) ??
                machineByKey.get(p.label.toLowerCase());
              return {
                node_id: p.node_id,
                label: p.label,
                role: p.role,
                mesh_provider: daemonCluster?.mesh.provider ?? daemonHealth.mesh_provider,
                online: p.online,
                os: p.platform?.os ?? "",
                environment: p.platform?.environment ?? "",
                capabilities: p.platform?.capabilities ?? [],
                harnesses: p.harnesses ?? [],
                cpu_pct:
                  typeof pCap?.cpu_usage_percent === "number"
                    ? Math.round(pCap.cpu_usage_percent)
                    : null,
                mem_pct:
                  typeof pCap?.mem_used_percent === "number"
                    ? Math.round(pCap.mem_used_percent)
                    : null,
                disk_pct:
                  typeof pCap?.disk_used_percent === "number"
                    ? Math.round(pCap.disk_used_percent)
                    : null,
                active_builders: pCap
                  ? Math.max(pCap.active_agents.length, pCap.active_builders ?? 0)
                  : 0,
                active_builders_known: pCap?.active_builders_known ?? p.online,
                waiting_agents: pCap?.waiting_agents_count ?? 0,
                pressure_level: pCap?.pressure_level ?? null,
                availability_label: pCap?.estimated_availability ?? null,
                quota_summary: formatNodeQuotaSummary(pCap),
              };
            }),
          }
        : null;
    try {
      applyBundleJson(bridge.set_daemon_topology_bundle_json(JSON.stringify(payload)));
    } catch {
      // Ignore transient bridge init timing
    }
  }, [
    wasmReady,
    activeRecording,
    daemonAttached,
    daemonHealth,
    daemonCluster,
    capacityReport,
    applyBundleJson,
  ]);

  // The timeline can retain removed projects and lack idle ones. Reconcile live mats
  // without appending synthetic events to history or changing archive offsets.
  const atLiveEnd = timelineCursor === timelineEvents.length;
  useEffect(() => {
    const bridge = bridgeRef.current;
    if (!wasmReady || !bridge || !atLiveEnd || activeRecording || !globalContext.projects.length) return;
    const workItem = (item: WorkItemSnapshot) => ({
      id: item.id,
      title: item.title,
      priority: item.priority,
      agent_name: item.agent_name ?? "default",
      status: item.status,
      progress_note: item.progress_note ?? null,
      result_summary: item.result_summary ?? null,
      steering_notes: (item.steering_notes ?? []).map((note) => note.directive),
    });
    const projects = globalContext.projects.map(({ project, stack }) => ({
      project_id: project.id,
      name: project.name,
      summary: project.summary ?? "",
      default_agent: project.default_agent ?? "default",
      stack_revision: project.stack_revision ?? 0,
      active: (stack.active_items?.length ? stack.active_items : stack.active ? [stack.active] : []).map(workItem),
      queued: (stack.queued ?? []).map(workItem),
      recent_terminal: (stack.recent_terminal ?? []).map(workItem),
    }));
    bridge.apply_transient_event_json(JSON.stringify({ type: "project_inventory", projects }));
    applyBundleJson(bridge.render_bundle_json());
  }, [wasmReady, atLiveEnd, activeRecording, globalContext.projects, applyBundleJson]);

  // Sync live application-level Composable Contexts + per-project overrides into the Rust WASM
  // engine so the 3D Laws & Contexts Deck (`contexts_hub`) and its overhead target wires reflect
  // every active Law/Guardrail and project override in real time.
  useEffect(() => {
    const bridge = bridgeRef.current;
    if (
      !wasmReady ||
      !bridge ||
      typeof bridge.set_composable_contexts_bundle_json !== "function"
    ) {
      return;
    }
    const project_overrides: Record<
      string,
      {
        default_context_policy: string;
        attached_contexts: string[];
        disabled_contexts: string[];
        default_skills: string[];
      }
    > = {};
    for (const entry of globalContext.projects ?? []) {
      const p = entry.project;
      if (!p?.id) continue;
      project_overrides[p.id] = {
        default_context_policy: p.properties?.default_context_policy ?? "strict",
        attached_contexts: p.properties?.attached_contexts ?? [],
        disabled_contexts: p.properties?.disabled_contexts ?? [],
        default_skills: p.properties?.default_skills ?? [],
      };
    }
    const payload = activeRecording
      ? { contexts: [], project_overrides: {} }
      : { contexts: composableContexts, project_overrides };
    try {
      applyBundleJson(bridge.set_composable_contexts_bundle_json(JSON.stringify(payload)));
    } catch {
      // Ignore transient bridge init timing
    }
  }, [wasmReady, activeRecording, composableContexts, globalContext.projects, applyBundleJson]);

  // Sync live Shared Agent Hall profiles (built-in Human Trier & Videographer, operator, and PM
  // agents) straight into the Rust WASM engine so `agent_hall` always renders the live roster.
  useEffect(() => {
    const bridge = bridgeRef.current;
    if (
      !wasmReady ||
      !bridge ||
      typeof bridge.set_agent_profiles_bundle_json !== "function"
    ) {
      return;
    }
    const payload = activeRecording ? [] : agentProfiles;
    try {
      applyBundleJson(bridge.set_agent_profiles_bundle_json(JSON.stringify(payload)));
    } catch {
      // Ignore transient bridge init timing
    }
  }, [wasmReady, activeRecording, agentProfiles, applyBundleJson]);

  // Sync live per-building LLM model overrides + control-plane default model into Rust WASM
  // so every AI building's floating ModelTag pill & interactive game menu reflect updates live.
  useEffect(() => {
    const bridge = bridgeRef.current;
    if (
      !wasmReady ||
      !bridge ||
      typeof bridge.set_building_models_bundle_json !== "function"
    ) {
      return;
    }
    const defaultModel = activeRecording
      ? activeRecording.model ?? null
      : llmStatus?.configured && llmStatus.model && llmStatus.model !== "none"
        ? llmStatus.model
        : null;
    const payload = activeRecording
      ? { models: {}, default_model: defaultModel }
      : { models: buildingModels, default_model: defaultModel };
    try {
      applyBundleJson(bridge.set_building_models_bundle_json(JSON.stringify(payload)));
    } catch {
      // Ignore transient bridge init timing
    }
  }, [wasmReady, activeRecording, buildingModels, llmStatus?.configured, llmStatus?.model, applyBundleJson]);

  // Hot-path WASM sync: seeks native Rust engine to `cursorRef` & parses `{ scene, telemetry }` ONCE!
  const syncSceneFromWasm = useCallback(() => {
    const b = bridgeRef.current;
    if (!b) return;
    try {
      applyBundleJson(b.seek_to_bundle_json(cursorRef.current));
    } catch (err) {
      console.error("Failed syncing scene from WASM:", err);
    }
  }, [applyBundleJson]);

  // Coalesce high-frequency live WS bursts (e.g. rapid Codex tool streams) to <= 1 WASM render/frame
  const scheduleSceneSync = useCallback(() => {
    if (pendingSceneSyncRafRef.current !== null) return;
    pendingSceneSyncRafRef.current = window.requestAnimationFrame(() => {
      pendingSceneSyncRafRef.current = null;
      syncSceneFromWasm();
    });
  }, [syncSceneFromWasm]);

  // Full sync including rules & generated macro preview (only needed on init / rule edits / layout reset)
  const syncFromWasm = useCallback(() => {
    const b = bridgeRef.current;
    if (!b) return;
    try {
      applyBundleJson(b.render_bundle_json());
      setRules(JSON.parse(b.rules_json()) as BehaviorRule[]);
      setMacroSource(b.macro_source_preview());
    } catch (err) {
      console.error("Failed syncing from WASM:", err);
    }
  }, [applyBundleJson]);

  useEffect(() => {
    return () => {
      if (pendingSceneSyncRafRef.current !== null) {
        window.cancelAnimationFrame(pendingSceneSyncRafRef.current);
      }
      if (pendingScrubRafRef.current !== null) {
        window.cancelAnimationFrame(pendingScrubRafRef.current);
      }
    };
  }, []);

  const openChatWindow = useCallback(() => {
    setStudioOpen(true);
    setTab("chat");
    setUnreadReplies(0);
    setFloatingReply(null);
    chatStickToBottomRef.current = true;
    window.requestAnimationFrame(() => {
      chatInputRef.current?.focus({ preventScroll: true });
      if (!showcaseMode && chatMessagesRef.current) {
        chatMessagesRef.current.scrollTop = chatMessagesRef.current.scrollHeight;
      }
    });
  }, [showcaseMode]);

  // Deterministic event-sourced time-travel renderer:
  // Replays directly inside native Rust WASM memory (`seek_to_bundle_json`) with ZERO per-event
  // JSON round-trips and ZERO legacy Excalidraw document rebuilds!
  const renderAtCursor = useCallback(
    (events: VizEvent[], targetCursor: number, forceReload = false) => {
      const b = bridgeRef.current;
      if (!b) return;
      const clamped = Math.max(0, Math.min(targetCursor, events.length));
      const prevCursor = cursorRef.current;

      if (forceReload) {
        b.load_events_json(JSON.stringify(events));
      }

      if (!forceReload && clamped >= prevCursor) {
        const addedChat: ChatMessageItem[] = [];
        for (let i = prevCursor; i < clamped; i++) {
          const ci = extractChatItem(events[i]);
          if (ci) addedChat.push(ci);
        }
        if (addedChat.length > 0) {
          setChatMessages((prev) => {
            const next = [...prev];
            for (const ci of addedChat) {
              if (!next.some((x) => x.id === ci.id && x.seq === ci.seq)) {
                next.push(ci);
              }
            }
            return next.sort((a, bItem) => a.seq - bItem.seq);
          });
        }
        cursorRef.current = clamped;
        setTimelineCursor(clamped);
        applyBundleJson(b.seek_to_bundle_json(clamped));
        return;
      }

      const rebuiltChat: ChatMessageItem[] = [];
      const seenChatKeys = new Set<string>();
      for (let i = 0; i < clamped; i++) {
        const ci = extractChatItem(events[i]);
        if (ci) {
          const key = `${ci.id}:${ci.seq}`;
          if (!seenChatKeys.has(key)) {
            seenChatKeys.add(key);
            rebuiltChat.push(ci);
          }
        }
      }
      rebuiltChat.sort((a, bItem) => a.seq - bItem.seq);
      setChatMessages((prev) => reconcileChatLists(prev, rebuiltChat));
      cursorRef.current = clamped;
      setTimelineCursor(clamped);
      applyBundleJson(b.seek_to_bundle_json(clamped));
    },
    [applyBundleJson]
  );

  // Fast-path incremental single-step apply (coalesces high-frequency live renders to 1 rAF)
  const applySingleEventToView = useCallback(
    (ev: VizEvent, coalesceRender = false) => {
      const b = bridgeRef.current;
      if (!b) return;
      if (ev.type === "work_activated" && typeof ev.work_id === "string") {
        setActiveWorkId(ev.work_id);
      }
      const chatItem = extractChatItem(ev);
      if (chatItem) {
        setChatMessages((prev) => {
          if (prev.some((m) => m.id === chatItem.id && m.seq === chatItem.seq)) {
            return prev;
          }
          return [...prev, chatItem].sort((a, bItem) => a.seq - bItem.seq);
        });
        if (chatItem.sender === "assistant") {
          const viewingChat = studioOpenRef.current && tabRef.current === "chat";
          if (!viewingChat) {
            setUnreadReplies((n) => n + 1);
            setFloatingReply(chatItem);
          } else {
            setFloatingReply(null);
          }
        }
      }
      if (coalesceRender) {
        scheduleSceneSync();
      } else {
        syncSceneFromWasm();
      }
    },
    [scheduleSceneSync, syncSceneFromWasm]
  );

  const handleIncomingEvent = useCallback(
    (ev: VizEvent, prompt?: string, ctx?: GlobalProjectContextSnapshot) => {
      if (prompt !== undefined && prompt !== lastGlobalPromptRef.current) {
        lastGlobalPromptRef.current = prompt;
        setGlobalPrompt(prompt);
        if (ctx !== undefined) setGlobalContext(ctx);
      } else if (prompt === undefined && ctx !== undefined) {
        setGlobalContext(ctx);
      }

      if (ev.type === "burst_window_tick") {
        // Only apply live countdown ticks when currently caught up at the live edge
        if (
          cursorRef.current === timelineRef.current.length &&
          (speedRef.current === "live" || isPlayingRef.current)
        ) {
          const b = bridgeRef.current;
          if (b) {
            b.apply_transient_event_json(JSON.stringify(ev));
            if (pendingSceneSyncRafRef.current === null) {
              pendingSceneSyncRafRef.current = window.requestAnimationFrame(() => {
                pendingSceneSyncRafRef.current = null;
                const br = bridgeRef.current;
                if (br) applyBundleJson(br.render_bundle_json());
              });
            }
          }
        }
        return;
      }

      // Append parsed event ONCE into native Rust WASM timeline (zero Excalidraw rebuild!)
      const b = bridgeRef.current;
      if (b) {
        b.push_event_json(JSON.stringify(ev));
      }

      const nextEvents = [...timelineRef.current, ev];
      timelineRef.current = nextEvents;
      setTimelineEvents(nextEvents);
      setEventFeed((prev) => [ev, ...prev].slice(0, 120));

      if (
        ev.type === "builder_checkpoint_received" ||
        ev.type === "lease_updated" ||
        ev.type === "specialist_agent_updated" ||
        ev.type === "project_signal_emitted" ||
        ev.type === "agent_profile_changed" ||
        ev.type === "scheduled_task_changed" ||
        ev.type === "scheduler_pinged_agent" ||
        ev.type === "pm_inbox_updated" ||
        ev.type === "read_only_pm_consult_updated" ||
        ev.type === "feeder_dispatched" ||
        ev.type === "project_properties_updated" ||
        ev.type === "work_completed" ||
        ev.type === "work_queued" ||
        ev.type === "work_activated" ||
        ev.type === "work_failed" ||
        ev.type === "work_cancelled" ||
        ev.type === "work_amended" ||
        ev.type === "work_progress_updated" ||
        ev.type === "question_prompt_updated" ||
        ev.type === "builder_tool_activity" ||
        ev.type === "responder_started" ||
        ev.type === "responder_completed" ||
        ev.type === "categorization_started" ||
        ev.type === "burst_categorized" ||
        ev.type === "clause_routed" ||
        ev.type === "project_tool_call_started" ||
        ev.type === "project_tool_call_completed" ||
        ev.type === "factory_capability_started" ||
        ev.type === "factory_capability_completed" ||
        ev.type === "builder_reasoning_updated" ||
        ev.type === "builder_token_usage" ||
        ev.type === "placement_decision_recorded" ||
        ev.type === "composable_context_updated"
      ) {
        setBuilderRefreshNonce((n) => n + 1);
        setWorkbenchEpoch((n) => n + 1);
      }

      const speed = speedRef.current;
      const wasAtHead = cursorRef.current === nextEvents.length - 1;

      if (speed === "live" && isPlayingRef.current && wasAtHead) {
        cursorRef.current = nextEvents.length;
        setTimelineCursor(nextEvents.length);
        lastStepAtRef.current = Date.now();
        applySingleEventToView(ev, true);
        return;
      }

      if (speed === "step") {
        // Manual step mode: buffer arriving event onto timeline without jumping ahead
        return;
      }

      // When builder activity is stacked, coalesce live streaming builder micro-events immediately
      // while caught up so playback stays brisk instead of lagging behind 150 tool ticks.
      if (isPlayingRef.current && wasAtHead && isStackableBuilderEvent(ev)) {
        cursorRef.current = nextEvents.length;
        setTimelineCursor(nextEvents.length);
        lastStepAtRef.current = Date.now();
        applySingleEventToView(ev, true);
        return;
      }

      // Slow-mo playback (`slow` / `medium` / `fast`): show first idle event immediately,
      // then let the paced timer step through subsequent events smoothly one by one!
      const delay = getStepDelayMs(speed);
      const elapsed = Date.now() - lastStepAtRef.current;
      if (isPlayingRef.current && wasAtHead && elapsed >= delay) {
        cursorRef.current = nextEvents.length;
        setTimelineCursor(nextEvents.length);
        lastStepAtRef.current = Date.now();
        applySingleEventToView(ev, true);
      }
    },
    [applyBundleJson, applySingleEventToView]
  );

  // Paced slow-mo playback driver stepping cleanly across displayTimeline items
  // (jumps an entire stacked builder burst in one crisp step unless unstacked!)
  useEffect(() => {
    if (!isPlaying || playbackSpeed === "step") return;
    if (timelineCursor >= timelineEvents.length) return;

    if (playbackSpeed === "live") {
      renderAtCursor(timelineEvents, timelineEvents.length);
      lastStepAtRef.current = Date.now();
      return;
    }

    const delay = getStepDelayMs(playbackSpeed);
    const elapsed = Date.now() - lastStepAtRef.current;
    const waitMs = Math.max(80, delay - elapsed);
    const timer = window.setTimeout(() => {
      const items = displayTimelineRef.current;
      const nextItem = items.find((it) => it.endStep > cursorRef.current);
      if (nextItem) {
        lastStepAtRef.current = Date.now();
        if (nextItem.endStep === cursorRef.current + 1) {
          const nextEv = timelineRef.current[nextItem.endStep - 1];
          cursorRef.current = nextItem.endStep;
          setTimelineCursor(nextItem.endStep);
          applySingleEventToView(nextEv);
        } else {
          renderAtCursor(timelineRef.current, nextItem.endStep);
        }
      }
    }, waitMs);

    return () => window.clearTimeout(timer);
  }, [isPlaying, playbackSpeed, timelineCursor, timelineEvents, applySingleEventToView, renderAtCursor]);

  const scrubTo = useCallback(
    (target: number) => {
      setIsPlaying(false);
      renderAtCursor(timelineRef.current, target);
    },
    [renderAtCursor]
  );

  const scrubToDisplayIndex = useCallback(
    (displayIdx: number) => {
      setIsPlaying(false);
      let target = 0;
      if (displayIdx > 0) {
        const items = displayTimelineRef.current;
        const item = items[Math.min(displayIdx - 1, items.length - 1)];
        if (!item) return;
        target = item.endStep;
      }
      pendingScrubTargetRef.current = target;
      setTimelineCursor(target);
      if (pendingScrubRafRef.current === null) {
        pendingScrubRafRef.current = window.requestAnimationFrame(() => {
          pendingScrubRafRef.current = null;
          const t = pendingScrubTargetRef.current;
          pendingScrubTargetRef.current = null;
          if (t !== null) {
            renderAtCursor(timelineRef.current, t);
          }
        });
      }
    },
    [renderAtCursor]
  );

  const stepBack = useCallback(() => {
    setIsPlaying(false);
    const items = displayTimelineRef.current;
    const cur = cursorRef.current;
    let prevStep = 0;
    for (let i = items.length - 1; i >= 0; i--) {
      if (items[i].endStep < cur) {
        prevStep = items[i].endStep;
        break;
      }
    }
    renderAtCursor(timelineRef.current, prevStep);
  }, [renderAtCursor]);

  const stepForward = useCallback(() => {
    setIsPlaying(false);
    const items = displayTimelineRef.current;
    const nextItem = items.find((it) => it.endStep > cursorRef.current);
    if (!nextItem) return;
    lastStepAtRef.current = Date.now();
    if (nextItem.endStep === cursorRef.current + 1) {
      const nextEv = timelineRef.current[nextItem.endStep - 1];
      cursorRef.current = nextItem.endStep;
      setTimelineCursor(nextItem.endStep);
      applySingleEventToView(nextEv);
    } else {
      renderAtCursor(timelineRef.current, nextItem.endStep);
    }
  }, [applySingleEventToView, renderAtCursor]);

  const togglePlayPause = useCallback(() => {
    if (playbackSpeed === "step") {
      setPlaybackSpeed("medium");
      if (cursorRef.current >= timelineRef.current.length && timelineRef.current.length > 0) {
        renderAtCursor(timelineRef.current, 0);
      }
      lastStepAtRef.current = 0;
      setIsPlaying(true);
      return;
    }
    if (isPlayingRef.current) {
      setIsPlaying(false);
    } else {
      if (cursorRef.current >= timelineRef.current.length && timelineRef.current.length > 0) {
        renderAtCursor(timelineRef.current, 0);
      }
      lastStepAtRef.current = 0;
      setIsPlaying(true);
    }
  }, [playbackSpeed, renderAtCursor]);

  // Re-attaches live following: a slower playback speed would fall behind the next burst again.
  const jumpToLive = useCallback(() => {
    pendingScrubTargetRef.current = null;
    renderAtCursor(timelineRef.current, timelineRef.current.length);
    lastStepAtRef.current = Date.now();
    if (activeRecordingRef.current) return;
    setPlaybackSpeed("live");
    setIsPlaying(true);
  }, [renderAtCursor]);
  const followState =
    !isPlaying || playbackSpeed === "step" ? "paused" : atLiveEnd ? "following" : "behind";

  // Global Cmd/Ctrl+K shortcut for Studio Command Palette
  useEffect(() => {
    if (showcaseMode) return;
    const onGlobalKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setAdminMenuOpen(false);
        setCommandPaletteOpen((open) => !open);
      } else if (
        (e.metaKey || e.ctrlKey) &&
        e.shiftKey &&
        !e.altKey &&
        e.key.toLowerCase() === "i"
      ) {
        e.preventDefault();
        setActiveView("inbox");
        void refreshExecutionInbox();
      }
    };
    window.addEventListener("keydown", onGlobalKeyDown);
    return () => window.removeEventListener("keydown", onGlobalKeyDown);
  }, [showcaseMode, refreshExecutionInbox]);

  // Keyboard shortcuts for effortless timeline scrubbing (← / → to step, P to play/pause)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (commandPaletteOpen || doctorModalOpen) return;
      const tag = (e.target as HTMLElement | null)?.tagName;
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
      if (e.key === "ArrowLeft") {
        e.preventDefault();
        stepBack();
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        stepForward();
      } else if (e.key === "p" || e.key === "P") {
        e.preventDefault();
        togglePlayPause();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [stepBack, stepForward, togglePlayPause, commandPaletteOpen, doctorModalOpen]);

  // Collapse quick prompts & clear unread badge when chat is open
  useEffect(() => {
    if (chatMessages.length > 0) {
      setPromptsOpen(false);
    }
    if ((studioOpen && tab === "chat") || detachedPanels.chat.open) {
      setUnreadReplies(0);
      setFloatingReply(null);
    }
  }, [chatMessages.length, studioOpen, tab, detachedPanels.chat.open]);

  // 1. Initialize Rust WASM Houdini isometric renderer
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        await initWasm();
        if (cancelled) return;
        const bridge = new WasmIsoBridge();
        if (!initialLayoutPrefs.showGrid) {
          bridge.set_show_grid_bundle(false);
        }
        if (!initialLayoutPrefs.showFsTree) {
          bridge.set_show_fs_tree(false);
        }
        if (hiddenProjectsRef.current.length > 0) {
          bridge.set_hidden_projects_json(JSON.stringify(hiddenProjectsRef.current));
        }
        bridgeRef.current = bridge;
        setParts(JSON.parse(bridge.part_catalog_json()) as PartCatalogEntry[]);
        setRenderScene(JSON.parse(bridge.render_scene_json()) as RenderScene);
        setRules(JSON.parse(bridge.rules_json()) as BehaviorRule[]);
        setTelemetry(JSON.parse(bridge.telemetry_json()) as SceneTelemetry);
        setMacroSource(bridge.macro_source_preview());
        setWasmReady(true);
      } catch (err) {
        setWasmError(err instanceof Error ? err.message : String(err));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  // 2. Connect live to native Rust `anvil-viz-server` over WebSocket (no fake local driver)
  useEffect(() => {
    if (!wasmReady || showcaseMode) return;
    let ws: WebSocket | null = null;
    let retryTimer: number | null = null;
    let disposed = false;

    const connect = () => {
      if (disposed) return;
      try {
        ws = new WebSocket(SERVER_WS_URL);
      } catch {
        setConnectedToRustServer(false);
        retryTimer = window.setTimeout(connect, 2000);
        return;
      }

      ws.onopen = () => setConnectedToRustServer(true);

      ws.onmessage = (evt) => {
        const b = bridgeRef.current;
        if (!b) return;
        if (activeRecordingRef.current) return;
        try {
          const msg = JSON.parse(String(evt.data)) as ServerWireMsg;
          if (msg.kind === "snapshot") {
            const filtered = msg.events.filter((e) => e.type !== "burst_window_tick");
            timelineRef.current = filtered;
            setTimelineEvents(filtered);
            setBurstConfig(msg.burst_config);
            lastGlobalPromptRef.current = msg.global_context_prompt;
            setGlobalPrompt(msg.global_context_prompt);
            setGlobalContext(msg.global_context ?? { projects: [] });
            setLlmStatus(msg.llm_status);
            if (msg.runtime_mode) {
              setRuntimeMode(msg.runtime_mode);
            }
            if (Array.isArray(msg.workspace_sync_conflicts)) {
              setWorkspaceSyncConflicts(msg.workspace_sync_conflicts);
            }
            if (Array.isArray(msg.chat_processing_failures)) {
              setChatProcessingFailures(msg.chat_processing_failures);
            }
            setBaselineEventCount(
              typeof msg.baseline_event_count === "number" ? msg.baseline_event_count : 0
            );
            setArchiveState(msg.archive_state ?? null);
            receiveGlobalPause(msg.global_pause);
            if (Array.isArray(msg.ops_runs)) {
              setOpsRuns(msg.ops_runs);
            }
            if (Array.isArray(msg.browser_handoffs)) {
              setBrowserHandoffs(msg.browser_handoffs);
            }
            if (Array.isArray(msg.composable_contexts)) {
              setComposableContexts(msg.composable_contexts);
            }
            if (Array.isArray(msg.scheduled_tasks)) {
              setScheduledTasks(msg.scheduled_tasks);
              setSchedulesHydrated(true);
            }
            if (Array.isArray(msg.agent_profiles)) {
              setAgentProfiles(msg.agent_profiles);
            }
            if (msg.building_models && typeof msg.building_models === "object") {
              setBuildingModels(msg.building_models);
            }
            if (msg.profiles_catalog) {
              const epochChanged =
                lastStateEpochRef.current !== null &&
                msg.profiles_catalog.state_epoch !== lastStateEpochRef.current;
              lastStateEpochRef.current = msg.profiles_catalog.state_epoch;
              setProfilesCatalog(msg.profiles_catalog);
              if (epochChanged) {
                setExpandedBuilderStacks({});
                setArchiveSearchHits([]);
                setArchiveSearchSubmitted(null);
                setFloatingReply(null);
                setUnreadReplies(0);
                setActiveHandoffId(null);
                setActiveGoalsCount(0);
                setGoalsHydrated(false);
                setPendingGoalVetosCount(0);
                setLiveGoalDispatchStatuses({});
                setContextsRefreshNonce((n) => n + 1);
                setSchedulesRefreshNonce((n) => n + 1);
              }
            }
            setGoalsRefreshNonce((n) => n + 1);
            void bridgeApi
              .listChats(50)
              .then((res) => {
                if (Array.isArray(res?.chats)) {
                  setChatStacks(res.chats);
                  setActiveChatDestination((cur) => {
                    if (cur === "local_chat") return cur;
                    const exists = res.chats.some((c) => c.destination === cur);
                    return exists ? cur : "local_chat";
                  });
                }
              })
              .catch(() => {});
            setEventFeed([...filtered].reverse().slice(0, 120));
            lastStepAtRef.current = Date.now();
            renderAtCursor(filtered, filtered.length, true);
            setSnapshotHydrated(true);
          } else if (msg.kind === "event") {
            handleIncomingEvent(msg.event, msg.global_context_prompt, msg.global_context);
            if (msg.event.type === "scheduled_task_changed") {
              setSchedulesRefreshNonce((n) => n + 1);
              void bridgeApi
                .listSchedules()
                .then((res) => {
                  if (Array.isArray(res?.tasks)) {
                    setScheduledTasks(res.tasks);
                    setSchedulesHydrated(true);
                  }
                })
                .catch(() => {});
            } else if (msg.event.type === "agent_profile_changed") {
              void bridgeApi
                .listProjectAgents("*")
                .then((res) => {
                  if (Array.isArray(res?.profiles)) setAgentProfiles(res.profiles);
                })
                .catch(() => {});
            }
          } else if (msg.kind === "global_pause_updated") {
            receiveGlobalPause(msg.state);
          } else if (msg.kind === "ops_code_event") {
            setOpsRuns((prev) => applyOpsCodeStreamEvent(prev, msg.event));
          } else if (msg.kind === "browser_handoff_updated") {
            setBrowserHandoffs((prev) => upsertBrowserHandoff(prev, msg.session));
            if (msg.session.status === "waiting_for_user") {
              setActiveHandoffId((cur) => cur ?? msg.session.session_id);
            }
            setWorkbenchEpoch((n) => n + 1);
          } else if (msg.kind === "browser_handoffs_synced") {
            const nextSessions = Array.isArray(msg.sessions) ? msg.sessions : [];
            setBrowserHandoffs(nextSessions);
            setActiveHandoffId((cur) =>
              cur && nextSessions.some((s) => s.session_id === cur) ? cur : null
            );
            setWorkbenchEpoch((n) => n + 1);
          } else if (msg.kind === "config_updated") {
            setBurstConfig(msg.burst_config);
          } else if (msg.kind === "runtime_mode_updated") {
            setRuntimeMode(msg.runtime_mode);
          } else if (msg.kind === "workspace_sync_conflicts_updated") {
            setWorkspaceSyncConflicts(Array.isArray(msg.conflicts) ? msg.conflicts : []);
            setWorkbenchEpoch((n) => n + 1);
          } else if (msg.kind === "chat_processing_updated") {
            setChatProcessingFailures(Array.isArray(msg.failures) ? msg.failures : []);
            setWorkbenchEpoch((n) => n + 1);
          } else if (msg.kind === "cluster_updated") {
            setDaemonCluster(msg.cluster ?? null);
            setWorkbenchEpoch((n) => n + 1);
          } else if (msg.kind === "contexts_updated") {
            setContextsRefreshNonce((n) => n + 1);
            setWorkbenchEpoch((n) => n + 1);
            void bridgeApi
              .listProcessContexts()
              .then((res) => {
                if (Array.isArray(res?.contexts)) setComposableContexts(res.contexts);
              })
              .catch(() => {});
            void bridgeApi
              .getMetadataSnapshot()
              .then((snap) => {
                setGlobalContext(snap.global_context ?? { projects: [] });
                setGlobalPrompt(snap.global_context_prompt);
              })
              .catch(() => {});
          } else if (msg.kind === "goals_updated") {
            setGoalsRefreshNonce((n) => n + 1);
            setWorkbenchEpoch((n) => n + 1);
          } else if (msg.kind === "workbench_updated") {
            setWorkbenchEpoch((n) => n + 1);
          } else if (msg.kind === "profiles_updated") {
            if (msg.catalog) {
              setProfilesCatalog(msg.catalog);
            }
          } else if (msg.kind === "building_models_updated") {
            if (msg.models && typeof msg.models === "object") {
              setBuildingModels(msg.models);
            }
          } else if (msg.kind === "reset") {
            timelineRef.current = [];
            cursorRef.current = 0;
            lastGlobalPromptRef.current = "(no tracked projects yet)\n";
            setTimelineEvents([]);
            setTimelineCursor(0);
            setExpandedBuilderStacks({});
            setBurstConfig(msg.burst_config);
            setLlmStatus(msg.llm_status);
            setEventFeed([]);
            setChatMessages([]);
            setLocalQuestionPromptOverrides({});
            setActiveChatDestination("local_chat");
            setChatStacks([]);
            setArchiveSearchHits([]);
            setArchiveSearchSubmitted(null);
            setOpsRuns([]);
            setBrowserHandoffs([]);
            setActiveHandoffId(null);
            setActiveGoalsCount(0);
            setPendingGoalVetosCount(0);
            setLiveGoalDispatchStatuses({});
            setGoalsRefreshNonce((n) => n + 1);
            setUnreadReplies(0);
            setFloatingReply(null);
            setGlobalPrompt("(no tracked projects yet)\n");
            setGlobalContext({ projects: [] });
            setArchiveState(null);
            setBaselineEventCount(0);
            applyBundleJson(b.clear_events_bundle_json());
          }
        } catch (err) {
          console.error("WS message parse error:", err);
        }
      };

      ws.onclose = () => {
        setConnectedToRustServer(false);
        if (!disposed) retryTimer = window.setTimeout(connect, 2000);
      };

      ws.onerror = () => ws?.close();
    };

    connect();
    const handleVisibility = () => {
      if (disposed || document.visibilityState !== "visible") return;
      if (!ws || ws.readyState === WebSocket.CLOSED || ws.readyState === WebSocket.CLOSING) {
        if (retryTimer !== null) {
          window.clearTimeout(retryTimer);
          retryTimer = null;
        }
        connect();
      }
      // When WS is already open, live events stream incrementally (and server lag automatically
      // pushes a fresh Snapshot), so avoid re-downloading and replaying the full event log on
      // every browser tab switch.
    };
    document.addEventListener("visibilitychange", handleVisibility);
    return () => {
      disposed = true;
      document.removeEventListener("visibilitychange", handleVisibility);
      if (retryTimer !== null) window.clearTimeout(retryTimer);
      ws?.close();
    };
  }, [wasmReady, showcaseMode, liveIsoMode, applyBundleJson, handleIncomingEvent, renderAtCursor]);

  // Drag-end isometric snapping callback -> Rust WASM inverse projection & snap
  const handleSnapNode = useCallback(
    (nodeId: string, worldDx: number, worldDy: number) => {
      const b = bridgeRef.current;
      if (!b) return;
      const nextSceneJson = b.snap_node_delta_scene(nodeId, worldDx, worldDy);
      setRenderScene(JSON.parse(nextSceneJson) as RenderScene);
      setMacroSource(b.macro_source_preview());
      try {
        const anchors = JSON.parse(b.node_anchors_json()) as Record<
          string,
          { x: number; y: number; z: number }
        >;
        const c = anchors[nodeId];
        if (c) {
          showToast(`Snapped "${nodeId}" → iso (${c.x}, ${c.y})`);
        }
      } catch {
        // ignore toast parse error
      }
    },
    [showToast]
  );

  // Top bar actions
  const toggleGrid = () => {
    const next = !showGrid;
    setShowGrid(next);
    const b = bridgeRef.current;
    if (b) applyBundleJson(b.set_show_grid_bundle(next));
  };

  const toggleFsTree = () => {
    const next = !showFsTree;
    setShowFsTree(next);
    const b = bridgeRef.current;
    if (b) {
      const nextSceneJson = b.set_show_fs_tree(next);
      setRenderScene(JSON.parse(nextSceneJson) as RenderScene);
    }
    showToast(`Isometric FS Tree: ${next ? "ON" : "OFF"}`);
  };

  const toggleProjectHidden = useCallback(
    (projectId: string) => {
      const b = bridgeRef.current;
      if (!b) return;
      restoredMatFilterRef.current = false;
      const nextScene = JSON.parse(b.toggle_project_hidden(projectId)) as RenderScene;
      setRenderScene(nextScene);
      const nextHidden = nextScene.hidden_projects ?? [];
      setHiddenProjects(nextHidden);
      const isNowHidden = nextHidden.includes(projectId);
      const label =
        nextScene.all_projects?.find((p) => p.id === projectId)?.name ?? projectId;
      showToast(
        isNowHidden
          ? `Hid "${label}" mat visually (still tracking live)`
          : `Showing "${label}" mat`
      );
    },
    [showToast]
  );

  const focusOnlyProject = useCallback(
    (projectId: string, nodeId?: string) => {
      const b = bridgeRef.current;
      if (!b) return;
      restoredMatFilterRef.current = false;
      const nextScene = JSON.parse(b.focus_only_project(projectId)) as RenderScene;
      setRenderScene(nextScene);
      setHiddenProjects(nextScene.hidden_projects ?? []);
      const proj = nextScene.all_projects?.find((p) => p.id === projectId);
      const targetNodeId = nodeId ?? proj?.node_id;
      if (targetNodeId) {
        window.requestAnimationFrame(() => {
          viewportRef.current?.focusNode(targetNodeId);
        });
      }
      showToast(`Focused on "${proj?.name ?? projectId}" (other mats hidden visually)`);
    },
    [showToast]
  );

  const showAllProjects = useCallback(() => {
    const b = bridgeRef.current;
    if (!b) return;
    restoredMatFilterRef.current = false;
    const nextScene = JSON.parse(b.show_all_projects()) as RenderScene;
    setRenderScene(nextScene);
    setHiddenProjects([]);
    showToast("Showing all project mats");
  }, [showToast]);

  useEffect(() => {
    if (!restoredMatFilterRef.current || !renderScene) return;
    const verdict = restoredMatFilterVerdict(
      renderScene.all_projects ?? [],
      globalContext.projects.map(({ project }) => project.id)
    );
    if (verdict === "wait") return;
    if (verdict === "reset") showAllProjects();
    else restoredMatFilterRef.current = false;
  }, [renderScene, globalContext.projects, showAllProjects]);

  const openFileVisualDiff = useCallback(
    async (projectId: string, path: string, worktreePath?: string, workerId?: string) => {
      const b = bridgeRef.current;
      let recordedPreview: FileDiffPreviewViz | null = null;
      if (b && !worktreePath) {
        try {
          recordedPreview = JSON.parse(
            b.fs_diff_preview_json(projectId, path, workerId)
          ) as FileDiffPreviewViz | null;
        } catch {
          recordedPreview = null;
        }
      }

      const toRecordedVisualDiff = (p: FileDiffPreviewViz): FileVisualDiff => ({
        project_id: projectId,
        path: p.path,
        status: p.status,
        added_lines: p.added_lines,
        removed_lines: p.removed_lines,
        is_binary: false,
        truncated: false,
        unified_diff: p.unified_diff,
        old_content: "",
        new_content: "",
      });

      // If in recording replay mode and we captured a recorded diff preview, show it immediately!
      if (activeRecordingRef.current && recordedPreview) {
        setDiffModal({
          projectId,
          path,
          worktreePath,
          diff: toRecordedVisualDiff(recordedPreview),
          loading: false,
          error: null,
          sourceNote: "Recorded snapshot",
        });
        return;
      }

      setDiffModal({
        projectId,
        path,
        worktreePath,
        diff: recordedPreview ? toRecordedVisualDiff(recordedPreview) : null,
        loading: connectedToRustServer,
        error: null,
        sourceNote: recordedPreview ? "Snapshot preview · fetching live git diff…" : undefined,
      });

      if (!connectedToRustServer) {
        if (!recordedPreview) {
          setDiffModal({
            projectId,
            path,
            worktreePath,
            diff: null,
            loading: false,
            error: "anvil-viz-server (:4177) is offline and no recorded diff snapshot was stored for this file.",
          });
        }
        return;
      }

      try {
        const res = await bridgeApi.getProjectFileDiff(projectId, path, worktreePath, workerId);
        setDiffModal({
          projectId,
          path,
          worktreePath,
          diff: res.diff,
          loading: false,
          error: null,
          sourceNote: workerId
            ? worktreePath
              ? `Live node ${workerId} (${worktreePath})`
              : `Live node ${workerId}`
            : worktreePath
              ? `Live git worktree (${worktreePath})`
              : "Live git workspace",
        });
      } catch (err) {
        if (recordedPreview) {
          setDiffModal({
            projectId,
            path,
            worktreePath,
            diff: toRecordedVisualDiff(recordedPreview),
            loading: false,
            error: null,
            sourceNote: "Recorded snapshot (live workspace unavailable)",
          });
        } else {
          setDiffModal({
            projectId,
            path,
            worktreePath,
            diff: null,
            loading: false,
            error: err instanceof Error ? err.message : String(err),
          });
        }
      }
    },
    [connectedToRustServer]
  );

  const handleChangePreferredEditor = useCallback((editorId: string) => {
    setPreferredEditor(editorId);
    try {
      window.localStorage.setItem("anvil_preferred_editor_v1", editorId);
    } catch {
      // ignore storage errors
    }
  }, []);

  useEffect(() => {
    if (!connectedToRustServer) return;
    let disposed = false;
    void bridgeApi
      .getEditors()
      .then((res) => {
        if (!disposed && Array.isArray(res.editors)) {
          setAvailableEditors(res.editors);
        }
      })
      .catch(() => {});
    void bridgeApi
      .getCatalog()
      .then((res) => {
        if (!disposed && res?.ok) {
          setModelCatalog(res);
        }
      })
      .catch(() => {});
    return () => {
      disposed = true;
    };
  }, [connectedToRustServer]);

  const openPathInEditor = useCallback(
    async (
      projectId: string,
      path: string,
      editorOverride?: string,
      worktreePath?: string
    ) => {
      const targetEditor = editorOverride ?? preferredEditor;
      setActionError(null);
      if (!connectedToRustServer) {
        setActionError("anvil-viz-server (:4177) is offline — cannot launch local editor.");
        return;
      }
      try {
        const res = await bridgeApi.openInEditor(projectId, path, targetEditor, worktreePath);
        showToast(
          `Opened ${path || worktreePath || `${projectId}/`} in ${res.opened.editor_label}`
        );
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        setActionError(msg);
        showToast(`Open in Editor failed: ${msg}`);
      }
    },
    [connectedToRustServer, preferredEditor, showToast]
  );

  const stageProjectWorktree = useCallback(
    (projectId: string, nextPath: string | undefined, workerId?: string) => {
      if (!nextPath) return;
      const shortName = nextPath.split("/").filter(Boolean).pop() ?? nextPath;
      showToast(`Staged worktree ${shortName} on ${projectId} node platform`);
      if (connectedToRustServer && !activeRecordingRef.current) {
        void bridgeApi.getProjectFsTree(projectId, nextPath, workerId).catch((err) => {
          const msg = err instanceof Error ? err.message : String(err);
          setActionError(msg);
          showToast(`Failed to load worktree tree: ${msg}`);
        });
      }
    },
    [connectedToRustServer, showToast]
  );

  const checkoutProjectWorktree = useCallback(
    async (projectId: string, worktreePath: string, label?: string) => {
      setActionError(null);
      if (!connectedToRustServer) {
        setActionError("anvil-viz-server (:4177) is offline — cannot checkout worktree.");
        return;
      }
      try {
        await bridgeApi.checkoutWorktree(projectId, worktreePath);
        showToast(`Checked out ${label ?? worktreePath} on ${projectId}`);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        setActionError(msg);
        showToast(`Checkout worktree failed: ${msg}`);
      }
    },
    [connectedToRustServer, showToast]
  );

  const consolidateProjectWorktree = useCallback(
    async (projectId: string, worktreePath: string, label?: string) => {
      setActionError(null);
      if (!connectedToRustServer) {
        setActionError("anvil-viz-server (:4177) is offline — cannot trigger consolidation.");
        return;
      }
      try {
        const res = await bridgeApi.consolidateWorktree(projectId, worktreePath);
        showToast(
          `Queued ${res.work_id}: consolidating ${res.source_branch ?? label ?? worktreePath} → ${res.target_branch} on ${projectId}`
        );
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        setActionError(msg);
        showToast(`Consolidate worktree failed: ${msg}`);
      }
    },
    [connectedToRustServer, showToast]
  );

  const handleConfirmDeleteWorktree = useCallback(
    async (wt: WorktreeHoverMeta, force: boolean) => {
      setActionError(null);
      await bridgeApi.deleteWorktree(wt.projectId, wt.path, force);
      showToast(
        `${wt.isPrunable ? "Pruned" : "Deleted"} worktree ${wt.branch ?? wt.label} from ${wt.projectId}`
      );
    },
    [showToast]
  );

  const handleIsoAction = useCallback(
    (act: {
      action: string;
      projectId: string;
      workerId?: string;
      path?: string;
      worktreePath?: string;
      editor?: string;
      wtMeta?: WorktreeHoverMeta;
    }) => {
      const b = bridgeRef.current;
      if (!b) return;
      if (act.action === "belt_adopt_repo") {
        setAdoptModalOpen(true);
      } else if (act.action === "fs_toggle_folder") {
        const nextSceneJson = b.toggle_fs_folder(act.projectId, act.path ?? "", act.workerId);
        setRenderScene(JSON.parse(nextSceneJson) as RenderScene);
      } else if (act.action === "fs_unfold_all") {
        const nextSceneJson = b.set_fs_fold_all(act.projectId, false, act.workerId);
        setRenderScene(JSON.parse(nextSceneJson) as RenderScene);
        showToast(`Unfolded all folders in ${act.projectId}/`);
      } else if (act.action === "fs_fold_all") {
        const nextSceneJson = b.set_fs_fold_all(act.projectId, true, act.workerId);
        setRenderScene(JSON.parse(nextSceneJson) as RenderScene);
        showToast(`Folded folders in ${act.projectId}/`);
      } else if (act.action === "fs_open_diff" && act.path) {
        void openFileVisualDiff(act.projectId, act.path, act.worktreePath, act.workerId);
      } else if (act.action === "fs_open_editor") {
        void openPathInEditor(act.projectId, act.path ?? "", act.editor, act.worktreePath);
      } else if (act.action === "wt_nav_up") {
        const nextSceneJson = b.step_worktree(act.projectId, -1, act.workerId);
        setRenderScene(JSON.parse(nextSceneJson) as RenderScene);
        stageProjectWorktree(
          act.projectId,
          b.staged_worktree_path(act.projectId, act.workerId) ?? undefined,
          act.workerId
        );
      } else if (act.action === "wt_nav_down") {
        const nextSceneJson = b.step_worktree(act.projectId, 1, act.workerId);
        setRenderScene(JSON.parse(nextSceneJson) as RenderScene);
        stageProjectWorktree(
          act.projectId,
          b.staged_worktree_path(act.projectId, act.workerId) ?? undefined,
          act.workerId
        );
      } else if (act.action === "wt_stage" && act.worktreePath) {
        const nextSceneJson = b.select_worktree(act.projectId, act.worktreePath, act.workerId);
        setRenderScene(JSON.parse(nextSceneJson) as RenderScene);
        stageProjectWorktree(act.projectId, act.worktreePath, act.workerId);
      } else if (act.action === "wt_checkout" && act.worktreePath) {
        void checkoutProjectWorktree(
          act.projectId,
          act.worktreePath,
          act.wtMeta?.branch ?? act.wtMeta?.label
        );
      } else if (act.action === "wt_consolidate" && act.worktreePath) {
        void consolidateProjectWorktree(
          act.projectId,
          act.worktreePath,
          act.wtMeta?.branch ?? act.wtMeta?.label
        );
      } else if (act.action === "wt_open_editor" && act.worktreePath) {
        void openPathInEditor(act.projectId, "", act.editor, act.worktreePath);
      } else if (act.action === "wt_delete_prompt" && act.wtMeta) {
        setDeleteWorktreeModal(act.wtMeta);
      }
    },
    [
      checkoutProjectWorktree,
      consolidateProjectWorktree,
      openFileVisualDiff,
      openPathInEditor,
      showToast,
      stageProjectWorktree,
    ]
  );

  const handleUpdateBuildingModel = useCallback(
    async ({
      target,
      model,
      harness,
    }: {
      target: BuildingModelTarget;
      model: string | null;
      harness?: string;
    }) => {
      setActionError(null);
      if (!connectedToRustServer) {
        setActionError("anvil-viz-server (:4177) is offline.");
        return;
      }
      try {
        if (target.kind === "builder") {
          const nextHarness = harness || target.harness || "pi";
          const res = await bridgeApi.setBuilderHarness(
            target.target_id,
            nextHarness,
            model ?? undefined
          );
          const resolvedModel = res?.properties?.preferred_model ?? model ?? "";
          showToast(
            `Updated ${target.target_id} builder → ${nextHarness} · ${resolvedModel.split("/").pop() || resolvedModel}`
          );
        } else if (target.kind === "agent_profile") {
          const list = await bridgeApi.listProjectAgents("*");
          const existing = (list?.profiles ?? []).find((p) => p.id === target.target_id);
          if (!existing) {
            throw new Error(`Agent Hall profile "${target.target_id}" not found`);
          }
          await bridgeApi.upsertProjectAgent({
            ...existing,
            harness: harness !== undefined ? (harness && harness !== "native" ? harness : null) : existing.harness ?? null,
            model: model && model.trim() ? model.trim() : null,
          });
          showToast(
            `Updated ${existing.name} → ${model && model.trim() ? model.trim() : "inherit default"}`
          );
        } else {
          const res = await bridgeApi.setBuildingModel(target.target_id, model);
          if (res?.models && typeof res.models === "object") {
            setBuildingModels(res.models);
          }
          showToast(
            `Updated ${target.label} → ${model && model.trim() ? model.trim() : `default (${res.default_model})`}`
          );
        }
      } catch (err) {
        setActionError(err instanceof Error ? err.message : String(err));
      }
    },
    [connectedToRustServer, showToast]
  );

  const changeSnapStep = (step: number) => {
    setSnapStep(step);
    const b = bridgeRef.current;
    if (b) {
      applyBundleJson(b.set_snap_step_bundle(step));
      setMacroSource(b.macro_source_preview());
    }
    showToast(`Iso grid snap pitch: ${step} cell${step === 1 ? "" : "s"}`);
  };

  const resetLayout = () => {
    const b = bridgeRef.current;
    if (b) {
      applyBundleJson(b.reset_layout_bundle());
      setMacroSource(b.macro_source_preview());
    }
    window.requestAnimationFrame(() => viewportRef.current?.fitView());
    showToast("Reset iso_graph! node coordinates");
  };

  const exportExcalidraw = () => {
    const b = bridgeRef.current;
    if (!b) return;
    const json = b.export_excalidraw_json();
    const blob = new Blob([json], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = "anvil-agents-live.excalidraw";
    a.click();
    URL.revokeObjectURL(url);
    showToast("Exported anvil-agents-live.excalidraw");
  };

  const refreshSavedRecordings = useCallback(async () => {
    if (!connectedToRustServer) return;
    try {
      const res = await bridgeApi.listRecordings();
      if (Array.isArray(res?.recordings)) {
        setSavedRecordings(res.recordings);
      }
    } catch {
      // Ignore transient poll errors
    }
  }, [connectedToRustServer]);

  const saveLiveRunToLibrary = async (customName?: string) => {
    setSavingRecording(true);
    try {
      await runServerAction(async () => {
        const res = await bridgeApi.saveCurrentRecording(
          customName?.trim() ? { name: customName.trim() } : undefined
        );
        setRecordingNameDraft("");
        await refreshSavedRecordings();
        setActiveView("time_travel");
        showToast(`Saved "${res.recording.name}" (${res.recording.event_count} events)`);
      });
    } finally {
      setSavingRecording(false);
    }
  };

  const downloadRecordingJson = async (id?: string) => {
    await runServerAction(async () => {
      const rec = id ? await bridgeApi.getRecording(id) : await bridgeApi.exportRecording();
      const blob = new Blob([JSON.stringify(rec, null, 2)], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `${rec.id || `anvil-recording-${rec.event_count}ev`}.json`;
      a.click();
      URL.revokeObjectURL(url);
      showToast(`Downloaded ${rec.id}.json (${rec.event_count} events)`);
    });
  };

  const applyRecordingToStudio = useCallback(
    (rec: RecordedSimulation, opts?: { autoPlay?: boolean; startAtEnd?: boolean }) => {
      const filtered = rec.events.filter((e) => e.type !== "burst_window_tick");
      const meta = {
        id: rec.id,
        name: rec.name,
        eventCount: filtered.length,
        durationMs: rec.duration_ms ?? 0,
        model: rec.llm_status?.model ?? "unknown",
        daemonTopology: rec.daemon_topology ?? null,
      };
      activeRecordingRef.current = meta;
      setActiveRecording(meta);
      setActionError(null);
      setExpandedBuilderStacks({});
      setStackBuilderEvents(true);
      setBurstConfig(rec.burst_config);
      lastGlobalPromptRef.current = rec.global_context_prompt;
      setGlobalPrompt(rec.global_context_prompt);
      setGlobalContext(rec.global_context ?? { projects: [] });
      setLlmStatus(rec.llm_status);
      const bridge = bridgeRef.current;
      if (bridge && typeof bridge.set_daemon_topology_bundle_json === "function") {
        try {
          bridge.set_daemon_topology_bundle_json(JSON.stringify(rec.daemon_topology ?? null));
        } catch {
          // Ignore transient bridge init timing
        }
      }
      timelineRef.current = filtered;
      setTimelineEvents(filtered);
      setEventFeed([...filtered].reverse().slice(0, 120));
      setPlaybackSpeed("medium");
      const initialCursor = opts?.startAtEnd ? filtered.length : 0;
      renderAtCursor(filtered, initialCursor, true);
      lastStepAtRef.current = 0;
      setIsPlaying(opts?.autoPlay ?? !opts?.startAtEnd);
      showToast(
        `Loaded "${rec.name}" (${filtered.length} events · ${Math.round((rec.duration_ms ?? 0) / 1000)}s)`
      );
    },
    [renderAtCursor, showToast]
  );

  const loadSavedRecordingById = useCallback(
    async (id: string, opts?: { autoPlay?: boolean; startAtEnd?: boolean }) => {
      setLoadingRecordingId(id);
      setActionError(null);
      try {
        const rec = await bridgeApi.getRecording(id);
        applyRecordingToStudio(rec, opts);
      } catch (err) {
        setActionError(err instanceof Error ? err.message : String(err));
      } finally {
        setLoadingRecordingId(null);
      }
    },
    [applyRecordingToStudio]
  );

  // Support direct link `?recording=<id>` (and optional `&step=end`) to open a saved run directly in Viz
  useEffect(() => {
    if (showcaseMode || urlRecordingLoadedRef.current || !wasmReady || !connectedToRustServer) {
      return;
    }
    const params = new URLSearchParams(window.location.search);
    const recId = params.get("recording");
    if (!recId) return;
    urlRecordingLoadedRef.current = true;
    const startAtEnd = params.get("step") === "end";
    if (activeViewRef.current !== "time_travel") replaceHistoryForViewRef.current = "time_travel";
    setActiveView("time_travel");
    void loadSavedRecordingById(recId, { autoPlay: !startAtEnd, startAtEnd });
  }, [showcaseMode, wasmReady, connectedToRustServer, loadSavedRecordingById]);

  const handleReplayRecordedScenario = async (scenario: VerificationScenario) => {
    if (!scenario.recordingUrl) return;
    setSendingPromptId(`${scenario.id}:replay`);
    setActionError(null);
    try {
      const res = await fetch(scenario.recordingUrl, { cache: "no-store" });
      if (!res.ok) {
        throw new Error(`Could not load recording (${res.status})`);
      }
      const rec = (await res.json()) as RecordedSimulation;
      applyRecordingToStudio(rec);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    }
    setSendingPromptId(null);
  };

  // Showcase: load the genuine recording, park the stepper, and hand the clock to the director.
  useEffect(() => {
    if (!showcaseMode || !wasmReady) return;
    let cancelled = false;
    (async () => {
      try {
        const res = await fetch(showcaseBoard.recordingUrl, { cache: "no-store" });
        if (!res.ok) throw new Error(`Could not load showcase recording (${res.status})`);
        const rec = (await res.json()) as RecordedSimulation;
        if (cancelled) return;
        applyRecordingToStudio(rec);
        setIsPlaying(false);
        setPlaybackSpeed("step");
        setPromptsOpen(false);
        setStudioOpen(true);
        setTab("chat");
        setShowcaseReady(true);
      } catch (err) {
        setActionError(err instanceof Error ? err.message : String(err));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [showcaseMode, wasmReady, applyRecordingToStudio, showcaseBoard]);

  const showcaseHost = useMemo(
    () =>
      createStudioHost({
        viewport: () => viewportRef.current,
        spec: showcaseBoard.spec,
        conveyorTiming: showcaseBoard.conveyor,
        events: () => timelineRef.current,
        eventCount: () => timelineRef.current.length,
        eventText: (index) => {
          const content = timelineRef.current[index]?.content;
          return typeof content === "string" ? content : "";
        },
        seek: (cursor) => renderAtCursor(timelineRef.current, cursor),
        setComposer: (text) => setMsgInput(text),
        openDiff: (projectId, path) => void openFileVisualDiff(projectId, path),
        closeDiff: () => setDiffModal(null),
      }),
    [renderAtCursor, openFileVisualDiff, showcaseBoard]
  );
  const showcaseStore = useIsoMotion({
    spec: showcaseBoard.spec,
    host: showcaseHost,
    enabled: showcaseMode,
    ready: showcaseReady,
    autoplay: showcaseAutoplay,
    speed: showcaseSpeed,
  });

  const exitRecordingReplay = useCallback(async () => {
    activeRecordingRef.current = null;
    setActiveRecording(null);
    if (!connectedToRustServer) return;
    try {
      const snap = await bridgeApi.getStateSnapshot();
      const filtered = snap.events.filter((e) => e.type !== "burst_window_tick");
      timelineRef.current = filtered;
      setTimelineEvents(filtered);
      setBurstConfig(snap.burst_config);
      lastGlobalPromptRef.current = snap.global_context_prompt;
      setGlobalPrompt(snap.global_context_prompt);
      setGlobalContext(snap.global_context ?? { projects: [] });
      setLlmStatus(snap.llm_status);
      if (snap.runtime_mode) setRuntimeMode(snap.runtime_mode);
      if (Array.isArray(snap.workspace_sync_conflicts)) {
        setWorkspaceSyncConflicts(snap.workspace_sync_conflicts);
      }
      if (Array.isArray(snap.chat_processing_failures)) {
        setChatProcessingFailures(snap.chat_processing_failures);
      }
      setEventFeed([...filtered].reverse().slice(0, 120));
      lastStepAtRef.current = Date.now();
      renderAtCursor(filtered, filtered.length, true);
      showToast("Returned to live :4177 stream");
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    }
  }, [connectedToRustServer, renderAtCursor, showToast]);

  const handleAdoptRepoViaBelt = useCallback(
    async (opts: { path: string; alias?: string; initialTask?: string }) => {
      if (activeRecordingRef.current) {
        await exitRecordingReplay();
      }
      const aliasPart = opts.alias ? ` as project \`${opts.alias}\`` : "";
      const taskPart = opts.initialTask
        ? `, and queue a task: ${opts.initialTask}`
        : " (read-only adoption, no tasks yet)";
      const prompt = `Adopt my existing local repo at \`${opts.path}\`${aliasPart}${taskPart}.`;
      await bridgeApi.sendMessage(prompt);
      await bridgeApi.flushBurst();
      showToast(`Sent "${opts.path}" onto Burst Belt for adoption`);
    },
    [exitRecordingReplay, showToast]
  );

  // Poll live backend simulation status whenever connected & running (or once on connect)
  const prevSimRunningRef = useRef(false);
  useEffect(() => {
    if (!connectedToRustServer) return;
    let disposed = false;
    const fetchStatus = async () => {
      try {
        const st = await bridgeApi.getSimulationStatus();
        if (!disposed) {
          setSimStatus(st);
          if (prevSimRunningRef.current && !st.running) {
            void bridgeApi
              .listRecordings()
              .then((r) => {
                if (!disposed && Array.isArray(r.recordings)) {
                  setSavedRecordings(r.recordings);
                }
              })
              .catch(() => {});
          }
          prevSimRunningRef.current = st.running;
        }
      } catch {
        // ignore transient poll errors
      }
    };
    void fetchStatus();
    const timer = window.setInterval(() => {
      if (simStatus?.running) {
        void fetchStatus();
      }
    }, 1500);
    return () => {
      disposed = true;
      window.clearInterval(timer);
    };
  }, [connectedToRustServer, simStatus?.running]);

  const handleStopLiveSim = async () => {
    await runServerAction(async () => {
      const res = await bridgeApi.stopSimulation();
      setSimStatus(res.simulation);
      showToast("Stopped live simulation");
    });
  };

  const handleExitSimulationIsolation = async (deleteSimProfile = false) => {
    await runServerAction(async () => {
      const res = await bridgeApi.exitSimulationIsolation(deleteSimProfile);
      setRuntimeMode(res.runtime_mode);
      showToast("Returned to live production profile");
    });
  };

  const handleReconcileCluster = async (strategy: ReconciliationStrategy) => {
    if (activeRecordingRef.current) {
      setActionError("Replay mode is read-only — exit recorded playback before reconciling cluster.");
      return;
    }
    setReconcilingCluster(true);
    setActionError(null);
    try {
      await bridgeApi.reconcileCluster(strategy);
      const cl = await bridgeApi.getDaemonCluster();
      setDaemonCluster(cl.cluster ?? null);
      showToast(`Cluster reconciled (${strategy.replace(/_/g, " ")})`);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setActionError(msg);
      showToast(`Reconcile failed: ${msg}`);
    } finally {
      setReconcilingCluster(false);
    }
  };

  const handleRetryFailedMessage = async (failure: ChatProcessingFailureDto) => {
    if (activeRecordingRef.current) {
      setActionError("Replay mode is read-only — exit recorded playback to retry.");
      return;
    }
    setRetryingMessageId(failure.message_id);
    setActionError(null);
    try {
      await bridgeApi.retryMessageProcessing(failure.message_id, failure.destination);
      showToast("Retrying message processing without duplicating history…");
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setActionError(msg);
      showToast(`Retry failed: ${msg}`);
    } finally {
      setRetryingMessageId(null);
    }
  };

  const runServerAction = async (
    fn: () => Promise<unknown>,
    opts?: { allowDuringReplay?: boolean }
  ) => {
    setActionError(null);
    if (!opts?.allowDuringReplay && activeRecordingRef.current) {
      const msg = "Replay mode is read-only — exit recorded playback to modify live state.";
      setActionError(msg);
      showToast(msg);
      return;
    }
    if (!connectedToRustServer) {
      setActionError(
        "anvil-viz-server (:4177) is offline — start it with `cargo run -p anvil-viz-server`."
      );
      return;
    }
    try {
      return await fn();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setActionError(msg);
      showToast(`Error: ${msg}`);
      return undefined;
    }
  };

  const handleSendMessage = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const content = msgInput.trim();
    if (!content) return;
    if (activeRecordingRef.current) {
      const msg = "Replay mode is read-only — click 'Back to Live :4177' to send live messages.";
      setActionError(msg);
      showToast(msg);
      return;
    }
    const idempotencyKey =
      typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
        ? `studio-${crypto.randomUUID()}`
        : `studio-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    const activeReply = chatReplyTarget;
    chatStickToBottomRef.current = true;
    detachedChatStickToBottomRef.current = true;
    const sent = await runServerAction(async () => {
      await bridgeApi.sendMessage(
        content,
        "user",
        "studio",
        undefined,
        selectedTargetWorker,
        activeChatDestination,
        idempotencyKey,
        activeReply
      );
      return true;
    });
    if (sent) {
      setMsgInput("");
      if (activeReply) setChatReplyTarget(null);
      bridgeApi
        .listChats(50)
        .then((res) => {
          if (Array.isArray(res?.chats)) setChatStacks(res.chats);
        })
        .catch(() => {});
    }
  };

  const handleSendQuickReply = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const content = quickReplyInput.trim();
    if (!content) return;
    if (activeRecordingRef.current) {
      const msg = "Replay mode is read-only — exit recorded playback to send replies.";
      setActionError(msg);
      showToast(msg);
      return;
    }
    const idempotencyKey =
      typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
        ? `studio-qr-${crypto.randomUUID()}`
        : `studio-qr-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    chatStickToBottomRef.current = true;
    detachedChatStickToBottomRef.current = true;
    const sent = await runServerAction(async () => {
      await bridgeApi.sendMessage(
        content,
        "user",
        "studio",
        undefined,
        selectedTargetWorker,
        activeChatDestination,
        idempotencyKey
      );
      await bridgeApi.flushBurst();
      return true;
    });
    if (sent) {
      setQuickReplyInput("");
      setFloatingReply(null);
    }
  };

  const availableChatStacks = useMemo(() => {
    const byDest = new Map<
      string,
      { destination: string; title: string; messageCount: number; lastPreview: string }
    >();
    byDest.set("local_chat", {
      destination: "local_chat",
      title: "Main Chat",
      messageCount: 0,
      lastPreview: "",
    });
    for (const s of chatStacks) {
      byDest.set(s.destination, {
        destination: s.destination,
        title: formatChatStackLabel(s.destination, s.title),
        messageCount: s.message_count,
        lastPreview: s.last_preview ?? "",
      });
    }
    const liveCounts = new Map<string, number>();
    for (const m of chatMessages) {
      const d = m.destination || "local_chat";
      liveCounts.set(d, (liveCounts.get(d) ?? 0) + 1);
      if (!byDest.has(d)) {
        byDest.set(d, {
          destination: d,
          title: formatChatStackLabel(d),
          messageCount: 0,
          lastPreview: m.content.slice(0, 80),
        });
      }
    }
    if (!byDest.has(activeChatDestination)) {
      byDest.set(activeChatDestination, {
        destination: activeChatDestination,
        title: formatChatStackLabel(activeChatDestination),
        messageCount: 0,
        lastPreview: "",
      });
    }
    const list = Array.from(byDest.values()).map((entry) => ({
      ...entry,
      messageCount: Math.max(entry.messageCount, liveCounts.get(entry.destination) ?? 0),
    }));
    list.sort((a, b) => {
      if (a.destination === activeChatDestination) return -1;
      if (b.destination === activeChatDestination) return 1;
      if (a.destination === "local_chat") return -1;
      if (b.destination === "local_chat") return 1;
      return b.destination.localeCompare(a.destination);
    });
    return list;
  }, [chatStacks, chatMessages, activeChatDestination]);

  const visibleChatMessages = useMemo(
    () => chatMessages.filter((m) => (m.destination || "local_chat") === activeChatDestination),
    [chatMessages, activeChatDestination]
  );
  visibleChatMessagesRef.current = visibleChatMessages;

  const chatWindow = useMemo(
    () => sliceLatestAscending(visibleChatMessages, chatMessageLimit, CHAT_MESSAGE_PAGE_STEP),
    [visibleChatMessages, chatMessageLimit]
  );

  const handleCreateNewChat = async () => {
    if (creatingChat) return;
    if (activeRecordingRef.current) {
      await exitRecordingReplay();
    }
    setCreatingChat(true);
    await runServerAction(async () => {
      const res = await bridgeApi.createChat();
      const created = res.chat;
      setChatStacks((prev) => [
        created,
        ...prev.filter((c) => c.destination !== created.destination),
      ]);
      setActiveChatDestination(created.destination);
      setArchiveSearchOpen(false);
      setStudioOpen(true);
      setTab("chat");
      showToast(
        `Started ${formatChatStackLabel(created.destination, created.title)} (past chats remain searchable via chat-archive)`
      );
    });
    setCreatingChat(false);
  };

  const handleSearchChatArchive = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const q = archiveSearchQuery.trim();
    if (!q) {
      setArchiveSearchHits([]);
      setArchiveSearchSubmitted(null);
      return;
    }
    setArchiveSearchLoading(true);
    await runServerAction(async () => {
      const res = await bridgeApi.searchChatArchive(q, { limit: 15 });
      setArchiveSearchHits(Array.isArray(res.hits) ? res.hits : []);
      setArchiveSearchSubmitted(q);
    });
    setArchiveSearchLoading(false);
  };

  const handleSeedFixtureWorkspace = async () => {
    if (activeRecordingRef.current) {
      activeRecordingRef.current = null;
      setActiveRecording(null);
    }
    setSeedingAction("seed");
    await runServerAction(async () => {
      await bridgeApi.seedWorkspace();
      showToast("Seeded 3 empty fixture projects: hazy-trade, hazy-chat, scout");
    });
    setSeedingAction(null);
  };

  const activeProfileId = profilesCatalog?.active_profile_id ?? "main";
  const activeProfileName = profilesCatalog?.active_profile_name ?? "Main";
  const activeProfileIsMain = activeProfileId === "main";
  const savedSnapshotsCount = profilesCatalog?.snapshots.length ?? 0;

  const handleResetCleanSlate = async () => {
    if (
      activeProfileIsMain &&
      (globalContext.projects.length > 0 || chatMessages.length > 0) &&
      !window.confirm(
        `You are currently on your Main building profile ("${activeProfileName}").\n\nResetting to Clean Slate will clear Main's current Anvil runtime state (git repo files on disk are NOT touched).\n\nTip: Cancel to take a Snapshot or switch to a Debug Profile first. Reset "${activeProfileName}" anyway?`
      )
    ) {
      return;
    }
    if (activeRecordingRef.current) {
      activeRecordingRef.current = null;
      setActiveRecording(null);
    }
    setSeedingAction("reset");
    await runServerAction(async () => {
      await bridgeApi.reset();
      showToast(`Cleared "${activeProfileName}" back to clean slate (0 projects, 0 history)`);
    });
    setSeedingAction(null);
  };

  const handleQuickSnapshotActive = async () => {
    setSeedingAction("snapshot");
    await runServerAction(async () => {
      const res = await bridgeApi.captureSnapshot({});
      const latest = await bridgeApi.listProfiles();
      setProfilesCatalog(latest.catalog);
      showToast(`Captured snapshot "${res.snapshot.name}"`);
    });
    setSeedingAction(null);
  };

  const handleUseFixtureProfile = async () => {
    if (activeRecordingRef.current) {
      activeRecordingRef.current = null;
      setActiveRecording(null);
    }
    setSeedingAction("fixture_profile");
    await runServerAction(async () => {
      const existing = profilesCatalog?.profiles.find(
        (p) => !p.is_default && (p.tags.includes("fixtures") || p.id.startsWith("3-project-fixtures"))
      );
      if (existing) {
        const res = await bridgeApi.switchProfile(existing.id);
        setProfilesCatalog(res.catalog);
        showToast(`Switched to fixture profile "${existing.name}" (Main preserved)`);
      } else {
        const res = await bridgeApi.createProfile({
          name: "3-Project Fixtures",
          description: "Seeded fixture profile (hazy-trade, hazy-chat, scout) for scenario testing",
          tags: ["fixtures", "scenarios"],
          seed_mode: "seeded_fixtures",
          switch_immediately: true,
        });
        setProfilesCatalog(res.catalog);
        showToast('Created & switched to "3-Project Fixtures" profile (Main preserved)');
      }
    });
    setSeedingAction(null);
  };

  const handleCreateCleanDebugProfile = async () => {
    if (activeRecordingRef.current) {
      activeRecordingRef.current = null;
      setActiveRecording(null);
    }
    setSeedingAction("clean_profile");
    await runServerAction(async () => {
      const res = await bridgeApi.createProfile({
        name: "Debug Clean Slate",
        description: "Isolated clean-slate debug profile",
        tags: ["debug"],
        seed_mode: "blank",
        switch_immediately: true,
      });
      setProfilesCatalog(res.catalog);
      showToast('Created & switched to "Debug Clean Slate" profile (Main preserved)');
    });
    setSeedingAction(null);
  };

  const handleRunScenario = async (scenario: VerificationScenario, resetFirst = false) => {
    if (activeRecordingRef.current) {
      activeRecordingRef.current = null;
      setActiveRecording(null);
    }
    setSendingPromptId(scenario.id);
    await runServerAction(async () => {
      if (resetFirst && !scenario.isServerLiveSim) {
        await bridgeApi.reset();
        await new Promise((r) => window.setTimeout(r, 120));
      }
      await scenario.run();
      if (scenario.isServerLiveSim) {
        const st = await bridgeApi.getSimulationStatus();
        setSimStatus(st);
        setPlaybackSpeed("live");
        setIsPlaying(true);
        showToast(`Started live simulation: ${scenario.label}`);
      } else {
        showToast(
          playbackSpeed === "step"
            ? `Triggered "${scenario.label}" — step forward with → or ▶`
            : `Running "${scenario.label}" at ${SPEED_OPTIONS.find((s) => s.id === playbackSpeed)?.label ?? "1×"}`
        );
      }
    });
    setSendingPromptId(null);
  };

  const toggleAcceptScenario = (id: string) => {
    setAcceptedScenarios((prev) => {
      const next = { ...prev, [id]: !prev[id] };
      try {
        window.localStorage.setItem("anvil_accepted_scenarios_v1", JSON.stringify(next));
      } catch {
        // ignore storage errors
      }
      return next;
    });
  };

  const activeScenario = VERIFICATION_SCENARIOS[scenarioIdx] ?? VERIFICATION_SCENARIOS[0];
  const acceptedCount = VERIFICATION_SCENARIOS.filter((s) => acceptedScenarios[s.id]).length;
  const trackedProjectIdSet = useMemo(
    () => new Set(globalContext.projects.map((p) => p.project.id)),
    [globalContext.projects]
  );
  const seededPresentCount = SEEDED_FIXTURE_PROJECTS.filter((id) =>
    trackedProjectIdSet.has(id)
  ).length;
  const allSeededPresent = seededPresentCount === SEEDED_FIXTURE_PROJECTS.length;
  const isCleanSlate = globalContext.projects.length === 0 && timelineEvents.length === 0;
  const bufferedAhead = Math.max(0, timelineEvents.length - timelineCursor);
  const displayCursor = useMemo(() => {
    if (timelineCursor <= 0) return 0;
    for (let i = 0; i < displayTimeline.length; i++) {
      if (timelineCursor <= displayTimeline[i].endStep) {
        return i + 1;
      }
    }
    return displayTimeline.length;
  }, [displayTimeline, timelineCursor]);
  const currentDisplayItem =
    displayCursor > 0 ? displayTimeline[displayCursor - 1] ?? null : null;
  const currentStepInfo = currentDisplayItem
    ? {
        badge: currentDisplayItem.badge,
        detail: currentDisplayItem.detail,
        color: currentDisplayItem.color,
      }
    : null;
  const collapsedBuilderEventCount = Math.max(0, timelineEvents.length - displayTimeline.length);
  const sampledTicks = useMemo(() => {
    const MAX_TICKS = 140;
    if (displayTimeline.length <= MAX_TICKS) {
      return displayTimeline.map((item, idx) => ({ item, displayIdx: idx + 1 }));
    }
    const stride = displayTimeline.length / MAX_TICKS;
    const out: { item: TimelineDisplayItem; displayIdx: number }[] = [];
    for (let k = 0; k < MAX_TICKS; k++) {
      const idx = Math.min(displayTimeline.length - 1, Math.floor(k * stride));
      out.push({ item: displayTimeline[idx], displayIdx: idx + 1 });
    }
    return out;
  }, [displayTimeline]);

  const handleUpdateBurstConfig = async () => {
    await runServerAction(() => bridgeApi.updateBurstConfig(burstConfig));
    showToast(
      `BurstConfig: quiet=${burstConfig.quiet_window_ms}ms, max=${burstConfig.max_window_ms}ms, cap=${burstConfig.max_messages}, chk=${burstConfig.checkpoint_interval_secs ?? 90}s`
    );
  };

  const handleResetAll = async () => {
    if (activeRecordingRef.current) {
      const msg = "Replay mode is read-only — exit recorded playback before resetting live state.";
      setActionError(msg);
      showToast(msg);
      return;
    }
    const modeLabel =
      runtimeMode.kind === "simulation"
        ? `isolated simulation profile (${runtimeMode.simulation_name})`
        : `LIVE profile (${activeProfileName})`;
    if (
      !window.confirm(
        `Reset all conversation and project state on ${modeLabel}?\n\nAn automatic pre-reset recovery snapshot will be captured first so you can restore it anytime from Profiles & Snapshots.`
      )
    ) {
      return;
    }
    await runServerAction(async () => {
      const res = await bridgeApi.reset();
      if (res?.recovery_snapshot_id) {
        showToast(
          `State reset — recovery snapshot saved (${res.recovery_snapshot_id})`
        );
      } else {
        showToast("State reset cleanly");
      }
    });
  };

  const updateRule = (updated: BehaviorRule) => {
    const b = bridgeRef.current;
    if (!b) return;
    applyBundleJson(b.update_rule_bundle_json(JSON.stringify(updated)));
    setRules(JSON.parse(b.rules_json()) as BehaviorRule[]);
    setMacroSource(b.macro_source_preview());
  };

  const resetRules = () => {
    const b = bridgeRef.current;
    if (!b) return;
    applyBundleJson(b.reset_rules_bundle());
    setRules(JSON.parse(b.rules_json()) as BehaviorRule[]);
    setMacroSource(b.macro_source_preview());
    showToast("Restored default Rust iso_behaviors! rules");
  };

  const groupedParts = useMemo(() => {
    const map = new Map<string, PartCatalogEntry[]>();
    for (const p of parts) {
      const list = map.get(p.category) ?? [];
      list.push(p);
      map.set(p.category, list);
    }
    return Array.from(map.entries());
  }, [parts]);

  const routes: RouteDecisionViz[] = useMemo(
    () => renderScene?.routes ?? [],
    [renderScene]
  );

  // Spotlight strictly the chronologically active route for the current timeline step.
  // When the current step has no active arc (e.g. pi running bash/write), past arcs dim cleanly to gray trails!
  useEffect(() => {
    const activeId = renderScene?.active_route_id ?? null;
    if (activeId !== lastSeenRouteIdRef.current) {
      lastSeenRouteIdRef.current = activeId;
      setSelectedRouteId(activeId);
      if (activeId) {
        setReplayNonce((n) => n + 1);
      }
    }
  }, [renderScene?.active_route_id]);

  const selectedRouteIndex = useMemo(() => {
    if (routes.length === 0 || !selectedRouteId) return -1;
    return routes.findIndex((r) => r.id === selectedRouteId);
  }, [routes, selectedRouteId]);

  const selectedRoute: RouteDecisionViz | null =
    selectedRouteIndex >= 0 ? routes[selectedRouteIndex] : null;

  const selectedWorkLive = useMemo(() => {
    if (!selectedRoute?.project_id || !selectedRoute.work_id) return null;
    const snap = globalContext.projects.find((p) => p.project.id === selectedRoute.project_id);
    if (!snap) return null;
    if (snap.stack.active?.id === selectedRoute.work_id) {
      return { status: "active" as const, item: snap.stack.active };
    }
    const q = snap.stack.queued.find((w) => w.id === selectedRoute.work_id);
    if (q) return { status: "queued" as const, item: q };
    const t = snap.stack.recent_terminal.find((w) => w.id === selectedRoute.work_id);
    if (t) return { status: t.status, item: t };
    return null;
  }, [selectedRoute, globalContext]);

  const alternateProjects = useMemo(() => {
    if (!selectedRoute?.project_id) return [];
    return globalContext.projects
      .map((p) => p.project)
      .filter((p) => p.id !== selectedRoute.project_id);
  }, [selectedRoute, globalContext]);

  useEffect(() => {
    if (alternateProjects.length > 0) {
      setRerouteTarget((prev) =>
        alternateProjects.some((p) => p.id === prev) ? prev : alternateProjects[0].id
      );
    } else {
      setRerouteTarget("");
    }
  }, [alternateProjects]);

  const handleSelectRoute = useCallback((routeId: string | null) => {
    setSelectedRouteId(routeId);
    if (routeId) {
      setRouteDockOpen(true);
      setReplayNonce((n) => n + 1);
    }
  }, []);

  const activeTimer = telemetry?.active_timer ?? null;
  const quietPct = activeTimer
    ? Math.max(
        0,
        Math.min(
          100,
          (activeTimer.quiet_remaining_ms / Math.max(1, activeTimer.quiet_window_ms)) * 100
        )
      )
    : 0;

  const llmInflight = telemetry?.categorizer_inflight ?? false;
  const responderLane = telemetry?.responder_inflight_lane ?? null;
  const responderProject = telemetry?.responder_inflight_project ?? null;
  const outboundPending = telemetry?.outbound_pending_count ?? 0;
  const outboundComposerBusy = telemetry?.outbound_composer_inflight ?? false;
  const activeCallModel = telemetry?.active_llm_model ?? null;
  const anyAiBusy = llmInflight || responderLane !== null || outboundComposerBusy;
  const lastCat = telemetry?.last_categorizer ?? null;

  const totalOpenTodos = useMemo(() => {
    return globalContext.projects.reduce(
      (sum, p) => sum + (p.stack.active ? 1 : 0) + p.stack.queued.length,
      0
    );
  }, [globalContext]);

  const builderEventCountAtCursor = useMemo(() => {
    let count = 0;
    const limit = Math.min(timelineCursor, timelineEvents.length);
    for (let i = 0; i < limit; i++) {
      const t = timelineEvents[i].type;
      if (
        t === "feeder_dispatched" ||
        t === "builder_thread_updated" ||
        t === "builder_tool_activity" ||
        t === "builder_checkpoint_received" ||
        t === "project_properties_updated" ||
        t === "lease_updated" ||
        t === "specialist_agent_updated" ||
        t === "project_signal_emitted" ||
        t === "agent_profile_changed" ||
        t === "scheduled_task_changed" ||
        t === "scheduler_pinged_agent" ||
        t === "pm_inbox_updated" ||
        t === "read_only_pm_consult_updated"
      ) {
        count++;
      }
    }
    return count;
  }, [timelineEvents, timelineCursor]);

  const formatLaneTag = (
    m: Pick<ChatMessageItem, "lane" | "project_id" | "delivery_mode" | "composed_count" | "model">
  ) => {
    if (m.delivery_mode === "composed") {
      const mod = m.model ? ` · ${m.model}` : "";
      if (m.composed_count && m.composed_count >= 2) {
        return `bus · ${m.composed_count}→1${mod}`;
      }
      if (m.lane === "unsure") return `? clarify · composed${mod}`;
      if (m.lane === "general") return `Q general · composed${mod}`;
      if (m.lane === "system_ops") return `OPS system · composed${mod}`;
      if (m.project_id) return `${m.project_id} · composed${mod}`;
      return `bus · composed${mod}`;
    }
    if (m.delivery_mode === "timeout_fallback") {
      return m.project_id ? `${m.project_id} · timeout fallback` : "bus · timeout fallback";
    }
    if (m.delivery_mode === "composer_fallback" || m.delivery_mode === "fallback_originals") {
      return m.project_id ? `${m.project_id} · verified fallback` : "bus · verified fallback";
    }
    if (m.lane === "unsure") return "? clarify";
    if (m.lane === "general") return "Q general";
    if (m.lane === "system_ops") return "OPS system";
    if (m.lane === "new_project") return m.project_id ? `new · ${m.project_id}` : "new project";
    if (m.project_id) return m.project_id;
    return m.lane ?? "bus";
  };

  const handleRunQueueReceiptsDemo = useCallback(async () => {
    if (runningReceiptDemo) return;
    setActionError(null);
    setRunningReceiptDemo(true);
    setPromptsOpen(false);
    try {
      const res = await bridgeApi.runQueueReceiptsDemo();
      showToast(`Queue Receipts demo finished (${res.delivered_count} real Output Bus turns)`);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setRunningReceiptDemo(false);
    }
  }, [runningReceiptDemo, showToast]);

  const toggleLiveIsoMode = useCallback(() => {
    setLiveIsoMode((prev) => {
      const next = !prev;
      setDockSheetOpen(false);
      if (next) {
        setPlaybackSpeed("live");
        setIsPlaying(true);
        if (activeRecordingRef.current) {
          void exitRecordingReplay();
        } else {
          renderAtCursor(timelineRef.current, timelineRef.current.length, true);
        }
        try {
          window.history.replaceState(null, "", "/live");
        } catch {
          // ignore history errors in sandboxed iframes
        }
      } else {
        try {
          window.history.replaceState(null, "", "/");
        } catch {
          // ignore history errors
        }
      }
      return next;
    });
  }, [exitRecordingReplay, renderAtCursor]);

  const isMacPlatform = useMemo(() => {
    if (typeof navigator === "undefined") return false;
    return /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent);
  }, []);
  const commandShortcutLabel = isMacPlatform ? "⌘K" : "Ctrl+K";

  const openClusterDoctor = useCallback(() => {
    setDoctorModalOpen(true);
    void loadClusterDoctor();
  }, [loadClusterDoctor]);

  /** Opens the Execution Dock on a project's details, pinned above the other Builders. */
  const inspectProject = useCallback(
    (projectId: string) => {
      setInspectedProjectId(projectId);
      setPiSelectedProject(projectId);
      setRevealBuilderProjectId(projectId);
      setActiveView("factory");
      if (detachedPanels.builder.open) focusFloatingPanel("builder");
      setStudioOpen(true);
      setTab("builder");
      setBuilderRefreshNonce((n) => n + 1);
    },
    [detachedPanels.builder.open, focusFloatingPanel]
  );

  /** Split Factory: picks a project in the canvas pane and leaves the view beside it alone. */
  const selectProjectInSplitFactory = useCallback(
    (projectId: string, nodeId: string) => {
      setInspectedProjectId(projectId);
      setPiSelectedProject(projectId);
      if (hiddenProjectsRef.current.includes(projectId)) toggleProjectHidden(projectId);
      if (detachedPanels.builder.open) {
        focusFloatingPanel("builder");
        setRevealBuilderProjectId(projectId);
      }
      window.requestAnimationFrame(() => viewportRef.current?.focusNode(nodeId));
    },
    [detachedPanels.builder.open, focusFloatingPanel, toggleProjectHidden]
  );

  const inboxProjects = useMemo(
    () => globalContext.projects.map(({ project }) => ({ id: project.id, name: project.name })),
    [globalContext.projects]
  );

  const commandPaletteItems = useMemo<CommandPaletteItem[]>(() => {
    const openStudioTab = (
      targetTab: StudioTab | "contexts" | "schedules" | "goals" | "recordings"
    ) => {
      if (targetTab === "contexts") {
        setActiveView("context");
        setContextsRefreshNonce((n) => n + 1);
        return;
      }
      if (targetTab === "schedules") {
        setActiveView("automation");
        setAutomationSubTab("schedules");
        setSchedulesRefreshNonce((n) => n + 1);
        return;
      }
      if (targetTab === "goals") {
        setActiveView("automation");
        setAutomationSubTab("goals");
        setGoalsRefreshNonce((n) => n + 1);
        return;
      }
      if (targetTab === "recordings") {
        setActiveView("time_travel");
        void refreshSavedRecordings();
        return;
      }
      setActiveView("factory");
      setStudioOpen(true);
      setTab(targetTab);
    };

    const navItems: CommandPaletteItem[] = [
      {
        id: "nav:agent-cockpit",
        group: "Navigation",
        label: "Agent Game Menu (Forge Deck)",
        subtitle: "Inspect unit loadout, live context, hot-configurable prompts, privileges & Switchboard",
        badge: "DECK",
        keywords: ["agent", "game menu", "cockpit", "prompts", "context", "privileges", "router", "agent hall"],
        onSelect: () => openAgentCockpit(null, "loadout", false),
      },
      {
        id: "nav:agent-hall",
        group: "Navigation",
        label: "Open Agent Hall",
        subtitle: "Shared built-in and custom personas (Human Triers, producers, specialists) in Forge Deck",
        badge: "HALL",
        keywords: ["agent hall", "hall", "forge deck", "personas", "profiles", "specialist", "human trier"],
        onSelect: openAgentHallDeck,
      },
      {
        id: "nav:efficiency-architect",
        group: "Navigation",
        label: "Summon Efficiency Architect",
        subtitle: "Performance, prompt alignment & self-improvement architect backed by anvil-agents",
        badge: "EFF",
        keywords: ["efficiency", "architect", "performance", "cache", "bloat", "self improve"],
        onSelect: () => openAgentCockpit("efficiency_architect", "telemetry", false),
      },
      {
        id: "nav:forge-entity",
        group: "Navigation",
        label: "Forge New Agent Entity",
        subtitle: "Create a custom reusable specialist, QA trier, or producer entity live",
        badge: "+NEW",
        keywords: ["forge", "create", "new agent", "custom entity", "specialist"],
        onSelect: () => openAgentCockpit(null, "loadout", true),
      },
      {
        id: "nav:chat",
        group: "Navigation",
        label: "Chat",
        subtitle: "Open live Chat window and active chat stacks",
        badge: `${chatMessages.length}`,
        keywords: ["tab", "messages", "conversation", "prompt"],
        onSelect: () => openChatWindow(),
      },
      {
        id: "nav:ops",
        group: "Navigation",
        label: "Ops",
        subtitle: "Inspect live Ops code execution streams",
        badge: `${opsRuns.length}`,
        keywords: ["tab", "code", "stream", "execution", "shell"],
        onSelect: () => openStudioTab("ops"),
      },
      {
        id: "nav:stacks",
        group: "Navigation",
        label: "Stacks",
        subtitle: "View project todo stacks and queued work items",
        badge: `${totalOpenTodos} open`,
        keywords: ["tab", "todos", "queue", "work", "backlog"],
        onSelect: () => openStudioTab("stacks"),
      },
      {
        id: "nav:builders",
        group: "Navigation",
        label: "Builders",
        subtitle: "Inspect coding builders, leases, and workspaces",
        badge: `${builderEventCountAtCursor}`,
        keywords: ["tab", "agents", "pi", "codex", "claude", "worktree"],
        onSelect: () => openStudioTab("builder"),
      },
      {
        id: "nav:contexts",
        group: "Navigation",
        label: "Contexts",
        subtitle: "Manage composable contexts, guardrails, and laws",
        badge: composableContextsCount > 0 ? `${composableContextsCount}` : undefined,
        keywords: ["tab", "guardrails", "laws", "sop", "skills"],
        onSelect: () => {
          setContextViewMode("manage");
          openStudioTab("contexts");
        },
      },
      {
        id: "nav:product-spec",
        group: "Navigation",
        label: "Product Spec",
        subtitle: "Read, create, or amend docs/PRODUCT_SPEC.md",
        keywords: ["spec", "amendment", "conflict", "requirements", "product"],
        onSelect: () => openProductSpec(),
      },
      {
        id: "nav:schedules",
        group: "Navigation",
        label: "Schedules",
        subtitle: "Manage scheduled tasks and recurring runs",
        badge: armedSchedulesCount > 0 ? `${armedSchedulesCount} armed` : undefined,
        keywords: ["tab", "cron", "timers", "recurring", "scheduler"],
        onSelect: () => openStudioTab("schedules"),
      },
      {
        id: "nav:goals",
        group: "Navigation",
        label: "Goals",
        subtitle: "Open Goal Director overview, goals, and dispatches",
        badge:
          pendingGoalVetosCount > 0
            ? `⏱ ${pendingGoalVetosCount}`
            : activeGoalsCount > 0
              ? `${activeGoalsCount} active`
              : undefined,
        keywords: ["tab", "director", "autonomy", "dispatches", "veto"],
        onSelect: () => openStudioTab("goals"),
      },
      {
        id: "nav:rules",
        group: "Navigation",
        label: "Rules",
        subtitle: "Inspect isometric behavior rules and event bindings",
        badge: `${rules.length}`,
        keywords: ["tab", "behaviors", "triggers", "mapping"],
        onSelect: () => openStudioTab("behaviors"),
      },
      {
        id: "nav:events",
        group: "Navigation",
        label: "Events",
        subtitle: "Browse the live timeline event stream",
        badge: `${timelineEvents.length}`,
        keywords: ["tab", "timeline", "log", "trace"],
        onSelect: () => openStudioTab("events"),
      },
      {
        id: "nav:recordings",
        group: "Navigation",
        label: "Recordings",
        subtitle: "Browse and replay saved simulation recordings",
        badge: `${savedRecordings.length}`,
        keywords: ["tab", "recs", "replay", "snapshots", "library"],
        onSelect: () => openStudioTab("recordings"),
      },
    ];

    const projectItems: CommandPaletteItem[] = globalContext.projects.map(({ project, stack }) => {
      const openCount = (stack.active ? 1 : 0) + stack.queued.length;
      const harness = project.properties?.preferred_harness ?? project.default_agent;
      return {
        id: `project:${project.id}`,
        group: "Projects",
        label: `Inspect ${project.name}`,
        subtitle: [
          project.id,
          harness ? `harness:${harness}` : null,
          project.summary ? truncatePreview(project.summary, 72) : null,
        ]
          .filter(Boolean)
          .join(" · "),
        badge: openCount > 0 ? `${openCount} open` : "idle",
        keywords: [
          "project",
          "inspect",
          project.id,
          project.name,
          ...(project.aliases ?? []),
          project.summary ?? "",
        ],
        onSelect: () => inspectProject(project.id),
      };
    });

    const profileItems: CommandPaletteItem[] = [
      ...(profilesCatalog?.profiles ?? []).map((profile) => {
        const isCurrent = profile.id === activeProfileId;
        return {
          id: `profile:switch:${profile.id}`,
          group: "Profiles" as const,
          label: `Switch Profile: ${profile.name}`,
          subtitle: `${profile.description || profile.id} · ${profile.summary.project_count} proj · ${profile.summary.open_work_item_count} open`,
          badge: isCurrent ? "Active" : profile.is_default ? "Default" : undefined,
          keywords: ["profile", "switch", profile.id, profile.name, ...(profile.tags ?? [])],
          disabled: !connectedToRustServer && !isCurrent,
          onSelect: () => {
            if (isCurrent) {
              setProfilesModalOpen(true);
              return;
            }
            if (activeRecordingRef.current) {
              activeRecordingRef.current = null;
              setActiveRecording(null);
            }
            void runServerAction(async () => {
              const res = await bridgeApi.switchProfile(profile.id);
              setProfilesCatalog(res.catalog);
              showToast(`Switched to profile "${profile.name}"`);
            });
          },
        };
      }),
      {
        id: "profile:manage-modal",
        group: "Profiles",
        label: "Open Profiles & Snapshots Modal",
        subtitle: `Active: ${activeProfileName} · ${savedSnapshotsCount} snapshot${savedSnapshotsCount === 1 ? "" : "s"}`,
        badge: "Modal",
        keywords: ["profile", "snapshot", "manage", "create", "restore"],
        disabled: !connectedToRustServer,
        onSelect: () => setProfilesModalOpen(true),
      },
      {
        id: "events:archive-modal",
        group: "Profiles",
        label: "Archive Iso Events (Keep Refresh Fast)",
        subtitle: `${timelineEvents.length.toLocaleString()} live events${archiveState && archiveState.total_archived_events > 0 ? ` · ${archiveState.total_archived_events.toLocaleString()} archived` : ""}`,
        badge: timelineEvents.length >= 1000 ? `${Math.round(timelineEvents.length / 100) / 10}k ev` : "Archive",
        keywords: ["archive", "events", "compact", "refresh", "clear", "ddos", "slow", "timeline"],
        disabled: !connectedToRustServer,
        onSelect: () => setEventArchivesModalOpen(true),
      },
    ];

    const clusterItems: CommandPaletteItem[] = [
      {
        id: "cluster:quotas-resources",
        group: "Cluster & Diagnostics",
        label: "Quotas & Resources",
        subtitle: "Inspect subscription quotas (% left) and live cluster node CPU/RAM/disk",
        badge: formatCompactQuotaPill(quotasSnapshot),
        keywords: ["quotas", "resources", "cpu", "ram", "disk", "nodes", "telemetry"],
        onSelect: () => {
          setQuotasModalOpen(true);
          void loadQuotasAndResources(false);
        },
      },
      {
        id: "cluster:doctor",
        group: "Cluster & Diagnostics",
        label: "Run Cluster Doctor",
        subtitle: "Evaluate daemon, mesh, harness, and node health via GET /api/doctor",
        badge: doctorReport
          ? (doctorReport.overall_status ?? doctorReport.status ?? "ready").toUpperCase()
          : "Doctor",
        keywords: ["doctor", "diagnostics", "health", "check", "cluster", "mesh", "remediation"],
        onSelect: () => openClusterDoctor(),
      },
      {
        id: "cluster:goal-sweep",
        group: "Cluster & Diagnostics",
        label: "Goal Director Sweep",
        subtitle: "Trigger an immediate Goal Director evaluation sweep",
        badge: connectedToRustServer ? "Run" : "Offline",
        keywords: ["goal", "director", "sweep", "evaluate", "dispatch", "autonomy"],
        disabled: !connectedToRustServer,
        onSelect: () => {
          void runServerAction(async () => {
            const res = await bridgeApi.triggerGoalDirectorSweep("command_palette_sweep", false);
            const summary =
              typeof res?.result?.summary === "string"
                ? res.result.summary
                : typeof res?.result?.reason === "string"
                  ? res.result.reason
                  : "Goal Director sweep completed";
            showToast(summary.slice(0, 140));
            setGoalsRefreshNonce((n) => n + 1);
          });
        },
      },
      {
        id: "cluster:new-chat-stack",
        group: "Cluster & Diagnostics",
        label: "New Chat Stack",
        subtitle: "Start a fresh chat stack while preserving searchable archive history",
        badge: creatingChat ? "Starting…" : "+ Chat",
        keywords: ["new", "chat", "stack", "thread", "conversation"],
        disabled: !connectedToRustServer || creatingChat,
        onSelect: () => {
          void handleCreateNewChat();
        },
      },
      {
        id: "cluster:toggle-grid",
        group: "Cluster & Diagnostics",
        label: "Toggle Isometric Grid",
        subtitle: "Show or hide the isometric canvas reference grid",
        badge: showGrid ? "ON" : "OFF",
        keywords: ["grid", "toggle", "canvas", "iso", "view"],
        onSelect: () => toggleGrid(),
      },
      {
        id: "cluster:toggle-fs-tree",
        group: "Cluster & Diagnostics",
        label: "Toggle FS Tree",
        subtitle: "Show or hide isometric filesystem trees and live file edit animations",
        badge: showFsTree ? "ON" : "OFF",
        keywords: ["fs", "tree", "filesystem", "files", "toggle", "iso"],
        onSelect: () => toggleFsTree(),
      },
      ...(hiddenProjects.length > 0
        ? [
            {
              id: "cluster:show-all-project-mats",
              group: "Cluster & Diagnostics" as const,
              label: "Show All Project Mats",
              subtitle: "Restore all visually hidden project mats on the isometric floor",
              badge: `${hiddenProjects.length} hidden`,
              keywords: ["show", "all", "projects", "mats", "unhide", "focus", "iso"],
              onSelect: () => showAllProjects(),
            },
          ]
        : []),
      {
        id: "nav:inbox",
        group: "Navigation",
        label: "Execution Inbox",
        subtitle: "Questions, blocked agents, failed tasks, conflicts, approvals, and review queue",
        badge: `${executionInbox?.total_count ?? 0}`,
        keywords: ["inbox", "attention", "blocked", "approval", "review", "questions", "anv-16"],
        onSelect: () => {
          setActiveView("inbox");
          void refreshExecutionInbox();
        },
      },
      {
        id: "nav:work-items",
        group: "Navigation",
        label: "Work Items, Evidence & Checkpoints",
        subtitle: "Inspect work item lifecycles, permanent URIs, evidence, and cross-agent checkpoints",
        badge: `${totalOpenTodos} open`,
        keywords: ["work", "evidence", "checkpoints", "recovery", "reopen", "anv-18", "anv-19", "anv-23"],
        onSelect: () => setActiveView("work"),
      },
      {
        id: "nav:resources",
        group: "Navigation",
        label: "Cluster Capacity & Placement",
        subtitle: "CPU/RAM/disk pressure, harnesses, quotas, and machine placement reasons",
        badge: `${capacityReport?.machines.filter((m) => m.online).length ?? 0} nodes`,
        keywords: ["resources", "capacity", "ubuntu", "arch", "mac", "placement", "quotas", "anv-22"],
        onSelect: () => {
          setActiveView("resources");
          void refreshCapacityReport(true);
        },
      },
      {
        id: "nav:context-inspector",
        group: "Navigation",
        label: "Context Composition Transparency",
        subtitle: "Inspect included & excluded KB docs, skills, instructions, and token breakdown",
        keywords: ["context", "transparency", "tokens", "excluded", "skills", "kb", "anv-20"],
        onSelect: () => setActiveView("context"),
      },
      {
        id: "nav:time-travel",
        group: "Navigation",
        label: "Time-Travel Inspection & Branching",
        subtitle: "Inspect historical state at any event cursor and branch alternative executions",
        badge: `${timelineCursor}/${timelineEvents.length}`,
        keywords: ["time", "travel", "history", "branch", "recordings", "anv-24"],
        onSelect: () => setActiveView("time_travel"),
      },
      {
        id: "nav:debugger",
        group: "Navigation",
        label: "Execution Debugger & Live Intervention",
        subtitle: "Inspect active prompts, reasoning, tool calls, DB changes, or intervene live",
        keywords: ["debug", "debugger", "intervene", "pause", "steer", "anv-14", "anv-21"],
        onSelect: () => {
          setActiveView("factory");
          setStudioOpen(true);
          setTab("debugger");
        },
      },
      {
        id: "nav:trace",
        group: "Navigation",
        label: "Follow Message Through Factory",
        subtitle: "Trace a chat message across all 10 stages and highlight its path in Iso",
        keywords: ["trace", "follow", "message", "causal", "highlight", "anv-15"],
        onSelect: () => {
          setActiveView("factory");
          setStudioOpen(true);
          setTab("trace");
        },
      },
      {
        id: "cluster:toggle-belt",
        group: "Cluster & Diagnostics",
        label: "Cycle Belt Motion",
        subtitle: "Cycle live conveyor belt parcel animation (On → Fast → Off)",
        badge: conveyorMotion.toUpperCase(),
        keywords: ["belt", "conveyor", "motion", "animation", "toggle"],
        onSelect: () => {
          setConveyorMotion((m) => (m === "on" ? "fast" : m === "fast" ? "off" : "on"));
        },
      },
    ];

    return [...navItems, ...projectItems, ...profileItems, ...clusterItems];
  }, [
    chatMessages.length,
    opsRuns.length,
    totalOpenTodos,
    builderEventCountAtCursor,
    composableContextsCount,
    armedSchedulesCount,
    pendingGoalVetosCount,
    activeGoalsCount,
    rules.length,
    timelineEvents.length,
    archiveState,
    savedRecordings.length,
    globalContext.projects,
    profilesCatalog,
    activeProfileId,
    activeProfileName,
    savedSnapshotsCount,
    connectedToRustServer,
    quotasSnapshot,
    doctorReport,
    creatingChat,
    showGrid,
    showFsTree,
    hiddenProjects,
    conveyorMotion,
    openChatWindow,
    refreshSavedRecordings,
    runServerAction,
    showToast,
    loadQuotasAndResources,
    openClusterDoctor,
    openProductSpec,
    inspectProject,
    openAgentHallDeck,
    handleCreateNewChat,
    toggleGrid,
    toggleFsTree,
    showAllProjects,
    executionInbox?.total_count,
    capacityReport?.machines,
    timelineCursor,
    refreshExecutionInbox,
    refreshCapacityReport,
  ]);

  const availableDebugBuildings = useMemo(() => {
    const base: Array<{ id: string; label: string }> = [
      { id: "belt", label: "Categorizer (Belt)" },
      { id: "discovery", label: "Project Discovery (Belt Sub-Harness)" },
      { id: "lane_q", label: "General Q AI" },
      { id: "project_question", label: "Project Q&A (Non-Mutating)" },
      { id: "lane_unsure", label: "Lookback ? Clarify" },
      { id: "lane_ops", label: "System Ops" },
      { id: "browser_ops", label: "System Ops · Browser/CUA Sub-Agent" },
      { id: "outbound_bus", label: "Outbound Bus Composer" },
      { id: "inbox_steward", label: "Inbox Steward AI" },
      { id: "goal_director", label: "Goal Director" },
      { id: "quota_strategist", label: "Quota Strategist" },
      { id: "scheduler", label: "Scheduler" },
      { id: "agent_hall", label: "Shared Agent Hall (Specialists)" },
      { id: "human_trier", label: "Human Trier (Agent Hall)" },
      { id: "artifact_producer", label: "Artifact Producer (Agent Hall)" },
      { id: "contexts_hub", label: "Contexts Hub" },
      { id: "cluster_mesh", label: "Cluster Mesh" },
    ];
    for (const snap of globalContext.projects ?? []) {
      base.push({
        id: `project:${snap.project.id}`,
        label: `Project PM · ${snap.project.name}`,
      });
      const h = snap.project.properties?.preferred_harness ?? snap.project.default_agent;
      if (h) {
        base.push({
          id: `builder:${snap.project.id}:${h}`,
          label: `Builder (${h}) · ${snap.project.name}`,
        });
      }
    }
    return base;
  }, [globalContext.projects]);

  const resolveProjectIsoNodeId = useCallback(
    (nodeId: string): string => {
      if (nodeId.startsWith("project:")) {
        const rest = nodeId.slice("project:".length);
        if (!/^\d+$/.test(rest)) {
          const idx = (globalContext.projects ?? []).findIndex((p) => p.project.id === rest);
          if (idx >= 0) return `project:${idx}`;
        }
      }
      return nodeId;
    },
    [globalContext.projects]
  );

  const focusIsoFromAnywhere = useCallback(
    (nodeId: string) => {
      const target = resolveProjectIsoNodeId(nodeId);
      if (activeView !== "factory" && !factorySplitMode) {
        setActiveView("factory");
      }
      window.requestAnimationFrame(() => {
        viewportRef.current?.focusNode(target);
      });
    },
    [activeView, factorySplitMode, resolveProjectIsoNodeId]
  );

  const openBuildingDebugger = useCallback(
    (
      nodeId: string,
      initialTab: DebuggerSubTab = "debug",
      inspectHint?: InspectInfo | null
    ) => {
      setDebuggerBuildingId(nodeId);
      setDebuggerInitialTab(initialTab);
      if (inspectHint !== undefined) setDebuggerInspectHint(inspectHint);
      if (detachedPanels.debugger.open) {
        focusFloatingPanel("debugger");
      } else if (activeView !== "factory" && factorySplitMode) {
        // ANV-17: In Split Factory mode, open the floating Execution Debugger window directly
        // instead of writing to a hidden factory dock!
        detachPanel("debugger");
      } else {
        if (activeView !== "factory") {
          setActiveView("factory");
        }
        setStudioOpen(true);
        setTab("debugger");
      }
    },
    [activeView, factorySplitMode, detachedPanels.debugger.open, focusFloatingPanel, detachPanel]
  );

  const openMessageTrace = useCallback(
    (messageId: string) => {
      setTraceMessageId(messageId);
      if (detachedPanels.trace.open) {
        focusFloatingPanel("trace");
      } else if (activeView !== "factory" && factorySplitMode) {
        detachPanel("trace");
      } else {
        if (activeView !== "factory") {
          setActiveView("factory");
        }
        setStudioOpen(true);
        setTab("trace");
      }
    },
    [activeView, factorySplitMode, detachedPanels.trace.open, focusFloatingPanel, detachPanel]
  );

  const openWorkItemView = useCallback((projectId: string, workItemId: string) => {
    setSelectedWorkItem({ projectId, workItemId });
    setActiveView("work");
  }, []);

  const showFactoryCanvas = showcaseMode || liveIsoMode || activeView === "factory" || factorySplitMode;
  /** The canvas shares the screen with another view. */
  const splitFactoryPane = !showcaseMode && !liveIsoMode && activeView !== "factory";
  const showSideDock =
    studioOpen && (showcaseMode || liveIsoMode || activeView === "factory");
  const dockedChatVisible = showSideDock && tab === "chat" && (!detachedPanels.chat.open || showcaseMode);
  const detachedChatVisible = !showcaseMode && detachedPanels.chat.open;
  const buildersTabVisible =
    showSideDock && tab === "builder" && (!detachedPanels.builder.open || showcaseMode);
  const buildersOnScreen = buildersTabVisible || (!showcaseMode && detachedPanels.builder.open);
  const inspectedProject =
    globalContext.projects.find(({ project }) => project.id === inspectedProjectId) ?? null;
  const builderProjects = useMemo(
    () => inspectedFirst(globalContext.projects, inspectedProjectId),
    [globalContext.projects, inspectedProjectId]
  );

  // A newly selected building starts at the top, not where the last one was scrolled to.
  useEffect(() => {
    if (tab === "debugger") dockRef.current?.querySelector(".studio-body")?.scrollTo({ top: 0 });
  }, [tab, debuggerBuildingId]);

  // The sheet covers the Factory, so it only stays open while the operator is using it there.
  const dockSheetVisible = dockIsSheet && showSideDock;
  const closeDockSheet = useCallback(() => {
    setDockSheetOpen(false);
    dockToggleRef.current?.focus();
  }, []);
  useEffect(() => {
    if (!dockIsTransient || (activeView !== "factory" && !liveIsoMode)) setDockSheetOpen(false);
  }, [dockIsTransient, liveIsoMode, activeView]);
  useEffect(() => {
    if (!dockSheetVisible) return;
    const dock = dockRef.current;
    if (dock && !dock.contains(document.activeElement)) dock.focus({ preventScroll: true });
    // Capture phase: a dialog above the sheet must still be mounted when this checks for one.
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.isComposing) return;
      if (document.querySelector('[role="dialog"]:not(.studio-drawer), .admin-dropdown')) return;
      e.preventDefault();
      e.stopPropagation();
      closeDockSheet();
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [dockSheetVisible, closeDockSheet]);
  const routesLookup = useMemo(() => {
    const byId = new Map<string, RouteDecisionViz>();
    const byBurstId = new Map<string, RouteDecisionViz>();
    for (const r of routes) {
      byId.set(r.id, r);
      if (r.burst_id && !byBurstId.has(r.burst_id)) {
        byBurstId.set(r.burst_id, r);
      }
    }
    return { byId, byBurstId };
  }, [routes]);
  const hasActiveBurstTimer = Boolean(activeTimer);
  const hasOutboundPending = outboundPending > 0 && !outboundComposerBusy;

  // Reset bounded dock windows when switching stacks/tabs/projects so re-opening
  // Builders or Chat always mounts a compact, fast DOM slice.
  useEffect(() => {
    setChatMessageLimit(DEFAULT_CHAT_MESSAGE_WINDOW);
    pendingChatScrollAnchorRef.current = null;
    pendingChatJumpIdRef.current = null;
  }, [activeChatDestination]);

  useEffect(() => {
    if (!dockedChatVisible && !detachedChatVisible) {
      setChatMessageLimit(DEFAULT_CHAT_MESSAGE_WINDOW);
      pendingChatScrollAnchorRef.current = null;
      pendingChatJumpIdRef.current = null;
    }
  }, [dockedChatVisible, detachedChatVisible]);

  useEffect(() => {
    if (!buildersTabVisible) {
      setBuilderMilestoneLimit(DEFAULT_BUILDER_MILESTONE_WINDOW);
      setBuilderVerbatimLimit(DEFAULT_BUILDER_VERBATIM_WINDOW);
      setShowAllEvidenceFiles(false);
    }
  }, [buildersTabVisible, activeRecording]);

  // "Inspect <Project>": bring its details into view, and focus them, once Builders is on screen.
  useEffect(() => {
    if (!revealBuilderProjectId) return;
    if (!buildersTabVisible && !detachedPanels.builder.open) return;
    const id = CSS.escape(revealBuilderProjectId);
    const target =
      document.querySelector<HTMLElement>(`[data-project-inspector="${id}"]`) ??
      document.querySelector<HTMLElement>(`[data-builder-project="${id}"]`);
    if (!target) return;
    target.scrollIntoView({ block: "start" });
    target.focus({ preventScroll: true });
    setRevealBuilderProjectId(null);
  }, [revealBuilderProjectId, buildersTabVisible, detachedPanels.builder.open]);

  useEffect(() => {
    setBuilderVerbatimLimit(DEFAULT_BUILDER_VERBATIM_WINDOW);
    setShowAllEvidenceFiles(false);
  }, [activePiProjectId]);

  const builderTimeStateByProject = useMemo(() => {
    const timeStateByProject = new Map<string, BuilderProjectTimeState>();
    if (!buildersTabVisible) return timeStateByProject;
    const lastNoteSpecByProject = new Map<
      string,
      { kind: "tool" | "feeder" | "thread" | "literal"; ev?: VizEvent; harness?: string; text?: string }
    >();
    const limit = Math.min(timelineCursor, timelineEvents.length);
    for (let i = 0; i < limit; i++) {
      const ev = timelineEvents[i];
      const pid = typeof ev.project_id === "string" ? ev.project_id : null;
      if (!pid) continue;
      let curr = timeStateByProject.get(pid);
      if (!curr) {
        curr = {
          gitState: "missing",
          workerId: "local",
          harness: "pi",
          model: "gemini-4-neon",
          status: "unbound",
          paused: false,
          bays: {},
          specialists: {},
          triggers: {},
        };
        timeStateByProject.set(pid, curr);
      }
      const evType = ev.type;
      if (evType === "builder_tool_activity") {
        const phase = typeof ev.phase === "string" ? ev.phase : "";
        const tool = typeof ev.tool_name === "string" ? ev.tool_name : "tool";
        const inferredHarness = inferHarnessFromThreadId(ev.thread_id, curr.harness);
        const bay = ensureBuilderBay(curr, inferredHarness);
        bay.status = "busy";
        bay.activeTool = phase === "started" ? tool : undefined;
        curr.status = "busy";
        curr.activeTool = phase === "started" ? tool : undefined;
        lastNoteSpecByProject.set(pid, { kind: "tool", ev, harness: bay.harness });
      } else if (evType === "project_properties_updated") {
        curr.gitState = String(ev.git_repo_state ?? curr.gitState);
        curr.workerId = String(ev.worker_id ?? curr.workerId);
        curr.workspacePath =
          typeof ev.workspace_path === "string" ? ev.workspace_path : undefined;
        curr.harness = String(ev.preferred_harness ?? curr.harness);
        curr.model = String(ev.preferred_model ?? curr.model).split("/").pop() ?? curr.model;
        curr.paused = Boolean(ev.builder_paused);
        if (typeof ev.desired_worktree_limit === "number" && ev.desired_worktree_limit > 0) {
          curr.desiredWorktreeLimit = ev.desired_worktree_limit;
        }
        if (curr.gitState === "acquired" && curr.status === "unbound") {
          curr.status = "idle";
        }
        for (const bay of Object.values(curr.bays)) {
          if (curr.gitState === "acquired" && bay.status === "unbound") {
            bay.status = "idle";
          }
        }
      } else if (evType === "workspace_worktrees_snapshot") {
        if (Array.isArray(ev.worktrees)) {
          curr.worktreeCount = ev.worktrees.length;
        }
        if (typeof ev.desired_worktree_limit === "number" && ev.desired_worktree_limit > 0) {
          curr.desiredWorktreeLimit = ev.desired_worktree_limit;
        }
      } else if (evType === "feeder_dispatched") {
        const bay = ensureBuilderBay(curr, ev.harness);
        bay.status = "busy";
        if (typeof ev.model === "string" && ev.model.trim()) {
          bay.model = ev.model.split("/").pop() ?? ev.model;
        }
        if (typeof ev.requested_model === "string" && ev.requested_model.trim()) {
          bay.requestedModel = ev.requested_model.split("/").pop() ?? ev.requested_model;
        }
        if (Array.isArray(ev.work_ids) && ev.work_ids.length > 0) {
          bay.claimed = ev.work_ids as string[];
        }
        curr.harness = bay.harness;
        curr.status = "busy";
        lastNoteSpecByProject.set(pid, { kind: "feeder", ev, harness: bay.harness });
      } else if (evType === "builder_thread_updated" && ev.ownership !== "external") {
        const bay = ensureBuilderBay(curr, ev.harness);
        bay.status = String(ev.status ?? bay.status);
        if (typeof ev.model === "string" && ev.model.trim()) {
          bay.model = ev.model.split("/").pop() ?? ev.model;
          curr.model = bay.model;
        }
        if (typeof ev.requested_model === "string" && ev.requested_model.trim()) {
          bay.requestedModel = ev.requested_model.split("/").pop() ?? ev.requested_model;
        }
        if (typeof ev.effective_access === "string" && ev.effective_access.trim()) {
          bay.effectiveAccess = ev.effective_access.trim().toLowerCase();
        }
        if (typeof ev.effective_sandbox === "string" && ev.effective_sandbox.trim()) {
          bay.effectiveSandbox = ev.effective_sandbox.trim();
        }
        curr.harness = bay.harness;
        curr.status = String(ev.status ?? curr.status);
        if (typeof ev.rolling_summary === "string" && ev.rolling_summary.trim()) {
          lastNoteSpecByProject.set(pid, { kind: "thread", text: ev.rolling_summary });
        }
      } else if (evType === "builder_checkpoint_received") {
        const bay = ensureBuilderBay(curr, ev.harness);
        bay.status = "idle";
        bay.activeTool = undefined;
        const anyBusy = Object.values(curr.bays).some((b) => b.status === "busy");
        if (!anyBusy) {
          curr.status = "idle";
          curr.activeTool = undefined;
        }
        lastNoteSpecByProject.set(pid, {
          kind: "literal",
          text: `Checkpoint (${bay.harness} · ${String(ev.reason ?? "settled")}) → Project Floor AI`,
        });
      } else if (evType === "lease_updated") {
        const bay = ensureBuilderBay(curr, ev.harness);
        bay.leaseState = String(ev.state ?? "active");
        bay.claimed = Array.isArray(ev.claimed_work_ids)
          ? (ev.claimed_work_ids as string[])
          : [];
        if (typeof ev.role === "string" && ev.role.trim()) {
          bay.role = ev.role.trim();
        }
        if (Array.isArray(ev.owned_paths) && ev.owned_paths.length > 0) {
          bay.ownedPaths = ev.owned_paths as string[];
        }
        if (typeof ev.worktree_path === "string" && ev.worktree_path.trim()) {
          bay.worktreePath = ev.worktree_path.trim();
        }
        if (typeof ev.access === "string" && ev.access.trim()) {
          bay.access = ev.access.trim().toLowerCase();
        }
        if (Array.isArray(ev.skills) && ev.skills.length > 0) {
          bay.skills = ev.skills as string[];
        }
        if (typeof ev.context_policy === "string" && ev.context_policy.trim()) {
          bay.contextPolicy = ev.context_policy.trim().toLowerCase();
        }
        bay.leaseNote = typeof ev.note === "string" ? ev.note : undefined;
        if (bay.leaseState === "settled" || bay.leaseState === "released") {
          bay.status = "idle";
          bay.activeTool = undefined;
          if (!Object.values(curr.bays).some((b) => b.status === "busy")) {
            curr.status = "idle";
            curr.activeTool = undefined;
          }
        }
        curr.leaseId = String(ev.lease_id ?? "");
        curr.leaseState = bay.leaseState;
        curr.leaseClaimed = bay.claimed;
        curr.leaseRev = Number(ev.stack_revision ?? 0);
        curr.leaseRound = Number(ev.negotiation_round ?? 0);
        curr.leaseNote = bay.leaseNote;
      } else if (evType === "specialist_agent_updated") {
        const spId = String(ev.profile_id ?? "agent");
        const spStatus = String(ev.status ?? "running");
        const spName = String(ev.profile_name ?? spId);
        curr.specialists[spId] = {
          profileId: spId,
          profileName: spName,
          trigger: String(ev.trigger ?? ""),
          access: String(ev.access ?? "read_only"),
          status: spStatus,
          targetHarness:
            typeof ev.target_harness === "string" ? ev.target_harness : undefined,
          skills: Array.isArray(ev.skills) ? (ev.skills as string[]) : undefined,
          summary: String(ev.summary ?? ""),
          findings: Array.isArray(ev.findings) ? (ev.findings as string[]) : [],
        };
        lastNoteSpecByProject.set(pid, {
          kind: "literal",
          text: `Specialist ${spName}: ${spStatus} → PM`,
        });
      } else if (evType === "agent_profile_changed") {
        const profId = String(ev.profile_id ?? "");
        if (profId) {
          if (ev.action === "deleted" || ev.enabled === false) {
            delete curr.triggers[profId];
          } else {
            curr.triggers[profId] = {
              profileId: profId,
              profileName: String(ev.profile_name ?? profId),
              hasStackDrained: Boolean(ev.has_stack_drained_listener),
              hasAgentSettled: Boolean(ev.has_agent_settled_listener),
              timerSecs:
                typeof ev.timer_interval_secs === "number"
                  ? ev.timer_interval_secs
                  : undefined,
            };
          }
        }
      } else if (evType === "project_signal_emitted") {
        curr.lastSignal = {
          kind: String(ev.source_kind ?? "listener"),
          label: String(ev.source_label ?? ev.source_id ?? "signal"),
          reason: String(ev.trigger_reason ?? ""),
          summary: String(ev.summary ?? ""),
          proposed: Array.isArray(ev.proposed_work_titles)
            ? (ev.proposed_work_titles as string[])
            : [],
        };
        lastNoteSpecByProject.set(pid, {
          kind: "literal",
          text: `Signal (${curr.lastSignal.kind}:${curr.lastSignal.reason}) → SIG port`,
        });
      }
    }
    for (const [pid, spec] of lastNoteSpecByProject) {
      const curr = timeStateByProject.get(pid);
      if (!curr) continue;
      if (spec.kind === "literal") {
        curr.lastNote = spec.text;
      } else if (spec.kind === "thread" && spec.text) {
        curr.lastNote = truncatePreview(spec.text, 140);
      } else if (spec.kind === "feeder" && spec.ev) {
        curr.lastNote = `Fed ${spec.harness ?? curr.harness} (${String(spec.ev.mode ?? "prompt")}): ${truncatePreview(String(spec.ev.prompt_preview ?? ""), 90)}`;
      } else if (spec.kind === "tool" && spec.ev) {
        const phase = String(spec.ev.phase ?? "");
        const tool = String(spec.ev.tool_name ?? "tool");
        curr.lastNote = `${spec.harness ?? curr.harness} ${phase === "started" ? "▶" : spec.ev.is_error ? "!" : "✓"} ${tool}: ${truncatePreview(String(spec.ev.summary ?? ""), 90)}`;
      }
    }
    return timeStateByProject;
  }, [buildersTabVisible, timelineEvents, timelineCursor]);

  const builderSteps = useMemo(() => {
    if (!buildersTabVisible) return [] as Array<{ ev: VizEvent; stepNum: number }>;
    const out: Array<{ ev: VizEvent; stepNum: number }> = [];
    for (let i = 0; i < timelineEvents.length; i++) {
      const ev = timelineEvents[i];
      if (BUILDER_EVENT_TYPES.has(ev.type)) {
        out.push({ ev, stepNum: i + 1 });
      }
    }
    return out;
  }, [buildersTabVisible, timelineEvents]);

  const builderMilestoneWindow = useMemo(
    () =>
      sliceLatestDescending(
        builderSteps,
        builderMilestoneLimit,
        BUILDER_MILESTONE_PAGE_STEP
      ),
    [builderSteps, builderMilestoneLimit]
  );

  const builderVerbatimWindow = useMemo(
    () =>
      sliceLatestDescending(
        piHarnessEvents,
        builderVerbatimLimit,
        BUILDER_VERBATIM_PAGE_STEP
      ),
    [piHarnessEvents, builderVerbatimLimit]
  );

  const handleDockedChatScroll = useCallback((e: React.UIEvent<HTMLDivElement>) => {
    const el = e.currentTarget;
    chatStickToBottomRef.current = el.scrollHeight - el.scrollTop - el.clientHeight <= 80;
  }, []);

  const handleDetachedChatScroll = useCallback((e: React.UIEvent<HTMLDivElement>) => {
    const el = e.currentTarget;
    detachedChatStickToBottomRef.current = el.scrollHeight - el.scrollTop - el.clientHeight <= 80;
  }, []);

  // Synchronously position docked Chat at bottom BEFORE paint on mount/tab/view/chat switches
  // and keep it pinned only while the user is following the live bottom edge (no top-flash or yank).
  useLayoutEffect(() => {
    const wasVisible = chatPrevDockedVisibleRef.current;
    chatPrevDockedVisibleRef.current = dockedChatVisible;
    if (!dockedChatVisible || showcaseMode) return;

    const el = chatMessagesRef.current;
    if (!el) return;

    const destChanged = chatPrevDockedDestRef.current !== activeChatDestination;
    const prevCount = chatPrevDockedCountRef.current;
    const curCount = visibleChatMessages.length;
    chatPrevDockedDestRef.current = activeChatDestination;
    chatPrevDockedCountRef.current = curCount;

    const jumpId = pendingChatJumpIdRef.current;
    if (jumpId && focusAndHighlightChatDomNode(jumpId)) {
      pendingChatJumpIdRef.current = null;
      pendingChatScrollAnchorRef.current = null;
      return;
    }

    const anchor = pendingChatScrollAnchorRef.current;
    if (anchor && anchor.target === "docked") {
      const delta = el.scrollHeight - anchor.prevScrollHeight;
      el.scrollTop = anchor.prevScrollTop + Math.max(0, delta);
      pendingChatScrollAnchorRef.current = null;
      return;
    }

    if (!wasVisible || destChanged || (prevCount === 0 && curCount > 0)) {
      chatStickToBottomRef.current = true;
      el.scrollTop = el.scrollHeight;
      return;
    }

    if (chatStickToBottomRef.current) {
      el.scrollTop = el.scrollHeight;
    }
  }, [
    dockedChatVisible,
    showcaseMode,
    activeChatDestination,
    visibleChatMessages,
    chatWindow.visible,
    chatMessageLimit,
    focusAndHighlightChatDomNode,
    chatProcessingFailures.length,
    hasActiveBurstTimer,
    hasOutboundPending,
    anyAiBusy,
    browserHandoffs.length,
  ]);

  useEffect(() => {
    if (!dockedChatVisible || showcaseMode) return;
    const el = chatMessagesRef.current;
    const content = chatMessagesContentRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => {
      if (chatStickToBottomRef.current && chatMessagesRef.current) {
        chatMessagesRef.current.scrollTop = chatMessagesRef.current.scrollHeight;
      }
    });
    ro.observe(el);
    if (content) ro.observe(content);
    return () => ro.disconnect();
  }, [dockedChatVisible, showcaseMode]);

  // Same pre-paint bottom positioning and stick-to-bottom tracking for Detached Chat.
  useLayoutEffect(() => {
    const wasVisible = chatPrevDetachedVisibleRef.current;
    chatPrevDetachedVisibleRef.current = detachedChatVisible;
    if (!detachedChatVisible || showcaseMode) return;

    const el = detachedChatMessagesRef.current;
    if (!el) return;

    const destChanged = chatPrevDetachedDestRef.current !== activeChatDestination;
    const prevCount = chatPrevDetachedCountRef.current;
    const curCount = visibleChatMessages.length;
    chatPrevDetachedDestRef.current = activeChatDestination;
    chatPrevDetachedCountRef.current = curCount;

    const jumpId = pendingChatJumpIdRef.current;
    if (jumpId && focusAndHighlightChatDomNode(jumpId)) {
      pendingChatJumpIdRef.current = null;
      pendingChatScrollAnchorRef.current = null;
      return;
    }

    const anchor = pendingChatScrollAnchorRef.current;
    if (anchor && anchor.target === "detached") {
      const delta = el.scrollHeight - anchor.prevScrollHeight;
      el.scrollTop = anchor.prevScrollTop + Math.max(0, delta);
      pendingChatScrollAnchorRef.current = null;
      return;
    }

    if (!wasVisible || destChanged || (prevCount === 0 && curCount > 0)) {
      detachedChatStickToBottomRef.current = true;
      el.scrollTop = el.scrollHeight;
      return;
    }

    if (detachedChatStickToBottomRef.current) {
      el.scrollTop = el.scrollHeight;
    }
  }, [
    detachedChatVisible,
    showcaseMode,
    activeChatDestination,
    visibleChatMessages,
    chatWindow.visible,
    chatMessageLimit,
    focusAndHighlightChatDomNode,
    browserHandoffs.length,
  ]);

  useEffect(() => {
    if (!detachedChatVisible || showcaseMode) return;
    const el = detachedChatMessagesRef.current;
    const content = detachedChatMessagesContentRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => {
      if (detachedChatStickToBottomRef.current && detachedChatMessagesRef.current) {
        detachedChatMessagesRef.current.scrollTop = detachedChatMessagesRef.current.scrollHeight;
      }
    });
    ro.observe(el);
    if (content) ro.observe(content);
    return () => ro.disconnect();
  }, [detachedChatVisible, showcaseMode]);

  const pendingSpecPromptIds = (executionInbox?.entries ?? [])
    .filter((e) => Boolean(e.metadata?.product_spec_change))
    .map((e) => e.id)
    .sort();

  const contextsPanelElement = (
    <ContextsPanel
      connected={connectedToRustServer}
      projects={globalContext.projects}
      refreshVersion={contextsRefreshNonce}
      highlightedContextId={highlightedContextId}
      onFocusContextOnMap={(contextId) => {
        setHighlightedContextId((prev) => (prev === contextId ? null : contextId));
        focusIsoFromAnywhere("contexts_hub");
      }}
      onToast={showToast}
      onOpenProductSpec={openProductSpec}
      onProjectsUpdated={() => {
        void bridgeApi
          .getMetadataSnapshot()
          .then((snap) => {
            setGlobalContext(snap.global_context ?? { projects: [] });
            setGlobalPrompt(snap.global_context_prompt);
            if (Array.isArray(snap.composable_contexts)) {
              setComposableContexts(snap.composable_contexts);
            }
          })
          .catch(() => {});
        void bridgeApi
          .listProcessContexts()
          .then((res) => {
            if (Array.isArray(res?.contexts)) setComposableContexts(res.contexts);
          })
          .catch(() => {});
      }}
    />
  );

  const renderDetachedPlaceholder = (id: DetachedPanelId, label: string) => (
    <div className="wb-detached-placeholder">
      <strong>{label} is detached in a floating window.</strong>
      <p className="wb-muted">
        Drag or resize it anywhere on screen, or bring it back into the dock below.
      </p>
      <div className="wb-btn-row">
        <button
          type="button"
          className="btn-primary-sm"
          onClick={() => focusFloatingPanel(id)}
        >
          Bring to Front
        </button>
        <button
          type="button"
          className="btn-secondary-sm"
          onClick={() => dockPanelBack(id)}
        >
          Dock Back Here
        </button>
      </div>
    </div>
  );

  const opsPanelElement = (
    <OpsCodeTabView
      runs={opsRuns}
      handoffs={browserHandoffs}
      nodes={availableChatNodes.map((n) => ({
        label: n.label,
        online: n.online,
        role: n.role,
      }))}
      connected={connectedToRustServer}
      onRun={async (opts) => {
        await bridgeApi.runOpsCode(opts);
      }}
      onCancel={(execId) => {
        void bridgeApi.cancelOpsCode(execId).catch(() => {});
      }}
      onClearLocal={() => setOpsRuns([])}
      onInstallBrowserStack={async (node) => {
        const targetDesc =
          node === "all"
            ? "all online cluster nodes"
            : node === "local"
              ? "the local leader node"
              : node;
        await bridgeApi.sendMessage(
          `Install Chromium, Xvfb, and cua-driver on ${targetDesc} using install_browser_stack and report the verified paths and refreshed node capabilities.`,
          "user",
          "studio",
          undefined,
          node === "all" || node === "local" ? undefined : node
        );
      }}
      onOpenHandoff={(sid) => setActiveHandoffId(sid)}
      onCompleteHandoff={(sid) => {
        void bridgeApi
          .completeBrowserHandoff(sid, "Completed by user in Studio Ops")
          .then((r) => setBrowserHandoffs((prev) => upsertBrowserHandoff(prev, r.session)))
          .catch((err) => {
            if (String(err).includes("unknown browser handoff session")) {
              setBrowserHandoffs((prev) => prev.filter((s) => s.session_id !== sid));
            }
          });
      }}
      onCloseHandoff={(sid) => {
        void bridgeApi
          .closeBrowserHandoff(sid)
          .then((r) => setBrowserHandoffs((prev) => upsertBrowserHandoff(prev, r.session)))
          .catch((err) => {
            if (String(err).includes("unknown browser handoff session")) {
              setBrowserHandoffs((prev) => prev.filter((s) => s.session_id !== sid));
            }
          });
      }}
    />
  );

  const inboxCount = executionInbox?.total_count ?? 0;
  const inboxCritical = executionInbox?.critical_count ?? 0;
  const tokenMetricReady =
    showcaseMode || Boolean(activeRecording) || (snapshotHydrated && Boolean(telemetry?.run_tokens));

  // Keep the current tab visible when the tab bar overflows, including as badges widen it.
  useEffect(() => {
    const nav = viewNavRef.current;
    if (!nav) return;
    const reveal = () =>
      nav
        .querySelector(".view-nav-btn.active")
        ?.scrollIntoView({ inline: "nearest", block: "nearest" });
    reveal();
    const observer = new ResizeObserver(reveal);
    observer.observe(nav);
    return () => observer.disconnect();
  }, [activeView, liveIsoMode, inboxCount, totalOpenTodos, pendingGoalVetosCount]);

  return (
    <div className={`app-shell ${showcaseMode ? "showcase-mode" : ""} ${liveIsoMode ? "live-iso-mode" : ""}`}>
      {liveIsoMode ? (
        <header className="live-iso-hud">
          <div className="live-iso-hud-group">
            <span className={`live-iso-badge ${connectedToRustServer ? "online" : "offline"}`}>
              <span className="live-iso-pulse" />
              {connectedToRustServer ? "LIVE" : "RECONNECTING"}
            </span>
            <span className="brand-title">ANVIL AGENTS</span>
            {connectedToRustServer && daemonAttached && daemonHealth && (
              <span className="status-dot daemon-live">
                {daemonHealth.node.label} · {daemonHealth.role.role}
                {daemonCluster && daemonCluster.peers.length > 0
                  ? ` · ${daemonCluster.peers.filter((p) => p.online).length}/${daemonCluster.peers.length}p`
                  : ""}
              </span>
            )}
            <button
              className={`profile-switcher-pill ${activeProfileIsMain ? "is-main" : "is-alt"}`}
              disabled={!connectedToRustServer}
              onClick={() => setProfilesModalOpen(true)}
              title={`Active Profile: ${activeProfileName} (${activeProfileId}) · ${savedSnapshotsCount} saved snapshot${savedSnapshotsCount === 1 ? "" : "s"} — Click to switch profiles or capture/revisit snapshots`}
            >
              <span className="profile-pill-dot" />
              <span>{activeProfileName}</span>
              {savedSnapshotsCount > 0 && (
                <span className="profile-pill-count">{savedSnapshotsCount}</span>
              )}
            </button>
            {liveUi && anyAiBusy && (
              <span className="status-dot llm-busy">
                ● {activeCallModel ?? llmStatus?.model ?? "AI ACTIVE"}
              </span>
            )}
            <button
              className={`token-metric-pill ${tokenPopoverOpen ? "active" : ""}`}
              onClick={() => setTokenPopoverOpen((open) => !open)}
              title={
                tokenMetricReady && telemetry?.run_tokens
                  ? `Run Total Tokens: ${formatExactTokens(telemetry.run_tokens.total.total_tokens)} (${formatExactTokens(telemetry.run_tokens.total.input_tokens)} in / ${formatExactTokens(telemetry.run_tokens.total.output_tokens)} out${telemetry.run_tokens.total.cached_input_tokens > 0 ? ` · ${formatExactTokens(telemetry.run_tokens.total.cached_input_tokens)} cached` : ""}) — Click for per-lane & per-project breakdown`
                  : "Loading run token telemetry…"
              }
            >
              Σ {tokenMetricReady ? formatCompactTokens(telemetry?.run_tokens?.total.total_tokens ?? 0) : "—"} tok
            </button>
            {!showcaseMode && (
              <button
                className={`token-metric-pill ${quotasModalOpen ? "active" : ""}`}
                onClick={() => {
                  const next = !quotasModalOpen;
                  setQuotasModalOpen(next);
                  if (next) void loadQuotasAndResources(false);
                }}
                title="Read-only subscription quotas (% left) & live cluster CPU/RAM/disk — Click to inspect"
              >
                {formatCompactQuotaPill(quotasSnapshot)}
              </button>
            )}
          </div>
          <div className="live-iso-hud-group">
            {!showcaseMode && !activeRecording && (
              <GlobalPauseButton controller={globalPause} connected={connectedToRustServer} />
            )}
            {!showcaseMode && (
              <button
                type="button"
                className={`pill-btn fd-topbar-deck-btn ${agentCockpit.open ? "active" : ""}`}
                onClick={() => openAgentCockpit(null, "loadout", false)}
                title="Open Forge Deck Agent Game Menu (Inspect Context, Hot-Edit Prompts, Inter-Agent Router, Agent Hall, Efficiency Architect & Forge Entities)"
              >
                ⚡ Agent Deck
              </button>
            )}
            {!showcaseMode && (
              <button
                ref={cmdPaletteBtnRef}
                type="button"
                className={`pill-btn cmd-topbar-btn ${commandPaletteOpen ? "active" : ""}`}
                onClick={() => setCommandPaletteOpen(true)}
                title={`Open Studio Command Palette (${commandShortcutLabel})`}
                aria-label={`Open Studio Command Palette (${commandShortcutLabel})`}
                aria-haspopup="dialog"
                aria-expanded={commandPaletteOpen}
              >
                <span>Commands</span>
                <kbd className="cmd-topbar-kbd">{commandShortcutLabel}</kbd>
              </button>
            )}
            <button
              className="pill-btn"
              onClick={() => viewportRef.current?.fitView()}
              title="Re-center and fit the entire isometric campus"
            >
              Fit
            </button>
            <button
              className={`pill-btn ${studioOpen && tab === "chat" ? "active" : ""}`}
              onClick={() => {
                if (studioOpen && tab === "chat") {
                  setStudioOpen(false);
                } else {
                  openChatWindow();
                }
              }}
              title="Toggle live Chat drawer"
            >
              Chat ({chatMessages.length})
              {unreadReplies > 0 && <span className="unread-dot">{unreadReplies}</span>}
            </button>
            <button
              className="pill-btn"
              onClick={toggleLiveIsoMode}
              title="Switch to full Anvil Iso Studio controls"
            >
              Studio
            </button>
            {!showcaseMode && (
              <button
                className={`pill-btn ${timelineEvents.length >= 1000 ? "archive-warn-btn" : ""}`}
                disabled={!connectedToRustServer}
                onClick={() => setEventArchivesModalOpen(true)}
                title={`Archive older Iso events (${timelineEvents.length.toLocaleString()} live events${archiveState ? ` · ${archiveState.total_archived_events.toLocaleString()} archived` : ""})`}
              >
                {timelineEvents.length >= 1000
                  ? `Archive (${(timelineEvents.length / 1000).toFixed(1)}k)`
                  : archiveState && archiveState.archive_count > 0
                    ? `Archive (${archiveState.archive_count})`
                    : "Archive"}
              </button>
            )}
          </div>
        </header>
      ) : (
      <header className="top-floating-bar studio-nav-bar">
        <div className="top-bar-group">
          <span className="brand-title">ANVIL</span>
          {activeRecording ? (
            <>
              <span
                className="status-dot llm-busy"
                style={{ background: "#fef3c7", color: "#92400e", border: "1px solid #f59e0b" }}
                title={`Read-only recorded playback: ${activeRecording.name} (${activeRecording.eventCount} events · ${activeRecording.model})`}
              >
                ● REPLAY · {activeRecording.eventCount}ev
              </span>
              {!showcaseMode && (
                <button
                  className="pill-btn active"
                  onClick={() => void exitRecordingReplay()}
                >
                  Live
                </button>
              )}
            </>
          ) : runtimeMode.kind === "simulation" ? (
            <>
              <span
                className="status-dot llm-busy"
                style={{ background: "#dbeafe", color: "#1d4ed8", border: "1px solid #60a5fa" }}
                title={`Isolated simulation profile (${runtimeMode.simulation_name})`}
              >
                ◈ SIM · {runtimeMode.simulation_name}
              </span>
              {!showcaseMode && (
                <button
                  className="pill-btn"
                  onClick={() => void handleExitSimulationIsolation(false)}
                >
                  Exit Sim
                </button>
              )}
            </>
          ) : connectedToRustServer && daemonAttached && daemonHealth ? (
            <span
              className="status-dot daemon-live node-pill"
              role="img"
              aria-label={`Live on ${daemonHealth.node.label}`}
              title={`LIVE · ${daemonHealth.node.label} (${daemonHealth.role.role} t${daemonHealth.role.term})${
                daemonCluster && daemonCluster.peers.length > 0
                  ? ` · ${daemonCluster.peers.filter((p) => p.online).length}/${daemonCluster.peers.length} peers online`
                  : ""
              }`}
            >
              <span className="node-pill-dot">●</span>
              <span className="node-pill-name">{daemonHealth.node.label}</span>
              {daemonCluster && daemonCluster.peers.length > 0 && (
                <span className="node-pill-peers">
                  {daemonCluster.peers.filter((p) => p.online).length}/{daemonCluster.peers.length}p
                </span>
              )}
            </span>
          ) : (
            <span className={`status-dot ${connectedToRustServer ? "live" : "local"}`}>
              {connectedToRustServer ? "● LIVE" : "● OFFLINE"}
            </span>
          )}
          {!showcaseMode && !activeRecording && (
            <button
              className={`profile-switcher-pill ${activeProfileIsMain ? "is-main" : "is-alt"}`}
              disabled={!connectedToRustServer}
              onClick={() => setProfilesModalOpen(true)}
              title={`Active Profile: ${activeProfileName} · ${savedSnapshotsCount} snapshot(s)`}
            >
              <span className="profile-pill-dot" />
              <strong>{activeProfileName}</strong>
            </button>
          )}
          {liveUi && anyAiBusy && (
            <span
              className="status-dot llm-busy"
              title={activeCallModel ?? llmStatus?.model ?? "AI Active"}
            >
              ● {activeCallModel ?? llmStatus?.model ?? "AI"}
            </span>
          )}
        </div>

        {!showcaseMode && (
          <nav ref={viewNavRef} className="studio-view-nav" aria-label="Workspace views">
            <button
              type="button"
              aria-current={activeView === "factory" ? "page" : undefined}
              className={`view-nav-btn ${activeView === "factory" ? "active" : ""}`}
              onClick={() => setActiveView("factory")}
            >
              Factory
            </button>
            <button
              type="button"
              aria-current={activeView === "inbox" ? "page" : undefined}
              className={`view-nav-btn ${activeView === "inbox" ? "active" : ""} ${inboxCritical > 0 ? "has-critical" : ""}`}
              onClick={() => {
                setActiveView("inbox");
                void refreshExecutionInbox();
              }}
            >
              Inbox
              {inboxCount > 0 && (
                <span className={`nav-badge ${inboxCritical > 0 ? "critical" : ""}`}>
                  {inboxCount}
                </span>
              )}
            </button>
            <button
              type="button"
              aria-current={activeView === "work" ? "page" : undefined}
              className={`view-nav-btn ${activeView === "work" ? "active" : ""}`}
              onClick={() => setActiveView("work")}
            >
              Work
              {totalOpenTodos > 0 && <span className="nav-badge">{totalOpenTodos}</span>}
            </button>
            <button
              type="button"
              aria-current={activeView === "resources" ? "page" : undefined}
              className={`view-nav-btn ${activeView === "resources" ? "active" : ""}`}
              onClick={() => {
                setActiveView("resources");
                void refreshCapacityReport(false);
              }}
            >
              Resources
            </button>
            <button
              type="button"
              aria-current={activeView === "context" ? "page" : undefined}
              className={`view-nav-btn ${activeView === "context" ? "active" : ""}`}
              onClick={() => setActiveView("context")}
            >
              Context
            </button>
            <button
              type="button"
              aria-current={activeView === "automation" ? "page" : undefined}
              className={`view-nav-btn ${activeView === "automation" ? "active" : ""}`}
              onClick={() => setActiveView("automation")}
            >
              Automation
              {pendingGoalVetosCount > 0 && (
                <span className="nav-badge warn">⏱{pendingGoalVetosCount}</span>
              )}
            </button>
            <button
              type="button"
              aria-current={activeView === "time_travel" ? "page" : undefined}
              className={`view-nav-btn ${activeView === "time_travel" ? "active" : ""}`}
              onClick={() => setActiveView("time_travel")}
            >
              Time Travel
            </button>
          </nav>
        )}

        <div className="top-bar-group">
          {!showcaseMode && traceHighlight && (
            <button
              type="button"
              className="pill-btn trace-active-pill"
              onClick={() => {
                setActiveView("factory");
                setStudioOpen(true);
                setTab("trace");
              }}
              title="Active message trace highlight in Iso"
            >
              ★ Tracing
            </button>
          )}
          {!showcaseMode && activeView !== "factory" && (
            <button
              type="button"
              className={`pill-btn ${factorySplitMode ? "active" : ""}`}
              aria-label={factorySplitMode ? "Split ON" : "Split Factory"}
              aria-pressed={factorySplitMode}
              onClick={() => setFactorySplitMode((v) => !v)}
              title="Keep the live 3D Factory canvas open side-by-side"
            >
              {factorySplitMode ? (
                "◧ Split ON"
              ) : (
                <>
                  ◧ Split<span className="nav-label-extra"> Factory</span>
                </>
              )}
            </button>
          )}
          <button
            className={`token-metric-pill ${tokenPopoverOpen ? "active" : ""}`}
            onClick={() => setTokenPopoverOpen((open) => !open)}
            title={
              tokenMetricReady
                ? "Run Total Tokens — Click for breakdown"
                : "Loading run token telemetry…"
            }
          >
            Σ {tokenMetricReady ? formatCompactTokens(telemetry?.run_tokens?.total.total_tokens ?? 0) : "—"}
          </button>
          {!showcaseMode && !activeRecording && (
            <GlobalPauseButton controller={globalPause} connected={connectedToRustServer} />
          )}
          {!showcaseMode && (
            <button
              type="button"
              className={`pill-btn fd-topbar-deck-btn ${agentCockpit.open ? "active" : ""}`}
              onClick={() => openAgentCockpit(null, "loadout", false)}
              title="Open Forge Deck Agent Game Menu (Inspect Context, Hot-Edit Prompts, Inter-Agent Router, Agent Hall, Efficiency Architect & Forge Entities)"
            >
              ⚡ Agent Deck
            </button>
          )}
          {!showcaseMode && (
            <button
              ref={cmdPaletteBtnRef}
              type="button"
              className={`pill-btn cmd-topbar-btn ${commandPaletteOpen ? "active" : ""}`}
              onClick={() => {
                setAdminMenuOpen(false);
                setCommandPaletteOpen(true);
              }}
              title={`Open Studio Command Palette (${commandShortcutLabel})`}
              aria-label={`Open Studio Command Palette (${commandShortcutLabel})`}
              aria-haspopup="dialog"
              aria-expanded={commandPaletteOpen}
            >
              <kbd className="cmd-topbar-kbd">{commandShortcutLabel}</kbd>
            </button>
          )}
          {!showcaseMode && (
            <div className="admin-menu-wrap" ref={adminMenuRef}>
              <button
                ref={adminButtonRef}
                type="button"
                className={`pill-btn ${adminMenuOpen ? "active" : ""}`}
                onClick={() => setAdminMenuOpen((v) => !v)}
                aria-expanded={adminMenuOpen}
                aria-controls="studio-admin-panel"
                title="Administrative tools, canvas settings, devices, profiles, and export"
              >
                Admin ▾
                {workspaceSyncConflicts.length > 0 && (
                  <span className="nav-badge critical">{workspaceSyncConflicts.length}</span>
                )}
              </button>
              {adminMenuOpen && (
                <div
                  id="studio-admin-panel"
                  role="region"
                  aria-label="Admin tools"
                  className="admin-dropdown"
                  onClick={() => setAdminMenuOpen(false)}
                >
                  <div className="admin-dropdown-section">Operations &amp; Cluster</div>
                  <button
                    type="button"
                    onClick={() => {
                      setQuotasModalOpen(true);
                      void loadQuotasAndResources(false);
                    }}
                  >
                    Quotas &amp; Resources
                    <span className="admin-dropdown-meta">
                      {formatCompactQuotaPill(quotasSnapshot)}
                    </span>
                  </button>
                  <button type="button" onClick={() => openClusterDoctor()}>
                    Cluster Doctor
                  </button>
                  {daemonAttached && (
                    <button type="button" onClick={() => setDevicesModalOpen(true)}>
                      Devices &amp; Sessions
                    </button>
                  )}
                  <button
                    type="button"
                    disabled={!connectedToRustServer}
                    onClick={() => setProfilesModalOpen(true)}
                  >
                    Profiles &amp; Snapshots ({savedSnapshotsCount})
                  </button>
                  <button type="button" onClick={() => setSyncConflictsModalOpen(true)}>
                    Sync Conflicts ({workspaceSyncConflicts.length})
                  </button>
                  <button
                    type="button"
                    disabled={!connectedToRustServer}
                    onClick={() => setAdoptModalOpen(true)}
                  >
                    + Adopt Local Repo
                  </button>

                  <div className="admin-dropdown-section">Factory Canvas</div>
                  <button type="button" onClick={toggleGrid}>
                    Grid: {showGrid ? "ON" : "OFF"}
                  </button>
                  <button type="button" onClick={toggleFsTree}>
                    FS Tree: {showFsTree ? "ON" : "OFF"}
                  </button>
                  {hiddenProjects.length > 0 && (
                    <button type="button" onClick={showAllProjects}>
                      Show All Project Mats ({hiddenProjects.length} hidden)
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() =>
                      setConveyorMotion((m) => (m === "on" ? "fast" : m === "fast" ? "off" : "on"))
                    }
                  >
                    Belt Motion: {conveyorMotion.toUpperCase()}
                  </button>
                  <button type="button" onClick={() => changeSnapStep(snapStep === 1 ? 2 : 1)}>
                    Snap Pitch: {snapStep}c
                  </button>
                  <button type="button" onClick={resetLayout}>
                    Reset Iso Layout
                  </button>
                  <button type="button" onClick={toggleLiveIsoMode}>
                    ● Full-Screen Live Iso
                  </button>

                  <div className="admin-dropdown-section">Data &amp; Diagnostics</div>
                  <button
                    type="button"
                    onClick={() => setDevToolsModalOpen(true)}
                  >
                    Dev &amp; Scenario Runner ({acceptedCount}/{VERIFICATION_SCENARIOS.length})
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      setActiveView("factory");
                      setStudioOpen(true);
                      setTab("behaviors");
                    }}
                  >
                    Behavior Rules &amp; Macros ({rules.length})
                  </button>
                  <button
                    type="button"
                    disabled={!connectedToRustServer || savingRecording}
                    onClick={() => void saveLiveRunToLibrary()}
                  >
                    {savingRecording ? "Saving…" : "Save Run to Recordings"}
                  </button>
                  <button type="button" onClick={exportExcalidraw}>
                    Export .excalidraw
                  </button>
                  <button
                    type="button"
                    className="danger"
                    disabled={!connectedToRustServer || Boolean(activeRecording)}
                    onClick={handleResetAll}
                  >
                    Reset Runtime State…
                  </button>
                </div>
              )}
            </div>
          )}
          {!showcaseMode && activeView === "factory" && (
            <button
              ref={dockToggleRef}
              className={`pill-btn ${studioOpen ? "active" : ""}`}
              onClick={() => setStudioOpen((v) => !v)}
              aria-expanded={studioOpen}
              title="Toggle resizable execution dock"
            >
              {studioOpen ? "Hide Dock" : "Dock"}
              {unreadReplies > 0 && <span className="unread-dot">{unreadReplies}</span>}
            </button>
          )}
        </div>
      </header>
      )}

      {!showcaseMode && !activeRecording && (
        <GlobalPauseBanner controller={globalPause} connected={connectedToRustServer} />
      )}

      {!showcaseMode &&
        !activeRecording &&
        daemonCluster &&
        ((daemonCluster.health_state && daemonCluster.health_state !== "healthy") ||
          daemonCluster.writable === false ||
          daemonCluster.pending_reconciliation) && (
          <div
            style={{
              background: "#fef2f2",
              borderBottom: "1px solid #fca5a5",
              color: "#991b1b",
              padding: "8px 16px",
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 12,
              flexWrap: "wrap",
              fontSize: 12,
              zIndex: 40,
            }}
          >
            <div>
              <strong>
                ⚠ CLUSTER DEGRADED ({String(daemonCluster.health_state ?? "partitioned").toUpperCase()})
              </strong>
              {typeof daemonCluster.reachable_voters === "number" &&
                typeof daemonCluster.total_voters === "number" && (
                  <span>
                    {" "}
                    · Quorum {daemonCluster.reachable_voters}/{daemonCluster.total_voters} (need{" "}
                    {daemonCluster.quorum_size ?? 1})
                  </span>
                )}
              {daemonCluster.writable === false && (
                <span> · Writes suspended until quorum returns</span>
              )}
              {daemonCluster.divergence_reason && (
                <span> · {daemonCluster.divergence_reason}</span>
              )}
            </div>
            {daemonCluster.pending_reconciliation && (
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                <button
                  className="mini-btn"
                  disabled={reconcilingCluster}
                  onClick={() => void handleReconcileCluster("backup_and_adopt_leader")}
                  style={{ background: "#fff", borderColor: "#dc2626", color: "#991b1b", fontWeight: 600 }}
                >
                  {reconcilingCluster ? "Reconciling…" : "Backup & Adopt Leader"}
                </button>
                <button
                  className="mini-btn"
                  disabled={reconcilingCluster}
                  onClick={() => void handleReconcileCluster("adopt_leader")}
                >
                  Adopt Leader
                </button>
                <button
                  className="mini-btn"
                  disabled={reconcilingCluster}
                  onClick={() => void handleReconcileCluster("acknowledge")}
                >
                  Acknowledge
                </button>
              </div>
            )}
          </div>
        )}

      <div className={`workspace-row ${!showcaseMode && !liveIsoMode && activeView !== "factory" ? "view-mode" : ""}`}>
        {showFactoryCanvas && (
        <div
          className={`canvas-pane ${splitFactoryPane ? "split-factory-pane" : ""}`}
          style={
            splitFactoryPane
              ? { flex: `0 0 ${clampSplitFactoryWidth(splitFactoryWidth)}px`, maxWidth: "62%" }
              : undefined
          }
          {...(splitFactoryPane ? { role: "region", "aria-label": "Factory pane" } : {})}
        >
          {splitFactoryPane && (
            <div
              className="split-resize-handle"
              onPointerDown={startSplitFactoryResize}
              title="Drag to resize split Factory canvas"
            />
          )}
          {wasmError ? (
            <div style={{ padding: 32 }}>
              <h3>Failed to load Rust WASM engine</h3>
              <pre>{wasmError}</pre>
            </div>
          ) : (
            <IsoViewport
              ref={viewportRef}
              scene={renderScene}
              onSnapNode={handleSnapNode}
              selectedRouteId={routeDockOpen && !showcaseMode ? selectedRoute?.id ?? null : null}
              previewRouteId={previewRouteId}
              highlightedContextId={highlightedContextId}
              traceHighlight={traceHighlight}
              onClearTraceHighlight={() => setTraceHighlight(null)}
              onInspectBuilding={(nodeId, _primId, inspect) => {
                if (!showcaseMode) {
                  openBuildingDebugger(nodeId, "debug", inspect);
                }
              }}
              onInspectBuildingContext={(nodeId, _primId, inspect) => {
                if (!showcaseMode) {
                  openBuildingDebugger(nodeId, "context", inspect);
                }
              }}
              onOpenAgentCockpit={(nodeId) => {
                if (showcaseMode) return;
                if (nodeId === "agent_hall") openAgentHallDeck();
                else openAgentCockpit(nodeId, "loadout", false);
              }}
              onOpenIntervention={(nodeId, inspect) => {
                if (!showcaseMode) {
                  openBuildingDebugger(nodeId, "intervene", inspect ?? null);
                }
              }}
              onOpenCapacity={() => setActiveView("resources")}
              replayNonce={replayNonce}
              conveyorMotion={conveyorMotion}
              onSelectRoute={handleSelectRoute}
              onSelectContext={setHighlightedContextId}
              onOpenScheduler={() => {
                setAutomationSubTab("schedules");
                setActiveView("automation");
                setSchedulesRefreshNonce((n) => n + 1);
              }}
              onOpenGoals={() => {
                setAutomationSubTab("goals");
                setActiveView("automation");
                setGoalsRefreshNonce((n) => n + 1);
              }}
              onIsoAction={handleIsoAction}
              onUpdateBuildingModel={handleUpdateBuildingModel}
              canEditBuildingModels={connectedToRustServer && !activeRecording && !showcaseMode}
              modelCatalog={modelCatalog}
              editors={availableEditors}
              preferredEditor={preferredEditor}
              onChangePreferredEditor={handleChangePreferredEditor}
              panOnly={liveIsoMode}
              profileResetKey={`${activeProfileId}:${profilesCatalog?.state_epoch ?? 0}`}
              onToggleProjectHidden={toggleProjectHidden}
              onFocusOnlyProject={focusOnlyProject}
              onShowAllProjects={showAllProjects}
              splitPane={splitFactoryPane}
              onInspectProject={
                showcaseMode || liveIsoMode
                  ? undefined
                  : splitFactoryPane
                    ? selectProjectInSplitFactory
                    : inspectProject
              }
              inspectedProjectId={buildersOnScreen || splitFactoryPane ? inspectedProjectId : null}
            />
          )}

          {/* Interactive Routing Choice Dock — live after every real LLM categorization */}
          {selectedRoute && routeDockOpen && !showcaseMode && (
            <div className="route-dock" style={{ borderLeftColor: selectedRoute.color }}>
              <div className="route-dock-head">
                <div className="route-dock-title">
                  <span
                    className="iso-tooltip-badge"
                    style={{ background: selectedRoute.color }}
                  >
                    {selectedRoute.lane.toUpperCase()}
                  </span>
                  <span>
                    {selectedRoute.flow_kind === "bus_out" || selectedRoute.flow_kind === "bus_in"
                      ? "Outbound Chat Bus"
                      : selectedRoute.flow_kind === "tool_hook"
                        ? "Project AI Tool Hook"
                        : selectedRoute.burst_seq
                          ? `Burst B${selectedRoute.burst_seq} · Clause #${selectedRoute.clause_index + 1}`
                          : `Reroute · Clause #${selectedRoute.clause_index + 1}`}
                  </span>
                </div>
                <div className="route-stepper">
                  <button
                    disabled={selectedRouteIndex <= 0}
                    onClick={() => handleSelectRoute(routes[selectedRouteIndex - 1].id)}
                    title="Previous routing choice"
                  >
                    ◀
                  </button>
                  <span>
                    {selectedRouteIndex + 1}/{routes.length}
                  </span>
                  <button
                    disabled={selectedRouteIndex >= routes.length - 1}
                    onClick={() => handleSelectRoute(routes[selectedRouteIndex + 1].id)}
                    title="Next routing choice"
                  >
                    ▶
                  </button>
                  <button
                    className="pin-close"
                    onClick={() => setRouteDockOpen(false)}
                    title="Minimize routing inspector"
                  >
                    ×
                  </button>
                </div>
              </div>

              <div className="route-pills-strip">
                {routes.map((r, idx) => {
                  const isSel = r.id === selectedRoute.id;
                  return (
                    <button
                      key={r.id}
                      className={`route-pill ${isSel ? "selected" : ""}`}
                      style={isSel ? { background: r.color } : undefined}
                      onMouseEnter={() => setPreviewRouteId(r.id)}
                      onMouseLeave={() => setPreviewRouteId(null)}
                      onClick={() => handleSelectRoute(r.id)}
                    >
                      #{idx + 1} {r.short_badge}
                    </button>
                  );
                })}
              </div>

              <div className="route-flow-strip">
                <strong>
                  {selectedRoute.flow_kind === "bus_out"
                    ? "Outbound Bus (out)"
                    : selectedRoute.flow_kind === "bus_in"
                      ? `${selectedRoute.project_id ?? selectedRoute.from_node_id ?? "Component"} (pub)`
                      : selectedRoute.flow_kind === "tool_hook"
                        ? `${selectedRoute.project_id ?? "Project"} AI (hook)`
                        : selectedRoute.flow_kind === "answer"
                          ? `${selectedRoute.from_node_id === "lane_q" ? "Q AI Building" : selectedRoute.from_node_id === "lane_unsure" ? "? AI Building" : selectedRoute.from_node_id === "lane_ops" ? "System Ops Gate" : "Project AI"} (out)`
                          : "Clause Tray"}
                </strong>
                <span className="route-flow-arrow">→</span>
                <strong style={{ color: selectedRoute.color }}>
                  {selectedRoute.target_label}
                </strong>
                {selectedRoute.model && <span className="badge">{selectedRoute.model}</span>}
                <span className="badge">{selectedRoute.intent}</span>
                {selectedRoute.work_id && (
                  <span className="badge">
                    {selectedRoute.work_id}
                    {selectedRoute.priority > 0 ? ` · p=${selectedRoute.priority}` : ""}
                  </span>
                )}
                {selectedWorkLive && (
                  <span className="badge">{selectedWorkLive.status.toUpperCase()}</span>
                )}
              </div>

              <div className="route-detail-grid">
                <div className="route-reason-box">
                  <div className="route-reason-label">Decision · {selectedRoute.action_summary}</div>
                  <div>{selectedRoute.reasoning}</div>
                </div>
                <div className="route-reason-box">
                  <div className="route-reason-label">
                    Extracted Directive · {selectedRoute.title}
                  </div>
                  <div>{selectedRoute.directive}</div>
                </div>
              </div>

              <div className="route-actions-row">
                <button
                  className="mini-btn"
                  onClick={() => setReplayNonce((n) => n + 1)}
                  title="Replay animated 3D routing arc from clause tray to target"
                >
                  ↻ Replay Arc
                </button>
                <button
                  className="mini-btn"
                  onClick={() => viewportRef.current?.focusNode(selectedRoute.target_node_id)}
                  title="Center isometric camera on destination floor"
                >
                  ◎ Focus Target
                </button>
                {selectedRoute.lane === "unsure" && (
                  <button className="mini-btn green" onClick={openChatWindow}>
                    Reply in Chat
                  </button>
                )}

                {selectedRoute.project_id &&
                  selectedRoute.work_id &&
                  selectedWorkLive?.status === "queued" && (
                    <>
                      <button
                        className="mini-btn green"
                        disabled={!connectedToRustServer}
                        onClick={() =>
                          runServerAction(() =>
                            bridgeApi.claimNext(selectedRoute.project_id!)
                          )
                        }
                      >
                        Claim
                      </button>
                      <button
                        className="mini-btn red"
                        disabled={!connectedToRustServer}
                        onClick={() =>
                          runServerAction(() =>
                            bridgeApi.cancel(
                              selectedRoute.project_id!,
                              "Dropped from routing inspector",
                              selectedRoute.work_id
                            )
                          )
                        }
                      >
                        Drop
                      </button>
                      {alternateProjects.length > 0 && (
                        <div className="route-reroute-inline">
                          <select
                            value={rerouteTarget}
                            onChange={(e) => setRerouteTarget(e.target.value)}
                            aria-label="Reroute destination project"
                          >
                            {alternateProjects.map((p) => (
                              <option key={p.id} value={p.id}>
                                → {p.id}
                              </option>
                            ))}
                          </select>
                          <button
                            className="mini-btn"
                            disabled={!connectedToRustServer || !rerouteTarget}
                            onClick={() =>
                              runServerAction(async () => {
                                await bridgeApi.rerouteWork(
                                  selectedRoute.project_id!,
                                  selectedRoute.work_id!,
                                  rerouteTarget
                                );
                                showToast(
                                  `Rerouted ${selectedRoute.work_id} → ${rerouteTarget}`
                                );
                              })
                            }
                          >
                            Reroute
                          </button>
                        </div>
                      )}
                    </>
                  )}

                {selectedRoute.project_id &&
                  selectedRoute.work_id &&
                  selectedWorkLive?.status === "active" && (
                    <>
                      <button
                        className="mini-btn green"
                        disabled={!connectedToRustServer}
                        onClick={() =>
                          runServerAction(() =>
                            bridgeApi.complete(
                              selectedRoute.project_id!,
                              selectedRoute.work_id!,
                              `Completed ${selectedRoute.title}.`
                            )
                          )
                        }
                      >
                        Done
                      </button>
                      <button
                        className="mini-btn red"
                        disabled={!connectedToRustServer}
                        onClick={() =>
                          runServerAction(() =>
                            bridgeApi.cancel(
                              selectedRoute.project_id!,
                              "Cancelled from routing inspector",
                              selectedRoute.work_id
                            )
                          )
                        }
                      >
                        Drop
                      </button>
                    </>
                  )}
              </div>
            </div>
          )}

          {routes.length > 0 && !routeDockOpen && !showcaseMode && (
            <button
              className="route-reopen-pill"
              onClick={() => {
                setRouteDockOpen(true);
                setReplayNonce((n) => n + 1);
              }}
            >
              ✦ Route Choices ({routes.length})
            </button>
          )}

          {/* Floating System Reply Toast when assistant speaks while user isn't on Chat tab */}
          {floatingReply && (
            <SystemReplyPopover
              reply={floatingReply}
              laneLabel={formatLaneTag(floatingReply)}
              draft={quickReplyInput}
              onDraftChange={setQuickReplyInput}
              onSubmit={handleSendQuickReply}
              onOpenChat={openChatWindow}
              onDismiss={() => setFloatingReply(null)}
            />
          )}

          {/* Event-Sourced Timeline Scrubber & Slow-Mo Playback Dock (hidden in always-on Live Iso mode) */}
          {!liveIsoMode && (
          <div className="timeline-dock">
            <div className="timeline-top-row">
              <div className="timeline-transport">
                <button
                  type="button"
                  onClick={() => scrubTo(0)}
                  disabled={timelineCursor <= 0}
                  title="Jump to start (step 0)"
                  aria-label="Jump to start (step 0)"
                >
                  ⏮
                </button>
                <button
                  type="button"
                  onClick={stepBack}
                  disabled={timelineCursor <= 0}
                  title="Step back 1 event (←)"
                  aria-label="Step back 1 event"
                >
                  ◀
                </button>
                <button
                  type="button"
                  className={isPlaying && playbackSpeed !== "step" ? "active" : ""}
                  onClick={togglePlayPause}
                  disabled={timelineEvents.length === 0}
                  title="Play / Pause step playback (P)"
                  aria-label="Play or pause step playback"
                >
                  {isPlaying && playbackSpeed !== "step" && bufferedAhead > 0 ? "⏸" : "▶"}
                </button>
                <button
                  type="button"
                  onClick={stepForward}
                  disabled={timelineCursor >= timelineEvents.length}
                  title="Step forward 1 event (→)"
                  aria-label="Step forward 1 event"
                >
                  ▶|
                </button>
              </div>

              <div className="timeline-step-caption">
                {currentStepInfo ? (
                  <>
                    <span
                      className="timeline-step-dot"
                      style={{ background: currentStepInfo.color }}
                    />
                    <strong className="timeline-step-count">
                      {stackBuilderEvents && collapsedBuilderEventCount > 0
                        ? `${displayCursor}/${displayTimeline.length} (#${timelineCursor})`
                        : `${timelineCursor}/${timelineEvents.length}`}
                    </strong>
                    <span
                      className="timeline-step-badge"
                      style={{ background: currentStepInfo.color }}
                    >
                      {currentStepInfo.badge}
                    </span>
                    <span className="timeline-step-detail">{currentStepInfo.detail}</span>
                  </>
                ) : (
                  <span className="timeline-step-detail">
                    Timeline ready · {timelineEvents.length} events · use ←/→ to step or pick speed
                  </span>
                )}
              </div>

              <div className="timeline-speed-group">
                {activeParallelAtCursor.length >= 2 ? (
                  <span
                    className="parallel-badge active"
                    title={`Active concurrently at step #${timelineCursor}: ${activeParallelAtCursor.join(" ∥ ")}`}
                  >
                    ∥ {activeParallelAtCursor.length} PARALLEL
                  </span>
                ) : parallelTimeline.maxParallel >= 2 ? (
                  <span
                    className="parallel-badge"
                    title={`Peak concurrent project builders in this timeline: ${parallelTimeline.maxParallel}×`}
                  >
                    ∥ Peak {parallelTimeline.maxParallel}×
                  </span>
                ) : null}
                {parallelTimeline.tracks.length > 0 && (
                  <button
                    className={`timeline-speed-btn ${showParallelTracks ? "active" : ""}`}
                    onClick={() => setShowParallelTracks((v) => !v)}
                    title="Show/hide per-project parallel swimlane tracks"
                  >
                    Tracks ({parallelTimeline.tracks.length})
                  </button>
                )}
                <button
                  className={`timeline-speed-btn ${stackBuilderEvents ? "active" : ""}`}
                  title={
                    stackBuilderEvents
                      ? "Builder activity stacked for speed & clarity — click to unstack all micro-events"
                      : "Showing all individual builder micro-events — click to stack contiguous runs"
                  }
                  onClick={() => {
                    setStackBuilderEvents((prev) => !prev);
                    setExpandedBuilderStacks({});
                  }}
                >
                  {stackBuilderEvents
                    ? collapsedBuilderEventCount > 0
                      ? `Stacked (${collapsedBuilderEventCount} grouped)`
                      : "Stacked"
                    : "Unstacked"}
                </button>
                {SPEED_OPTIONS.map((opt) => (
                  <button
                    key={opt.id}
                    className={`timeline-speed-btn ${playbackSpeed === opt.id ? "active" : ""}`}
                    title={opt.title}
                    onClick={() => {
                      setPlaybackSpeed(opt.id);
                      if (opt.id === "step") {
                        setIsPlaying(false);
                      } else if (opt.id === "live") {
                        renderAtCursor(timelineRef.current, timelineRef.current.length);
                        lastStepAtRef.current = Date.now();
                        setIsPlaying(true);
                      } else {
                        lastStepAtRef.current = 0;
                        setIsPlaying(true);
                      }
                    }}
                  >
                    {opt.label}
                  </button>
                ))}
                <button
                  className={`timeline-live-btn ${bufferedAhead > 0 ? "behind" : "caught-up"}`}
                  onClick={jumpToLive}
                  disabled={activeRecording ? bufferedAhead === 0 : followState === "following"}
                  title="Jump to the latest event and follow new ones as they arrive"
                >
                  {bufferedAhead > 0 ? `Live (+${bufferedAhead})` : "● Live"}
                </button>
                {!showcaseMode && (
                  <button
                    className={`timeline-speed-btn timeline-archive-btn ${
                      !activeRecording && timelineEvents.length >= 1000 ? "warn" : ""
                    }`}
                    disabled={!connectedToRustServer}
                    onClick={() => setEventArchivesModalOpen(true)}
                    title={
                      archiveState && archiveState.total_archived_events > 0
                        ? `Put older events aside so refreshes stay fast (${timelineEvents.length.toLocaleString()} live · ${archiveState.total_archived_events.toLocaleString()} archived)`
                        : `Put older events aside so refreshing Iso stays fast (${timelineEvents.length.toLocaleString()} live events)`
                    }
                  >
                    {!activeRecording && timelineEvents.length >= 1000
                      ? `Archive · ${(timelineEvents.length / 1000).toFixed(1)}k`
                      : archiveState && archiveState.archive_count > 0
                        ? `Archives (${archiveState.archive_count})`
                        : "Archive"}
                  </button>
                )}
              </div>
            </div>

            {showParallelTracks &&
              parallelTimeline.tracks.length > 0 &&
              timelineEvents.length > 0 && (
                <div className="timeline-swimlanes">
                  {parallelTimeline.tracks.map((tr) => {
                    const total = Math.max(1, timelineEvents.length);
                    const activeSpanAtCursor = tr.spans.find(
                      (sp) => timelineCursor >= sp.startStep && timelineCursor <= sp.endStep
                    );
                    const isWaitingAtCursor = activeSpanAtCursor?.kind === "waiting";
                    const isBusyAtCursor =
                      !isWaitingAtCursor && activeParallelAtCursor.includes(tr.projectId);
                    const playheadPct = Math.min(100, (timelineCursor / total) * 100);
                    return (
                      <div className="swimlane-row" key={tr.projectId}>
                        <button
                          className="swimlane-label"
                          onClick={() => {
                            viewportRef.current?.focusNode(`project:${tr.slotIdx}`);
                            setEventProjectFilter((cur) =>
                              cur === tr.projectId ? "all" : tr.projectId
                            );
                          }}
                          title={`Click to focus ${tr.projectId} on canvas & toggle Events filter`}
                        >
                          <span
                            className="swimlane-dot"
                            style={{ background: tr.color }}
                          />
                          <span className="swimlane-name">{tr.projectId}</span>
                          {isWaitingAtCursor ? (
                            <span
                              className="swimlane-live-pill"
                              style={{ background: "#d97706", color: "#fff" }}
                              title={`Provider backoff: ${
                                activeSpanAtCursor?.backoffReason ?? "waiting for retry"
                              }${
                                activeSpanAtCursor?.backoffAttempt != null
                                  ? activeSpanAtCursor?.backoffMaxAttempts != null
                                    ? ` · attempt ${activeSpanAtCursor.backoffAttempt}/${activeSpanAtCursor.backoffMaxAttempts}`
                                    : ` · attempt ${activeSpanAtCursor.backoffAttempt}`
                                  : ""
                              } · next retry: ${
                                activeSpanAtCursor?.backoffNextRetryAt
                                  ? new Date(activeSpanAtCursor.backoffNextRetryAt).toLocaleTimeString()
                                  : "unknown"
                              }`}
                            >
                              {activeSpanAtCursor?.backoffAttempt != null &&
                              activeSpanAtCursor?.backoffMaxAttempts != null
                                ? `WAIT ${activeSpanAtCursor.backoffAttempt}/${activeSpanAtCursor.backoffMaxAttempts}`
                                : "WAIT"}
                            </span>
                          ) : (
                            isBusyAtCursor && (
                              <span
                                className="swimlane-live-pill"
                                style={{ background: tr.color }}
                              >
                                RUN
                              </span>
                            )
                          )}
                        </button>
                        <div
                          className="swimlane-track"
                          onClick={(e) => {
                            const rect = e.currentTarget.getBoundingClientRect();
                            const ratio = Math.max(
                              0,
                              Math.min(1, (e.clientX - rect.left) / Math.max(1, rect.width))
                            );
                            const step = Math.max(1, Math.round(ratio * total));
                            scrubTo(step);
                          }}
                          title={`Click anywhere on ${tr.projectId}'s track to scrub`}
                        >
                          {parallelTimeline.overlapBands.map((band, bIdx) => {
                            const leftPct = ((band.startStep - 1) / total) * 100;
                            const widthPct = Math.max(
                              1.2,
                              ((band.endStep - band.startStep + 1) / total) * 100
                            );
                            return (
                              <div
                                key={`ov-${bIdx}`}
                                className="swimlane-overlap-band"
                                style={{ left: `${leftPct}%`, width: `${widthPct}%` }}
                                title={`∥ ${band.count} projects running in parallel (#${band.startStep}..#${band.endStep}): ${band.projects.join(" ∥ ")}`}
                              />
                            );
                          })}
                          {tr.spans.map((span, sIdx) => {
                            const leftPct = ((span.startStep - 1) / total) * 100;
                            const widthPct = Math.max(
                              1.5,
                              ((span.endStep - span.startStep + 1) / total) * 100
                            );
                            const isWaitSpan = span.kind === "waiting";
                            return (
                              <div
                                key={`sp-${sIdx}`}
                                className={`swimlane-span ${span.active ? "live" : ""}`}
                                style={{
                                  left: `${leftPct}%`,
                                  width: `${widthPct}%`,
                                  background: isWaitSpan
                                    ? "repeating-linear-gradient(45deg, #f59e0b, #f59e0b 4px, #d97706 4px, #d97706 8px)"
                                    : tr.color,
                                }}
                                title={
                                  isWaitSpan
                                    ? `${tr.projectId} waiting on provider backoff (#${span.startStep}..#${span.endStep}): ${span.backoffReason ?? "retry wait"} · next retry: ${
                                        span.backoffNextRetryAt
                                          ? new Date(span.backoffNextRetryAt).toLocaleTimeString()
                                          : "unknown"
                                      }`
                                    : `${tr.projectId} active builder (#${span.startStep}..#${span.endStep})`
                                }
                              />
                            );
                          })}
                          {tr.milestones.map((m, mIdx) => {
                            const leftPct = ((m.step - 0.5) / total) * 100;
                            return (
                              <button
                                key={`ms-${mIdx}`}
                                className={`swimlane-pip kind-${m.kind}`}
                                style={{ left: `${leftPct}%`, background: m.color }}
                                title={`${tr.projectId} · ${m.label}`}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  scrubTo(m.step);
                                }}
                              />
                            );
                          })}
                          <div
                            className="swimlane-playhead"
                            style={{ left: `${playheadPct}%` }}
                          />
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}

            {displayTimeline.length > 0 && (
              <div className="timeline-track-row">
                <input
                  type="range"
                  className="timeline-slider"
                  min={0}
                  max={displayTimeline.length}
                  value={displayCursor}
                  onChange={(e) => scrubToDisplayIndex(Number(e.target.value))}
                  aria-label="Scrub event timeline"
                  aria-valuemin={0}
                  aria-valuemax={displayTimeline.length}
                  aria-valuenow={displayCursor}
                  aria-valuetext={
                    currentStepInfo
                      ? `Step ${displayCursor} of ${displayTimeline.length}: ${currentStepInfo.badge}${currentStepInfo.detail ? ` — ${currentStepInfo.detail}` : ""}`
                      : `Timeline start, 0 of ${displayTimeline.length}`
                  }
                />
                <div className="timeline-ticks" aria-hidden="true">
                  {sampledTicks.map(({ item, displayIdx }) => {
                    const isCurrent = displayIdx === displayCursor;
                    const isFuture = displayIdx > displayCursor;
                    return (
                      <button
                        key={`tick-${item.key}`}
                        type="button"
                        tabIndex={-1}
                        className={`timeline-tick ${isCurrent ? "current" : ""} ${isFuture ? "future" : ""}`}
                        style={{ background: item.color }}
                        title={
                          item.isStack
                            ? `Stack #${item.startStep}..#${item.endStep} (${item.count} builder events): ${item.badge}${item.detail ? ` — ${item.detail}` : ""}`
                            : `Step #${item.endStep}/${timelineEvents.length}: ${item.badge}${item.detail ? ` — ${item.detail}` : ""}`
                        }
                        onClick={() => scrubTo(item.endStep)}
                      />
                    );
                  })}
                </div>
              </div>
            )}
          </div>
          )}

        </div>
        )}

        {!showcaseMode && !liveIsoMode && activeView !== "factory" && (
          <main className="wb-view-container">
            {activeView === "inbox" && (
              <ExecutionInboxView
                inbox={executionInbox}
                loading={inboxLoading}
                connected={connectedToRustServer}
                error={inboxError}
                onRefresh={() => void refreshExecutionInbox()}
                onFocusIsoNode={focusIsoFromAnywhere}
                onOpenWorkItem={openWorkItemView}
                onInspectBuilding={(bid, initialTab) =>
                  openBuildingDebugger(bid, initialTab ?? "debug")
                }
                onOpenChat={(dest, replyCtx) => {
                  if (dest) setActiveChatDestination(dest);
                  setChatReplyTarget(replyCtx ?? null);
                  setActiveView("factory");
                  openChatWindow();
                  window.setTimeout(() => chatInputRef.current?.focus({ preventScroll: true }), 80);
                }}
                onOpenResources={() => {
                  setActiveView("resources");
                  void refreshCapacityReport(true);
                }}
                onOpenBrowserHandoff={(sid) => {
                  if (sid) setActiveHandoffId(sid);
                }}
                onOpenSyncConflicts={() => setSyncConflictsModalOpen(true)}
                onOpenClusterReconcile={(strategy) =>
                  void handleReconcileCluster(strategy ?? "backup_and_adopt_leader")
                }
                onNotify={(msg, isErr) => showToast(msg, isErr)}
                onOpenProductSpec={openProductSpec}
                onPromptResolved={settleQuestionPrompt}
                filter={inboxFilter}
                onFilterChange={setInboxFilter}
                viewMode={inboxLayout}
                onViewModeChange={setInboxLayout}
                projects={inboxProjects}
                projectFilter={inboxProject}
                onProjectFilterChange={setInboxProject}
                searchQuery={inboxQuery}
                onSearchQueryChange={setInboxQuery}
              />
            )}

            {activeView === "work" && (
              <WorkItemsView
                initialSelection={selectedWorkItem}
                onSelectionChange={setSelectedWorkItem}
                clusterMachines={capacityReport?.machines ?? []}
                nodeLabelMap={nodeLabelMap}
                workbenchEpoch={workbenchEpoch}
                onOpenFileDiff={(pid, p) => void openFileVisualDiff(pid, p)}
                onTraceMessage={openMessageTrace}
                onFocusIsoNode={focusIsoFromAnywhere}
                onNotify={(msg, isErr) => showToast(msg, isErr)}
              />
            )}

            {activeView === "resources" && (
              <ClusterCapacityView
                report={capacityReport}
                loading={capacityLoading}
                onRefresh={(force) => void refreshCapacityReport(Boolean(force))}
                onFocusIsoNode={focusIsoFromAnywhere}
                onInspectBuilding={(bid) => openBuildingDebugger(bid, "debug")}
                onOpenWorkItem={openWorkItemView}
              />
            )}

            {activeView === "context" && (
              <ContextTransparencyView
                projects={globalContext.projects}
                workbenchEpoch={workbenchEpoch}
                contextsEditorNode={contextsPanelElement}
                mode={contextViewMode}
                onModeChange={setContextViewMode}
                pendingSpecChanges={pendingSpecPromptIds.length}
                productSpecNode={
                  <ProductSpecPanel
                    projects={globalContext.projects}
                    projectId={productSpecProjectId}
                    onSelectProject={setProductSpecProjectId}
                    refreshKey={pendingSpecPromptIds.join(",")}
                    onInboxChanged={() => void refreshExecutionInbox()}
                    onPromptResolved={settleQuestionPrompt}
                  />
                }
              />
            )}

            {activeView === "automation" && (
              <div className="wb-fullscreen-view">
                <header className="wb-view-header">
                  <div>
                    <h2>Automation · Goals, Schedules &amp; Agent Hall</h2>
                    <p className="wb-muted">
                      Manage autonomous goals, recurring schedules, and hand-tailored vs PM-created
                      Agent Hall personas (including multi-model Human Triers).
                    </p>
                  </div>
                  <div className="wb-subtabs inline">
                    <button
                      type="button"
                      className={automationSubTab === "goals" ? "active" : ""}
                      onClick={() => {
                        setAutomationSubTab("goals");
                        setGoalsRefreshNonce((n) => n + 1);
                      }}
                    >
                      Goals ({goalsHydrated ? activeGoalsCount : "—"})
                    </button>
                    <button
                      type="button"
                      className={automationSubTab === "schedules" ? "active" : ""}
                      onClick={() => {
                        setAutomationSubTab("schedules");
                        setSchedulesRefreshNonce((n) => n + 1);
                      }}
                    >
                      Schedules ({schedulesHydrated ? armedSchedulesCount : "—"})
                    </button>
                    <button
                      type="button"
                      className={automationSubTab === "agents" ? "active" : ""}
                      onClick={() => {
                        setAutomationSubTab("agents");
                        setSchedulesRefreshNonce((n) => n + 1);
                      }}
                    >
                      Agent Hall
                    </button>
                  </div>
                </header>
                <div className="wb-view-scroll">
                  {automationSubTab === "goals" ? (
                    <GoalsPanel
                      connected={connectedToRustServer}
                      projects={globalContext.projects}
                      refreshVersion={goalsRefreshNonce}
                      onFocusGoalDirectorOnMap={() => focusIsoFromAnywhere("goal_director")}
                      onToast={showToast}
                      onOverviewChanged={applyGoalsOverviewState}
                    />
                  ) : automationSubTab === "agents" ? (
                    <AgentHallPanel
                      connected={connectedToRustServer}
                      projects={globalContext.projects}
                      refreshVersion={schedulesRefreshNonce}
                      onFocusAgentHallOnMap={() => focusIsoFromAnywhere("agent_hall")}
                      onOpenForgeDeck={openAgentHallDeck}
                      onToast={showToast}
                    />
                  ) : (
                    <SchedulerPanel
                      connected={connectedToRustServer}
                      projects={globalContext.projects}
                      initialTasks={scheduledTasks}
                      refreshVersion={schedulesRefreshNonce}
                      onFocusSchedulerOnMap={() => focusIsoFromAnywhere("scheduler")}
                      onToast={showToast}
                      onTasksChanged={(nextTasks) => {
                        setScheduledTasks(nextTasks);
                        setSchedulesHydrated(true);
                      }}
                    />
                  )}
                </div>
              </div>
            )}

            {activeView === "time_travel" && (
              <TimeTravelView
                snapshot={timeTravelSnapshot}
                cursor={timelineCursor}
                totalEvents={timelineEvents.length}
                hydrating={!snapshotHydrated && !activeRecording && !showcaseMode}
                nodeLabelMap={nodeLabelMap}
                isRecordingReplay={Boolean(activeRecording)}
                recordingName={activeRecording?.name ?? null}
                savedSnapshots={profilesCatalog?.snapshots ?? []}
                followState={followState}
                onSeekCursor={scrubTo}
                onJumpToLive={jumpToLive}
                onRefreshProfiles={() => {
                  void bridgeApi
                    .listProfiles()
                    .then((res) => setProfilesCatalog(res.catalog))
                    .catch(() => {});
                }}
                onNotify={(msg, isErr) => showToast(msg, isErr)}
                onDetach={() => detachPanel("time_travel")}
                recordingsNode={
                  <div className="wb-recordings-embedded">
                    <div className="wb-btn-row" style={{ marginBottom: 8, flexWrap: "wrap", gap: 6 }}>
                      <button
                        type="button"
                        className={`btn-secondary-sm ${
                          !activeRecording && timelineEvents.length >= 1000 ? "warn" : ""
                        }`}
                        disabled={!connectedToRustServer}
                        onClick={() => setEventArchivesModalOpen(true)}
                        title="Open Iso Event Archive to put older events aside or replay archived slices"
                      >
                        Event Archives
                        {archiveState && archiveState.archive_count > 0
                          ? ` (${archiveState.archive_count})`
                          : ""}
                      </button>
                      <button
                        type="button"
                        className="btn-secondary-sm"
                        disabled={!connectedToRustServer}
                        onClick={() => void refreshSavedRecordings()}
                      >
                        ↻ Refresh ({savedRecordings.length})
                      </button>
                      <button
                        type="button"
                        className="btn-secondary-sm"
                        disabled={!connectedToRustServer}
                        title="Generate a fresh Remote Machine Worker walkthrough recording"
                        onClick={() =>
                          runServerAction(async () => {
                            const res = await bridgeApi.saveRemoteWorkerWalkthrough();
                            await refreshSavedRecordings();
                            showToast(`Saved "${res.recording.name}"`);
                          })
                        }
                      >
                        + Remote Worker Demo
                      </button>
                    </div>
                    <div style={{ display: "flex", gap: 6, marginBottom: 10 }}>
                      <input
                        type="text"
                        value={recordingNameDraft}
                        onChange={(e) => setRecordingNameDraft(e.target.value)}
                        placeholder="Optional run title (e.g. peer cluster test)…"
                        style={{
                          flex: 1,
                          fontSize: 12,
                          padding: "5px 8px",
                          borderRadius: 6,
                          border: "1px solid #cbd5e1",
                          background: "#fff",
                        }}
                      />
                      <button
                        type="button"
                        className="btn-primary-sm"
                        disabled={!connectedToRustServer || savingRecording}
                        onClick={() => void saveLiveRunToLibrary(recordingNameDraft)}
                      >
                        {savingRecording ? "Saving…" : "Save Current Run"}
                      </button>
                    </div>
                    {activeRecording && (
                      <div
                        style={{
                          marginBottom: 10,
                          padding: "6px 10px",
                          borderRadius: 6,
                          background: "#ecfeff",
                          border: "1px solid #a5f3fc",
                          display: "flex",
                          justifyContent: "space-between",
                          alignItems: "center",
                          gap: 8,
                          fontSize: 12,
                        }}
                      >
                        <span>
                          Replaying: <strong>{activeRecording.name}</strong>
                        </span>
                        <button
                          type="button"
                          className="btn-secondary-sm"
                          onClick={() => void exitRecordingReplay()}
                        >
                          Back to Live
                        </button>
                      </div>
                    )}
                    {savedRecordings.length === 0 ? (
                      <div className="wb-section-box" style={{ fontSize: 12, color: "#64748b" }}>
                        No saved runs yet. Click <strong>Save Current Run</strong> to snapshot your
                        live session, or click <strong>+ Remote Worker Demo</strong> to inspect a
                        remote machine worker run in Viz.
                      </div>
                    ) : (
                      <div className="wb-inbox-grid">
                        {savedRecordings.map((rec) => {
                          const isReplaying = activeRecording?.id === rec.id;
                          const isArmed = armedDeleteRecId === rec.id;
                          const exactDate = new Date(rec.recorded_at_unix_ms).toLocaleString();
                          const sizeKb = Math.max(1, Math.round(rec.size_bytes / 1024));
                          return (
                            <div
                              key={rec.id}
                              className="wb-section-box"
                              style={{
                                borderColor: isReplaying ? "#0891b2" : undefined,
                                background: isReplaying ? "#f0fdfa" : undefined,
                              }}
                            >
                              <div className="wb-iv-head">
                                <strong>{rec.name}</strong>
                                <div style={{ display: "flex", gap: 4, flexWrap: "wrap" }}>
                                  {isReplaying && (
                                    <span
                                      className="wb-pill-muted"
                                      style={{ background: "#0891b2", color: "#fff" }}
                                    >
                                      REPLAYING
                                    </span>
                                  )}
                                  {rec.has_remote_worker && (
                                    <span
                                      className="wb-pill-muted"
                                      style={{ background: "#ccfbf1", color: "#0f766e" }}
                                    >
                                      REMOTE WORKER
                                    </span>
                                  )}
                                  <span className="wb-pill-muted">{rec.event_count} ev</span>
                                  <span className="wb-pill-muted">
                                    {Math.max(1, Math.round(rec.duration_ms / 1000))}s
                                  </span>
                                  <span className="wb-pill-muted">{sizeKb} KB</span>
                                  {(rec.total_tokens ?? 0) > 0 && (
                                    <span
                                      className="wb-pill-muted"
                                      style={{ background: "#e0f2fe", color: "#0369a1", fontWeight: 700 }}
                                      title={`Total: ${formatExactTokens(rec.total_tokens ?? 0)} tokens (${formatExactTokens(rec.total_input_tokens ?? 0)} in / ${formatExactTokens(rec.total_output_tokens ?? 0)} out${(rec.total_cached_input_tokens ?? 0) > 0 ? ` · ${formatExactTokens(rec.total_cached_input_tokens ?? 0)} cached` : ""})`}
                                    >
                                      Σ {formatCompactTokens(rec.total_tokens ?? 0)} tok
                                    </span>
                                  )}
                                </div>
                              </div>
                              <div className="wb-meta-xs" title={exactDate}>
                                {formatRecordingAge(rec.recorded_at_unix_ms)} · {exactDate}
                                {rec.model ? ` · ${rec.model}` : ""}
                                {rec.source ? ` · ${rec.source}` : ""}
                              </div>
                              {rec.description && <p style={{ marginTop: 4 }}>{rec.description}</p>}
                              <div className="wb-btn-row" style={{ marginTop: 8, flexWrap: "wrap", gap: 6 }}>
                                <button
                                  type="button"
                                  className="btn-primary-sm"
                                  disabled={loadingRecordingId === rec.id}
                                  onClick={() => void loadSavedRecordingById(rec.id)}
                                >
                                  {loadingRecordingId === rec.id
                                    ? "Loading…"
                                    : isReplaying
                                      ? "↺ Replay"
                                      : "▶ Load & Inspect"}
                                </button>
                                <button
                                  type="button"
                                  className="btn-secondary-sm"
                                  disabled={loadingRecordingId === rec.id}
                                  onClick={() =>
                                    void loadSavedRecordingById(rec.id, {
                                      autoPlay: false,
                                      startAtEnd: true,
                                    })
                                  }
                                >
                                  Final State
                                </button>
                                <button
                                  type="button"
                                  className="btn-secondary-sm"
                                  onClick={() => void downloadRecordingJson(rec.id)}
                                  title="Download this recording as a .json file"
                                >
                                  ⬇ JSON
                                </button>
                                {!isArmed ? (
                                  <button
                                    type="button"
                                    className="btn-secondary-sm"
                                    style={{ marginLeft: "auto", color: "#b91c1c" }}
                                    onClick={() => setArmedDeleteRecId(rec.id)}
                                    title="Permanently delete this recording file from disk"
                                  >
                                    Delete
                                  </button>
                                ) : (
                                  <div style={{ marginLeft: "auto", display: "flex", gap: 4 }}>
                                    <button
                                      type="button"
                                      className="btn-secondary-sm"
                                      style={{
                                        background: "#dc2626",
                                        color: "#fff",
                                        borderColor: "#b91c1c",
                                      }}
                                      onClick={() =>
                                        runServerAction(async () => {
                                          await bridgeApi.deleteRecording(rec.id);
                                          setArmedDeleteRecId(null);
                                          if (activeRecordingRef.current?.id === rec.id) {
                                            await exitRecordingReplay();
                                          }
                                          await refreshSavedRecordings();
                                          showToast(`Permanently deleted "${rec.name}"`);
                                        })
                                      }
                                    >
                                      Confirm Delete
                                    </button>
                                    <button
                                      type="button"
                                      className="btn-secondary-sm"
                                      onClick={() => setArmedDeleteRecId(null)}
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
                  </div>
                }
              />
            )}
          </main>
        )}

        {dockSheetVisible && (
          <div className="studio-drawer-scrim" aria-hidden="true" onClick={closeDockSheet} />
        )}
        {showSideDock && (
          <aside
            ref={dockRef}
            className="studio-drawer"
            style={showcaseMode ? undefined : { width: clampDockWidth(dockWidth) }}
            {...(dockSheetVisible
              ? { role: "dialog", "aria-label": "Execution Dock", tabIndex: -1 }
              : { role: "complementary", "aria-label": "Execution Dock" })}
          >
            {!showcaseMode && (
              <div
                className="studio-resize-handle"
                onPointerDown={startDockResize}
                title="Drag to resize execution dock"
              />
            )}
            <div className="studio-header">
              <h2>
                Execution Dock
                {activeRecording ? " (Replay)" : runtimeMode.kind === "simulation" ? " (Sim)" : ""}
              </h2>
              <div className="row" style={{ gap: 4 }}>
                {!showcaseMode &&
                  (tab === "chat" ||
                    tab === "debugger" ||
                    tab === "trace" ||
                    tab === "stacks" ||
                    tab === "builder" ||
                    tab === "ops" ||
                    tab === "events") && (
                    <button
                      type="button"
                      className="pill-btn"
                      onClick={() => detachPanel(tab)}
                      title="Detach this panel into a floating resizable window"
                    >
                      ⧉ Detach
                    </button>
                  )}
                {!showcaseMode && (
                  <button
                    type="button"
                    className="pill-btn"
                    onClick={() => (dockIsSheet ? closeDockSheet() : setStudioOpen(false))}
                    title="Collapse dock"
                    aria-label="Collapse execution dock"
                  >
                    ✕
                  </button>
                )}
              </div>
            </div>

            <div className="studio-tabs">
              <button className={tab === "chat" ? "active" : ""} onClick={openChatWindow}>
                Chat ({chatMessages.length})
                {unreadReplies > 0 && <span className="unread-dot">{unreadReplies}</span>}
              </button>
              <button
                className={tab === "debugger" ? "active" : ""}
                onClick={() => setTab("debugger")}
              >
                Debug
              </button>
              <button
                className={tab === "trace" ? "active" : ""}
                onClick={() => setTab("trace")}
              >
                Trace{traceHighlight ? " ★" : ""}
              </button>
              <button
                className={tab === "stacks" ? "active" : ""}
                onClick={() => setTab("stacks")}
              >
                Stacks ({totalOpenTodos})
              </button>
              <button
                className={tab === "builder" ? "active" : ""}
                onClick={() => setTab("builder")}
              >
                Builders ({builderEventCountAtCursor})
              </button>
              <button className={tab === "ops" ? "active" : ""} onClick={() => setTab("ops")}>
                Ops ({opsRuns.length})
                {opsRuns.some((r) => r.status === "running") && (
                  <span className="ops-live-tab-dot" title="Ops code streaming live" />
                )}
              </button>
              <button
                className={tab === "events" ? "active" : ""}
                onClick={() => setTab("events")}
              >
                Events ({timelineEvents.length})
              </button>
            </div>

            {tab === "chat" ? (
              detachedPanels.chat.open && !showcaseMode ? (
                <div className="studio-body">
                  {renderDetachedPlaceholder("chat", "Chat")}
                </div>
              ) : (
              <div className="chat-shell">
                {!liveUi && (
                  <div style={{ padding: 10 }}>
                    <div className="offline-banner">
                      <strong>Native Rust pipeline offline (:4177)</strong>
                      <code>cargo run -p anvil-viz-server</code>
                    </div>
                  </div>
                )}

                {connectedToRustServer && llmStatus && !llmStatus.configured && (
                  <div style={{ padding: 10 }}>
                    <div className="error-banner">
                      <strong>Real LLM unconfigured:</strong>{" "}
                      {llmStatus.error ?? "Set OPENAI_API_KEY or sign in via ~/.codex/auth.json"}
                    </div>
                  </div>
                )}

                {actionError && (
                  <div style={{ padding: "8px 10px 0" }}>
                    <div className="error-banner">{actionError}</div>
                  </div>
                )}

                {simStatus?.running && (
                  <div className="live-sim-banner">
                    <span>
                      <strong>
                        LIVE SIM · Act {simStatus.act}/{simStatus.total_acts}
                      </strong>{" "}
                      — {simStatus.phase}
                    </span>
                    <button className="mini-btn" onClick={() => void handleStopLiveSim()}>
                      Stop
                    </button>
                  </div>
                )}

                <div className="chat-stack-bar">
                  <div className="chat-stack-bar-row">
                    <select
                      className="chat-stack-select"
                      value={activeChatDestination}
                      onChange={(e) => setActiveChatDestination(e.target.value)}
                      aria-label="Active chat stack"
                      title="Switch between isolated chat stacks. Agents only read the active chat stack tail; older chats stay durably archived and searchable."
                    >
                      {availableChatStacks.map((st) => (
                        <option key={st.destination} value={st.destination}>
                          {st.title} ({st.messageCount})
                        </option>
                      ))}
                    </select>
                    <button
                      type="button"
                      className="mini-btn chat-new-btn"
                      disabled={!connectedToRustServer || creatingChat}
                      onClick={() => void handleCreateNewChat()}
                      title="Start a fresh isolated chat stack. Agents won't confuse older chats with this conversation; older chats remain searchable via the chat-archive capability."
                    >
                      {creatingChat ? "Starting…" : "+ New Chat"}
                    </button>
                    <button
                      type="button"
                      className={`mini-btn ${archiveSearchOpen ? "active" : ""}`}
                      onClick={() => setArchiveSearchOpen((v) => !v)}
                      title="Full-text search across all persisted chat stacks (FTS5 archive)"
                    >
                      Archive
                    </button>
                  </div>

                  {archiveSearchOpen && (
                    <div className="chat-archive-drawer">
                      <form
                        className="chat-archive-search-form"
                        onSubmit={(e) => void handleSearchChatArchive(e)}
                      >
                        <input
                          type="text"
                          className="chat-archive-input"
                          value={archiveSearchQuery}
                          onChange={(e) => setArchiveSearchQuery(e.target.value)}
                          placeholder="Search past chats (FTS5 keywords, files, decisions)…"
                        />
                        <button
                          type="submit"
                          className="mini-btn"
                          disabled={!connectedToRustServer || archiveSearchLoading}
                        >
                          {archiveSearchLoading ? "…" : "Search"}
                        </button>
                      </form>
                      {archiveSearchSubmitted !== null && (
                        <div className="chat-archive-results">
                          {archiveSearchHits.length === 0 ? (
                            <div className="chat-archive-empty">
                              No archived messages matched "{archiveSearchSubmitted}".
                            </div>
                          ) : (
                            archiveSearchHits.map((hit) => {
                              const stackEntry = availableChatStacks.find(
                                (s) => s.destination === hit.destination
                              );
                              return (
                                <div
                                  key={`${hit.destination}-${hit.seq}`}
                                  className="chat-archive-hit"
                                >
                                  <div className="chat-archive-hit-head">
                                    <span className="chat-archive-stack-pill">
                                      {formatChatStackLabel(hit.destination, stackEntry?.title)}
                                    </span>
                                    <span className="chat-archive-hit-meta">
                                      {hit.sender} · #{hit.seq}
                                    </span>
                                    <button
                                      type="button"
                                      className="chat-archive-jump-btn"
                                      onClick={() => {
                                        setActiveChatDestination(hit.destination);
                                        setArchiveSearchOpen(false);
                                      }}
                                    >
                                      Open chat →
                                    </button>
                                  </div>
                                  <div className="chat-archive-hit-snippet">
                                    {hit.snippet || hit.content.slice(0, 180)}
                                  </div>
                                </div>
                              );
                            })
                          )}
                        </div>
                      )}
                    </div>
                  )}
                </div>

                <div
                  ref={chatMessagesRef}
                  className="chat-messages"
                  onScroll={handleDockedChatScroll}
                >
                  <div ref={chatMessagesContentRef} className="chat-messages-inner">
                  {visibleChatMessages.length === 0 ? (
                    <div className="chat-empty">
                      {activeChatDestination !== "local_chat" ? (
                        <>
                          <strong>
                            Fresh Chat Stack ({formatChatStackLabel(activeChatDestination)})
                          </strong>
                          <br />
                          This chat starts with a clean conversation tail so agents won&apos;t
                          confuse earlier threads with your current request. Previous chats are
                          never deleted — search them anytime via <strong>Archive</strong> above, or
                          attach the <code>chat-archive</code> Process Context to any Specialist
                          Agent (and <code>General Q</code> / <code>Lookback ?</code> already have{" "}
                          <code>search_past_chats</code>).
                        </>
                      ) : (
                        <>
                          <strong>
                            {daemonAttached
                              ? "Live Daemon Chat (Studio Client)"
                              : "Live Chat Window"}
                          </strong>
                          <br />
                          {daemonAttached ? (
                            <>
                              Connected as the <code>STUDIO</code> client to{" "}
                              <code>anvil-agentd</code> (
                              <code>{daemonHealth?.node.label ?? "daemon"}</code>). Messages sent
                              here get stamped with a <code>STUDIO</code> thumbprint, and messages
                              sent from <code>CLI</code>, <code>TUI</code>, or <code>MOBILE</code>{" "}
                              stream in live with their own thumbprints too.
                            </>
                          ) : (
                            <>
                              Every message you send enters <code>MessageIngress</code>, coalesces
                              in the Burst Crate, and gets routed by the real LLM. Whenever the
                              system needs clarification (like asking what to name a new project),
                              answers a <code>Q</code> question, or confirms queued tasks, it
                              replies right here — and your follow-up uses full chat history.
                            </>
                          )}
                        </>
                      )}
                    </div>
                  ) : (
                    <>
                    {chatWindow.hiddenOlderCount > 0 && (
                      <div className="dock-window-bar chat-older-bar" data-testid="chat-older-bar">
                        <span className="dock-window-meta">
                          Showing latest {chatWindow.visible.length} of {chatWindow.totalCount} messages
                        </span>
                        <div className="dock-window-actions">
                          <button
                            type="button"
                            className="mini-btn"
                            onClick={() => handleLoadOlderChatMessages("docked")}
                          >
                            Load {chatWindow.nextPageIncrement} older ({chatWindow.hiddenOlderCount} hidden)
                          </button>
                          {chatMessageLimit > DEFAULT_CHAT_MESSAGE_WINDOW && (
                            <button
                              type="button"
                              className="mini-btn"
                              onClick={() => handleResetChatWindow("docked")}
                            >
                              Latest {DEFAULT_CHAT_MESSAGE_WINDOW}
                            </button>
                          )}
                        </div>
                      </div>
                    )}
                    {chatWindow.visible.map((m) => {
                      const isAssistant = m.sender === "assistant";
                      const isClarify =
                        isAssistant &&
                        (m.lane === "unsure" ||
                          m.lane === "bus_clarify" ||
                          Boolean(m.requires_reply));
                      const linkedRoute = isAssistant
                        ? (m.batch_id
                            ? routesLookup.byId.get(`bus_out_${m.batch_id}`)
                            : undefined) ??
                          (m.burst_id
                            ? routesLookup.byBurstId.get(m.burst_id)
                            : undefined)
                        : undefined;
                      return (
                        <div
                          key={`${m.id}-${m.seq}`}
                          id={`studio-chat-msg-${m.id}`}
                          className={`chat-row ${isAssistant ? "assistant" : "user"} ${
                            isClarify ? "clarify" : ""
                          }${highlightedChatMsgId === m.id ? " is-highlighted" : ""}`}
                          data-chat={`${isAssistant ? "a" : "m"}${m.seq}`}
                          data-delivery={m.delivery_mode ?? undefined}
                        >
                          <div className="chat-meta">
                            {isAssistant ? (
                              <>
                                <span className={`chat-lane-tag ${m.lane ?? ""}`}>
                                  {formatLaneTag(m)}
                                </span>
                                {m.item_kinds?.map((kind) => (
                                  <span
                                    key={kind}
                                    className={`chat-kind-tag ${kind}`}
                                    title={`Outbound item kind: ${kind}`}
                                  >
                                    {kind === "progress_report" ? "PROGRESS" : kind.toUpperCase()}
                                  </span>
                                ))}
                                <span>a{m.seq}</span>
                                {m.telemetry && (
                                  <span
                                    className="chat-telemetry-chip"
                                    title={`queue=${m.telemetry.queue_wait_ms}ms · verify=${m.telemetry.verify_ms}ms · model=${m.telemetry.model_ms}ms · widgets=${m.telemetry.widgets_emitted ?? 0}`}
                                  >
                                    {m.telemetry.model_ms === 0
                                      ? "0ms LLM"
                                      : `${m.telemetry.model_ms}ms LLM`}
                                  </span>
                                )}
                                {m.requires_reply && !showcaseMode && (
                                  <button
                                    type="button"
                                    className="chat-route-link"
                                    onClick={() => {
                                      setChatReplyTarget(buildStudioReplyContextFromMsg(m));
                                      chatInputRef.current?.focus({ preventScroll: true });
                                    }}
                                    title="Reply directly to this question with routing metadata"
                                  >
                                    ↩ reply
                                  </button>
                                )}
                                {linkedRoute && (
                                  <button
                                    className="chat-route-link"
                                    onClick={() => handleSelectRoute(linkedRoute.id)}
                                  >
                                    show route →
                                  </button>
                                )}
                              </>
                            ) : (
                              <>
                                <span>you · m{m.seq}</span>
                                {m.source_surface && (
                                  <span
                                    className={`chat-thumbprint-badge surface-${m.source_surface.toLowerCase()}`}
                                    title={`Client thumbprint: ${m.source_surface}${m.origin_node ? ` · daemon node: ${m.origin_node}` : ""}`}
                                  >
                                    ◎ {m.source_surface.toUpperCase()}
                                  </span>
                                )}
                                {m.origin_node && m.origin_node !== "local" && (
                                  <span
                                    className="chat-node-chip"
                                    title={`Origin daemon node: ${m.origin_node}`}
                                  >
                                    {m.origin_node.length > 12
                                      ? m.origin_node.slice(0, 12)
                                      : m.origin_node}
                                  </span>
                                )}
                                {!showcaseMode && (
                                  <button
                                    type="button"
                                    className={`chat-route-link ${
                                      traceHighlight?.messageId === m.id ? "active" : ""
                                    }`}
                                    onClick={() => openMessageTrace(m.id)}
                                    title="Trace everything this message caused across the factory"
                                  >
                                    {traceHighlight?.messageId === m.id
                                      ? "★ tracing"
                                      : "trace →"}
                                  </button>
                                )}
                              </>
                            )}
                          </div>
                          {!isAssistant && m.reply_context && (
                            <div
                              className={`chat-reply-ref ${
                                m.reply_context.reply_to_message_id ? "is-clickable" : ""
                              }`}
                              onClick={() => {
                                if (m.reply_context?.reply_to_message_id) {
                                  jumpToStudioChatMessage(m.reply_context.reply_to_message_id);
                                }
                              }}
                              title={
                                m.reply_context.question_preview ||
                                m.reply_context.question_title ||
                                "Answered question"
                              }
                            >
                              <span className="chat-reply-ref-arrow" aria-hidden="true">
                                ↩
                              </span>
                              {m.reply_context.project_id && (
                                <span className="chat-reply-ref-project">
                                  {m.reply_context.project_id}
                                </span>
                              )}
                              {m.reply_context.question_title && (
                                <span className="chat-reply-ref-title">
                                  {m.reply_context.question_title}
                                </span>
                              )}
                              {m.reply_context.question_preview &&
                                m.reply_context.question_preview !==
                                  m.reply_context.question_title && (
                                  <span className="chat-reply-ref-preview">
                                    {m.reply_context.question_preview}
                                  </span>
                                )}
                            </div>
                          )}
                          <div className="chat-bubble">
                            {isAssistant ? (
                              <>
                                <ChatMarkdown content={m.content} />
                                {!textFallbackPreview && m.widgets && m.widgets.length > 0 && (
                                  <ChatWidgetList
                                    widgets={m.widgets}
                                    liveGoalDispatchStatuses={liveGoalDispatchStatuses}
                                    liveQuestionPrompts={liveQuestionPrompts}
                                    onVetoGoalDispatch={async (dispatchId) => {
                                      await bridgeApi.vetoGoalDispatch(
                                        dispatchId,
                                        "Stopped from Studio chat card"
                                      );
                                      setGoalsRefreshNonce((n) => n + 1);
                                      showToast("Stopped Goal Director run before dispatch");
                                    }}
                                    onExecuteGoalDispatchNow={async (dispatchId) => {
                                      await bridgeApi.executeGoalDispatchNow(dispatchId);
                                      setGoalsRefreshNonce((n) => n + 1);
                                      showToast("Started Goal Director run immediately");
                                    }}
                                    onAnswerQuestion={async (
                                      promptId: string,
                                      answers: QuestionAnswer[]
                                    ) => {
                                      const res = await bridgeApi.answerQuestion(
                                        promptId,
                                        answers,
                                        m.destination ?? activeChatDestination
                                      );
                                      if (res?.prompt) {
                                        const parsed = parseQuestionPromptObject(res.prompt);
                                        if (parsed) {
                                          setLocalQuestionPromptOverrides((prev) => ({
                                            ...prev,
                                            [parsed.prompt_id]: parsed,
                                          }));
                                        }
                                      }
                                      showToast("Answer submitted");
                                    }}
                                    onDismissQuestion={async (
                                      promptId: string,
                                      reason?: string
                                    ) => {
                                      const res = await bridgeApi.dismissQuestion(
                                        promptId,
                                        reason
                                      );
                                      if (res?.prompt) {
                                        const parsed = parseQuestionPromptObject(res.prompt);
                                        if (parsed) {
                                          setLocalQuestionPromptOverrides((prev) => ({
                                            ...prev,
                                            [parsed.prompt_id]: parsed,
                                          }));
                                        }
                                      }
                                      showToast("Question dismissed");
                                    }}
                                    onSpecChangeResolved={(prompt) => {
                                      settleQuestionPrompt(prompt);
                                      void refreshExecutionInbox();
                                    }}
                                    onOpenProductSpec={openProductSpec}
                                    onOpenWorkItem={openWorkItemView}
                                  />
                                )}
                              </>
                            ) : (
                              m.content
                            )}
                          </div>
                        </div>
                      );
                    })}
                    </>
                  )}

                  {chatProcessingFailures
                    .filter((f) => f.destination === activeChatDestination)
                    .map((failure) => (
                      <div
                        key={`proc-err-${failure.message_id}`}
                        style={{
                          margin: "8px 0",
                          padding: "10px 12px",
                          borderRadius: 8,
                          background: "#fef2f2",
                          border: "1px solid #fca5a5",
                          color: "#991b1b",
                          fontSize: 12,
                          display: "flex",
                          flexDirection: "column",
                          gap: 6,
                        }}
                      >
                        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8 }}>
                          <strong>
                            Processing failed at {failure.stage.replace(/_/g, " ")}
                          </strong>
                          {failure.retryable && (
                            <button
                              type="button"
                              className="mini-btn"
                              disabled={
                                Boolean(activeRecording) ||
                                failure.retrying ||
                                retryingMessageId === failure.message_id
                              }
                              onClick={() => void handleRetryFailedMessage(failure)}
                              style={{ background: "#fff", borderColor: "#dc2626", color: "#991b1b", fontWeight: 600 }}
                            >
                              {failure.retrying || retryingMessageId === failure.message_id
                                ? "Retrying…"
                                : "Retry"}
                            </button>
                          )}
                        </div>
                        <div style={{ fontSize: 11.5 }}>{failure.error}</div>
                        {failure.actionable_hint && (
                          <div style={{ fontSize: 11, color: "#7f1d1d" }}>
                            Hint: {failure.actionable_hint}
                          </div>
                        )}
                      </div>
                    ))}

                  {activeTimer && (
                    <div className="chat-status-pill crate">
                      <span>
                        Burst Crate ({activeTimer.buffered_count}/{activeTimer.max_messages} ·{" "}
                        {(activeTimer.quiet_remaining_ms / 1000).toFixed(1)}s)
                      </span>
                      <button
                        className="mini-btn"
                        onClick={() => runServerAction(() => bridgeApi.flushBurst())}
                      >
                        Flush Now
                      </button>
                    </div>
                  )}

                  {outboundPending > 0 && !outboundComposerBusy && (
                    <div className="chat-status-pill crate">
                      <span>
                        Outbound Chat Bus window ({outboundPending} item
                        {outboundPending === 1 ? "" : "s"} queued…)
                      </span>
                    </div>
                  )}

                  {anyAiBusy && (
                    <div className="chat-status-pill thinking">
                      <span>
                        {llmInflight
                          ? `Categorizer building calling ${activeCallModel ?? "unknown"}…`
                          : outboundComposerBusy
                            ? `Outbound Bus Composer calling ${activeCallModel ?? "unknown"}…`
                            : responderLane === "general"
                              ? `Q AI building calling ${activeCallModel ?? "unknown"} with ${globalContext.projects.length} projects…`
                              : responderLane === "unsure"
                                ? `? Lookback AI calling ${activeCallModel ?? "unknown"}…`
                                : responderLane === "system_ops"
                                  ? `System Ops AI calling ${activeCallModel ?? "unknown"}…`
                                  : `${responderProject ?? "Project"} AI calling ${activeCallModel ?? "unknown"}…`}
                      </span>
                    </div>
                  )}

                  <BrowserHandoffChatBanner
                    sessions={browserHandoffs}
                    onOpenSession={(sid) => setActiveHandoffId(sid)}
                    onCompleteSession={(sid) => {
                      void bridgeApi
                        .completeBrowserHandoff(sid, "Completed by user from Studio Chat")
                        .then((r) =>
                          setBrowserHandoffs((prev) => upsertBrowserHandoff(prev, r.session))
                        )
                        .catch((err) => {
                          if (String(err).includes("unknown browser handoff session")) {
                            setBrowserHandoffs((prev) => prev.filter((s) => s.session_id !== sid));
                          }
                        });
                    }}
                  />
                  </div>
                </div>

                <OpsCodeInlineChatStream
                  runs={opsRuns}
                  onCancel={(execId) => {
                    void bridgeApi.cancelOpsCode(execId).catch(() => {});
                  }}
                  onOpenOpsTab={() => setTab("ops")}
                />

                <form className="chat-composer" onSubmit={handleSendMessage}>
                  {chatReplyTarget && (
                    <div className="chat-composer-reply-bar">
                      <div className="chat-composer-reply-copy">
                        <span className="chat-reply-ref-arrow" aria-hidden="true">
                          ↩
                        </span>
                        <span className="chat-composer-reply-label">Replying to</span>
                        {chatReplyTarget.project_id && (
                          <span className="chat-reply-ref-project">
                            {chatReplyTarget.project_id}
                          </span>
                        )}
                        {chatReplyTarget.question_title && (
                          <span className="chat-reply-ref-title">
                            {chatReplyTarget.question_title}
                          </span>
                        )}
                        {chatReplyTarget.question_preview &&
                          chatReplyTarget.question_preview !== chatReplyTarget.question_title && (
                            <span
                              className="chat-reply-ref-preview"
                              title={chatReplyTarget.question_preview}
                            >
                              {chatReplyTarget.question_preview}
                            </span>
                          )}
                      </div>
                      <button
                        type="button"
                        className="chat-composer-reply-clear"
                        onClick={() => setChatReplyTarget(null)}
                        title="Clear reply target"
                        aria-label="Clear reply target"
                      >
                        ×
                      </button>
                    </div>
                  )}
                  {activeTimer && (
                    <div className="countdown-bar-track">
                      <div className="countdown-bar-fill" style={{ width: `${quietPct}%` }} />
                    </div>
                  )}
                  {availableChatNodes.length > 0 && (
                    <div className="chat-node-strip" role="group" aria-label="Target cluster node">
                      <span className="chat-node-strip-label">Node:</span>
                      <button
                        type="button"
                        className={`chat-node-chip ${selectedTargetWorker === null ? "active" : ""}`}
                        onClick={() => setSelectedTargetWorker(null)}
                        title="Automatic capability-aware routing (default — e.g. iOS/Xcode tasks auto-route to an online Mac node without picking a machine)"
                      >
                        Auto
                      </button>
                      {availableChatNodes.map((n) => (
                        <button
                          key={n.nodeId}
                          type="button"
                          className={`chat-node-chip ${selectedTargetWorker === n.label ? "active" : ""} ${!n.online ? "offline" : ""}`}
                          onClick={() =>
                            setSelectedTargetWorker((curr) => (curr === n.label ? null : n.label))
                          }
                          title={`${n.label} (${n.role} · ${n.online ? "online" : "offline"}${n.sandbox ? ` · isolated sandbox, explicit-only${n.sandboxRoot ? `, root: ${n.sandboxRoot}` : ""}` : ""}${n.capabilities.length ? ` · caps: ${n.capabilities.join(", ")}` : ""})`}
                        >
                          <span className={`chat-node-dot ${n.online ? "online" : ""}`} />
                          <span>
                            {n.label}
                            {n.badge ? ` · ${n.badge}` : ""}
                          </span>
                          {n.sandbox && (
                            <span
                              style={{
                                marginLeft: 4,
                                fontSize: 9,
                                fontWeight: 700,
                                letterSpacing: "0.04em",
                                padding: "1px 5px",
                                borderRadius: 999,
                                background: "rgba(139, 92, 246, 0.18)",
                                color: "#c4b5fd",
                                border: "1px solid rgba(167, 139, 250, 0.45)",
                              }}
                            >
                              SANDBOX
                            </span>
                          )}
                        </button>
                      ))}
                    </div>
                  )}
                  <div className="row">
                    <input
                      ref={chatInputRef}
                      type="text"
                      placeholder={
                        chatReplyTarget
                          ? `Reply to ${chatReplyTarget.question_title || chatReplyTarget.project_id || "question"}…`
                          : selectedTargetWorker
                            ? `Message Anvil (targeting ${selectedTargetWorker})…`
                            : "Message Anvil (Auto node routing · ask about projects, nodes, or config)…"
                      }
                      value={msgInput}
                      onChange={(e) => setMsgInput(e.target.value)}
                      disabled={!liveUi}
                      readOnly={showcaseMode}
                    />
                    <button
                      className="btn primary"
                      type="submit"
                      disabled={!liveUi}
                    >
                      Send
                    </button>
                    <button
                      className="btn orange"
                      type="button"
                      onClick={() => runServerAction(() => bridgeApi.flushBurst())}
                      disabled={!liveUi}
                      title="Flush open burst crate to LLM immediately"
                    >
                      Flush
                    </button>
                  </div>
                </form>
              </div>
              )
            ) : (
              <div className="studio-body">
                {!connectedToRustServer && (
                  <div className="offline-banner">
                    <strong>Native Rust pipeline offline (:4177)</strong>
                    <span>
                      No fake browser simulator is enabled. Start the live Rust backend:
                    </span>
                    <code>cargo run -p anvil-viz-server</code>
                  </div>
                )}

                {connectedToRustServer && llmStatus && !llmStatus.configured && (
                  <div className="error-banner">
                    <strong>Real LLM Categorizer unconfigured:</strong>{" "}
                    {llmStatus.error ?? "Set OPENAI_API_KEY or sign in via ~/.codex/auth.json"}
                  </div>
                )}

                {actionError && <div className="error-banner">{actionError}</div>}

                {tab === "debugger" &&
                  (detachedPanels.debugger.open && !showcaseMode ? (
                    renderDetachedPlaceholder("debugger", "Execution Debugger")
                  ) : (
                    <BuildingDebuggerPanel
                      buildingId={debuggerBuildingId}
                      initialTab={debuggerInitialTab}
                      inspectHint={debuggerInspectHint}
                      availableBuildings={availableDebugBuildings}
                      clusterMachines={capacityReport?.machines ?? []}
                      workbenchEpoch={workbenchEpoch}
                      onSelectBuilding={(bid) => {
                        setDebuggerBuildingId(bid);
                        setDebuggerInspectHint(null);
                      }}
                      onFocusIsoNode={focusIsoFromAnywhere}
                      onOpenWorkItem={openWorkItemView}
                      onTraceMessage={openMessageTrace}
                      onNotify={(msg, isErr) => showToast(msg, isErr)}
                      onDetach={() => detachPanel("debugger")}
                    />
                  ))}

                {tab === "trace" &&
                  (detachedPanels.trace.open && !showcaseMode ? (
                    renderDetachedPlaceholder("trace", "Message Trace")
                  ) : (
                    <MessageTracePanel
                      selectedMessageId={traceMessageId}
                      onSelectMessageId={setTraceMessageId}
                      onApplyTraceHighlight={setTraceHighlight}
                      activeHighlight={traceHighlight}
                      onFocusIsoNode={focusIsoFromAnywhere}
                      onInspectBuilding={(bid) => openBuildingDebugger(bid, "debug")}
                      onOpenWorkItem={openWorkItemView}
                      onOpenFileDiff={(pid, p, wid) =>
                        void openFileVisualDiff(pid, p, undefined, wid)
                      }
                      onNotify={(msg, isErr) => showToast(msg, isErr)}
                      timelineEvents={timelineEvents}
                      workbenchEpoch={workbenchEpoch}
                      onDetach={() => detachPanel("trace")}
                    />
                  ))}

                {tab === "stacks" &&
                  (detachedPanels.stacks.open && !showcaseMode ? (
                    renderDetachedPlaceholder("stacks", "Project Todo Stacks")
                  ) : (
                  <>
                    {!llmInflight && lastCat && (
                      <div
                        className={lastCat.error ? "error-banner" : "metric-chip"}
                        style={{ display: "flex", justifyContent: "space-between", gap: 6 }}
                      >
                        {lastCat.error ? (
                          <span>LLM error: {lastCat.error}</span>
                        ) : (
                          <>
                            <span>
                              Last cut: {lastCat.clause_count} clause
                              {lastCat.clause_count === 1 ? "" : "s"} ({lastCat.model})
                            </span>
                            <span>
                              {lastCat.input_tokens}in/{lastCat.output_tokens}out
                            </span>
                          </>
                        )}
                      </div>
                    )}

                    {/* LIVE PROJECT TODO STACKS (BUILT BY REAL LLM + ROUTER) */}
                    <div className="card">
                      <div className="card-title">
                        <span>Project Todo Stacks &amp; Queued Tasks</span>
                        <span className="badge">
                          {globalContext.projects.length} projects · {totalOpenTodos} open
                        </span>
                      </div>

                      {globalContext.projects.length === 0 ? (
                        <div style={{ fontSize: 11.5, color: "#64748b", lineHeight: 1.45 }}>
                          No tracked projects yet. Ask to create one in{" "}
                          <button className="chat-route-link" onClick={openChatWindow}>
                            Chat
                          </button>{" "}
                          or seed empty tracked projects below.
                        </div>
                      ) : (
                        (() => {
                          const orderedProjects = [...globalContext.projects].sort((a, b) => {
                            const ra = a.project.properties?.focus_rank ?? Number.MAX_SAFE_INTEGER;
                            const rb = b.project.properties?.focus_rank ?? Number.MAX_SAFE_INTEGER;
                            if (ra !== rb) return ra - rb;
                            return (
                              a.project.name.localeCompare(b.project.name) ||
                              a.project.id.localeCompare(b.project.id)
                            );
                          });
                          const orderedIds = orderedProjects.map((entry) => entry.project.id);
                          const moveFocus = (idx: number, delta: -1 | 1) => {
                            const target = idx + delta;
                            if (target < 0 || target >= orderedIds.length) return;
                            const next = [...orderedIds];
                            const [moved] = next.splice(idx, 1);
                            next.splice(target, 0, moved);
                            void runServerAction(async () => {
                              await bridgeApi.setProjectFocusOrder(next);
                              showToast(`Focus order: ${moved} → #${target + 1}`);
                            });
                          };
                          return orderedProjects.map(({ project, stack }, projIdx) => {
                            const openCount = (stack.active ? 1 : 0) + stack.queued.length;
                            const focusRank = project.properties?.focus_rank ?? null;
                            return (
                            <div className="stack-project-card" key={project.id}>
                              <div className="stack-project-head">
                                <div className="stack-project-title">
                                  <span
                                    className="badge"
                                    style={{
                                      fontSize: 9.5,
                                      background: focusRank ? "#e0e7ff" : "#f1f5f9",
                                      color: focusRank ? "#3730a3" : "#475569",
                                      fontWeight: 700,
                                    }}
                                    title="Focus importance order (#1 = highest priority)"
                                  >
                                    #{focusRank ?? projIdx + 1}
                                  </span>
                                  <strong>{project.name}</strong>
                                  <span className="stack-project-id">{project.id}</span>
                                </div>
                                <div className="row" style={{ gap: 4 }}>
                                  <button
                                    type="button"
                                    className="mini-btn"
                                    style={{ padding: "0 4px" }}
                                    disabled={!connectedToRustServer || projIdx === 0}
                                    onClick={() => moveFocus(projIdx, -1)}
                                    title="Move project up in Focus Order"
                                    aria-label={`Move ${project.name} up in focus order`}
                                  >
                                    ↑
                                  </button>
                                  <button
                                    type="button"
                                    className="mini-btn"
                                    style={{ padding: "0 4px" }}
                                    disabled={
                                      !connectedToRustServer ||
                                      projIdx === orderedProjects.length - 1
                                    }
                                    onClick={() => moveFocus(projIdx, 1)}
                                    title="Move project down in Focus Order"
                                    aria-label={`Move ${project.name} down in focus order`}
                                  >
                                    ↓
                                  </button>
                                  <span className="badge">
                                    {openCount === 0
                                      ? "idle"
                                      : `${stack.active ? "1 active · " : ""}${stack.queued.length} queued`}
                                  </span>
                                  {!stack.active && stack.queued.length > 0 && (
                                    <button
                                      className="mini-btn green"
                                      disabled={!connectedToRustServer}
                                      onClick={() =>
                                        runServerAction(() => bridgeApi.claimNext(project.id))
                                      }
                                      title="Claim top prioritized queued task onto active coding agent"
                                    >
                                      Claim
                                    </button>
                                  )}
                                </div>
                              </div>

                              {project.summary && (
                                <div className="stack-project-summary">{project.summary}</div>
                              )}

                              {/* Property Steward + Worker-Addressed Builder Station (`pi` · `gemini-4-neon`) Controls */}
                              {(() => {
                                const props = project.properties;
                                const gitState = props?.git_repo?.state ?? "missing";
                                const binding =
                                  props?.git_repo?.state === "acquired" ? props.git_repo.value : null;
                                const paused = Boolean(props?.builder_paused);
                                const pauseControl = projectPauseControl(
                                  globalPause.state,
                                  project.id,
                                  paused
                                );
                                const harness = props?.preferred_harness ?? "pi";
                                const shortModel = (props?.preferred_model ?? "google-ai-ultra/gemini-4-neon")
                                  .split("/")
                                  .pop();
                                const projThreads = threadsByProject[project.id] ?? [];
                                return (
                                  <div
                                    style={{
                                      marginTop: 6,
                                      marginBottom: 6,
                                      padding: "6px 8px",
                                      borderRadius: 6,
                                      background: "#f8fafc",
                                      border: "1px solid #e2e8f0",
                                      display: "flex",
                                      flexDirection: "column",
                                      gap: 5,
                                    }}
                                  >
                                    <div
                                      style={{
                                        display: "flex",
                                        alignItems: "center",
                                        justifyContent: "space-between",
                                        flexWrap: "wrap",
                                        gap: 4,
                                        fontSize: 10.5,
                                      }}
                                    >
                                      <span
                                        className="wb-host-label"
                                        style={{
                                          fontWeight: 600,
                                          color:
                                            gitState === "acquired"
                                              ? "#15803d"
                                              : gitState === "dismissed"
                                                ? "#64748b"
                                                : "#b45309",
                                        }}
                                        title={binding ? `${binding.worker_id}:${binding.path}` : "git_repo property"}
                                      >
                                        {gitState === "acquired" && binding
                                          ? `git✓ ${resolveNodeDisplay(binding.worker_id, nodeLabelMap).display}:${binding.path.split("/").slice(-2).join("/")}`
                                          : gitState === "dismissed"
                                            ? "git— dismissed"
                                            : "git? missing"}
                                      </span>
                                      <span style={{ color: "#0e7490", fontWeight: 600 }}>
                                        {harness} · {shortModel}
                                        {paused ? " (PAUSED)" : ""}
                                      </span>
                                    </div>
                                    {(project.properties?.workspace_replicas?.length ?? 0) > 1 && (
                                      <div
                                        style={{
                                          fontSize: 10.5,
                                          color: "#475569",
                                          display: "flex",
                                          gap: 6,
                                          flexWrap: "wrap",
                                        }}
                                      >
                                        <span style={{ fontWeight: 600 }}>replicas:</span>
                                        {project.properties?.workspace_replicas?.map((rep) => {
                                          const repHost = rep.worker_label
                                            ? {
                                                display: rep.worker_label,
                                                title: `${rep.worker_label} (${rep.worker_id}):${rep.path}${rep.branch ? ` @ ${rep.branch}` : ""}`,
                                              }
                                            : {
                                                display: resolveNodeDisplay(rep.worker_id, nodeLabelMap).display,
                                                title: `${rep.worker_id}:${rep.path}${rep.branch ? ` @ ${rep.branch}` : ""}`,
                                              };
                                          return (
                                            <span
                                              key={rep.worker_id}
                                              className="wb-host-label"
                                              title={repHost.title}
                                              style={{
                                                background: "#f1f5f9",
                                                border: "1px solid #cbd5e1",
                                                borderRadius: 4,
                                                padding: "0 5px",
                                              }}
                                            >
                                              {repHost.display}
                                              {rep.has_dirty_snapshot ? " · dirty" : ""}
                                            </span>
                                          );
                                        })}
                                      </div>
                                    )}

                                    <div className="row" style={{ gap: 4, flexWrap: "wrap" }}>
                                      {gitState !== "acquired" && (
                                        <button
                                          className="mini-btn green"
                                          disabled={!connectedToRustServer}
                                          onClick={() =>
                                            runServerAction(async () => {
                                              const res = await bridgeApi.initScratchWorkspace(project.id);
                                              showToast(`Scratch git repo bound: ${res.binding.path}`);
                                            })
                                          }
                                          title="Create & git init a safe isolated scratch repo (never touches HAZYFORGE)"
                                        >
                                          + Scratch Git
                                        </button>
                                      )}
                                      <button
                                        className="mini-btn"
                                        disabled={!connectedToRustServer}
                                        onClick={() => {
                                          if (bindOpenFor === project.id) {
                                            setBindOpenFor(null);
                                          } else {
                                            setBindOpenFor(project.id);
                                            setBindPathInput(binding?.path ?? "");
                                            setBindWorkerInput(binding?.worker_id ?? "local");
                                          }
                                        }}
                                      >
                                        {gitState === "acquired" ? "Rebind" : "Bind Path"}
                                      </button>
                                      {gitState === "missing" && (
                                        <button
                                          className="mini-btn"
                                          disabled={!connectedToRustServer}
                                          onClick={() =>
                                            runServerAction(async () => {
                                              await bridgeApi.dismissGitRepo(project.id);
                                              showToast(`Dismissed git_repo check on ${project.id}`);
                                            })
                                          }
                                          title="Permanently silence git_repo Property Steward on this project"
                                        >
                                          Dismiss Git
                                        </button>
                                      )}
                                      {gitState === "acquired" && (
                                        <>
                                          <button
                                            className="mini-btn"
                                            disabled={!connectedToRustServer || allPaused}
                                            onClick={() =>
                                              runServerAction(() => bridgeApi.triggerFeeder(project.id))
                                            }
                                            title="Wake Project Floor Feeder to feed queued work into pi"
                                          >
                                            Feed
                                          </button>
                                          <button
                                            className="mini-btn"
                                            disabled={!connectedToRustServer}
                                            title={pauseControl.title}
                                            onClick={() =>
                                              runServerAction(() =>
                                                bridgeApi.setBuilderPaused(
                                                  project.id,
                                                  pauseControl.nextPaused
                                                )
                                              )
                                            }
                                          >
                                            {pauseControl.label}
                                          </button>
                                          {(() => {
                                            const locked = props?.machine_locked !== false;
                                            return (
                                              <button
                                                className={`mini-btn ${locked ? "" : "green"}`}
                                                disabled={!connectedToRustServer}
                                                onClick={() =>
                                                  runServerAction(async () => {
                                                    await bridgeApi.setProjectMachineLock(
                                                      project.id,
                                                      !locked
                                                    );
                                                    showToast(
                                                      !locked
                                                        ? `Locked ${project.name} to primary host (disk-pressure auto-move still allowed)`
                                                        : `Unlocked ${project.name} for dual-machine work/testing`
                                                    );
                                                  })
                                                }
                                                title={
                                                  locked
                                                    ? "Locked to primary host (prevents silent cross-machine drift; disk-pressure auto-move still allowed). Click to unlock for dual-machine testing/work."
                                                    : "Unlocked for dual-machine testing & work. Click to lock back to primary host."
                                                }
                                              >
                                                {locked ? "🔒 Locked" : "🔓 Dual"}
                                              </button>
                                            );
                                          })()}
                                          <button
                                            className="mini-btn red"
                                            disabled={!connectedToRustServer}
                                            onClick={() =>
                                              runServerAction(() => bridgeApi.abortBuilder(project.id))
                                            }
                                            title="Abort active pi turn"
                                          >
                                            Abort
                                          </button>
                                          {availableChatNodes
                                            .filter((n) => {
                                              if (!n.online) return false;
                                              const curWid = (binding?.worker_id ?? "local").toLowerCase();
                                              if (curWid === "local" && n.isSelf) return false;
                                              return (
                                                n.nodeId.toLowerCase() !== curWid &&
                                                n.label.toLowerCase() !== curWid
                                              );
                                            })
                                            .map((node) => (
                                              <button
                                                key={node.nodeId}
                                                className="mini-btn"
                                                disabled={!connectedToRustServer}
                                                onClick={() =>
                                                  runServerAction(async () => {
                                                    const res = await bridgeApi.syncWorkspace(
                                                      project.id,
                                                      node.label,
                                                      true
                                                    );
                                                    const r = res.report;
                                                    const sizeText = r.skipped_up_to_date
                                                      ? "up-to-date"
                                                      : `${r.bytes_transferred} B${r.incremental ? " delta" : ""}`;
                                                    const dirtyText = r.has_dirty_snapshot
                                                      ? ` · ${r.restored_files_count} dirty file(s)`
                                                      : "";
                                                    showToast(
                                                      `Synced ${project.id} → ${r.target_label} (${sizeText}${dirtyText})`
                                                    );
                                                  })
                                                }
                                                title={`Replicate git repo + dirty edits Just-In-Time to ${node.label} and switch active host`}
                                              >
                                                Sync → {node.label}
                                              </button>
                                            ))}
                                        </>
                                      )}
                                      <button
                                        className="mini-btn"
                                        disabled={!connectedToRustServer}
                                        onClick={() =>
                                          runServerAction(async () => {
                                            if (openThreadsFor === project.id) {
                                              setOpenThreadsFor(null);
                                              return;
                                            }
                                            const res = await bridgeApi.getProjectThreads(project.id);
                                            setThreadsByProject((prev) => ({
                                              ...prev,
                                              [project.id]: res.threads,
                                            }));
                                            setOpenThreadsFor(project.id);
                                          })
                                        }
                                      >
                                        Threads
                                      </button>
                                    </div>

                                    {bindOpenFor === project.id && (
                                      <div style={{ display: "flex", gap: 4, marginTop: 2 }}>
                                        <input
                                          type="text"
                                          value={bindWorkerInput}
                                          onChange={(e) => setBindWorkerInput(e.target.value)}
                                          placeholder="local"
                                          style={{ width: 64, fontSize: 11, padding: "3px 5px" }}
                                        />
                                        <input
                                          type="text"
                                          value={bindPathInput}
                                          onChange={(e) => setBindPathInput(e.target.value)}
                                          placeholder="/path/to/git/repo"
                                          style={{ flex: 1, fontSize: 11, padding: "3px 6px" }}
                                        />
                                        <button
                                          className="mini-btn green"
                                          onClick={() =>
                                            runServerAction(async () => {
                                              await bridgeApi.bindWorkspace(
                                                project.id,
                                                bindPathInput,
                                                bindWorkerInput || "local"
                                              );
                                              setBindOpenFor(null);
                                              showToast(`Bound ${project.id} workspace`);
                                            })
                                          }
                                        >
                                          Save
                                        </button>
                                      </div>
                                    )}

                                    {openThreadsFor === project.id && (
                                      <div
                                        style={{
                                          marginTop: 2,
                                          paddingTop: 4,
                                          borderTop: "1px dashed #cbd5e1",
                                          fontSize: 10.5,
                                          color: "#334155",
                                          display: "flex",
                                          flexDirection: "column",
                                          gap: 4,
                                        }}
                                      >
                                        {projThreads.length === 0 ? (
                                          <span style={{ color: "#94a3b8", fontStyle: "italic" }}>
                                            No managed or external threads tracked yet.
                                          </span>
                                        ) : (
                                          projThreads.map((t) => (
                                            <div
                                              key={t.thread_id}
                                              style={{
                                                padding: "4px 6px",
                                                background: "#fff",
                                                borderRadius: 4,
                                                border: "1px solid #e2e8f0",
                                              }}
                                            >
                                              <div style={{ fontWeight: 600 }}>
                                                [{t.ownership.toUpperCase()}] {t.harness_kind} · {t.status} @{" "}
                                                {t.worker_id}
                                              </div>
                                              <div style={{ color: "#64748b", fontSize: 10 }}>
                                                {t.model} {t.active_tool ? `· tool: ${t.active_tool}` : ""}
                                              </div>
                                              {t.rolling_summary && (
                                                <div style={{ marginTop: 2, whiteSpace: "pre-wrap" }}>
                                                  {t.rolling_summary.slice(0, 220)}
                                                </div>
                                              )}
                                            </div>
                                          ))
                                        )}
                                      </div>
                                    )}
                                  </div>
                                );
                              })()}

                              <div className="stack-todo-list">
                                {stack.active && (
                                  <div className="stack-todo-row active">
                                    <div className="stack-todo-main">
                                      <div className="stack-todo-title">
                                        ▶ {stack.active.title}
                                      </div>
                                      <div className="stack-todo-meta">
                                        <span>{stack.active.id}</span>
                                        <span>ACTIVE</span>
                                        <span>p={stack.active.priority}</span>
                                        <span>agent={stack.active.agent_name}</span>
                                      </div>
                                      {stack.active.progress_note && (
                                        <div className="stack-project-summary">
                                          progress: {stack.active.progress_note}
                                        </div>
                                      )}
                                      {stack.active.steering_notes &&
                                        stack.active.steering_notes.length > 0 && (
                                          <div className="stack-project-summary">
                                            steer:{" "}
                                            {stack.active.steering_notes
                                              .map((n) => n.directive)
                                              .join(" · ")}
                                          </div>
                                        )}
                                    </div>
                                    <div className="stack-todo-actions">
                                      <button
                                        type="button"
                                        className="mini-btn"
                                        onClick={() => openWorkItemView(project.id, stack.active!.id)}
                                        title="Inspect complete work item lifecycle, evidence & checkpoints"
                                      >
                                        Inspect →
                                      </button>
                                      <button
                                        className="mini-btn green"
                                        disabled={!connectedToRustServer}
                                        onClick={() =>
                                          runServerAction(() =>
                                            bridgeApi.complete(
                                              project.id,
                                              stack.active!.id,
                                              `Completed ${stack.active!.title}.`
                                            )
                                          )
                                        }
                                      >
                                        Done
                                      </button>
                                      <button
                                        className="mini-btn red"
                                        disabled={!connectedToRustServer}
                                        onClick={() =>
                                          runServerAction(() =>
                                            bridgeApi.cancel(
                                              project.id,
                                              "Cancelled from studio",
                                              stack.active!.id
                                            )
                                          )
                                        }
                                      >
                                        ×
                                      </button>
                                    </div>
                                  </div>
                                )}

                                {stack.queued.map((item, idx) => (
                                  <div className="stack-todo-row queued" key={item.id}>
                                    <div className="stack-todo-main">
                                      <div className="stack-todo-title">
                                        {idx + 1}. {item.title}
                                      </div>
                                      <div className="stack-todo-meta">
                                        <span>{item.id}</span>
                                        <span>QUEUED</span>
                                        <span>p={item.priority}</span>
                                        {item.source_message_ids &&
                                          item.source_message_ids.length > 0 && (
                                            <span>
                                              src={item.source_message_ids.length} msg
                                              {item.source_message_ids.length === 1 ? "" : "s"}
                                            </span>
                                          )}
                                      </div>
                                    </div>
                                    <div className="stack-todo-actions">
                                      <button
                                        type="button"
                                        className="mini-btn"
                                        onClick={() => openWorkItemView(project.id, item.id)}
                                        title="Inspect complete work item lifecycle, dependencies & scope"
                                      >
                                        Inspect →
                                      </button>
                                      <button
                                        className="mini-btn red"
                                        disabled={!connectedToRustServer}
                                        onClick={() =>
                                          runServerAction(() =>
                                            bridgeApi.cancel(
                                              project.id,
                                              "Cancelled from studio",
                                              item.id
                                            )
                                          )
                                        }
                                        title="Cancel queued task to bin"
                                      >
                                        ×
                                      </button>
                                    </div>
                                  </div>
                                ))}

                                {!stack.active && stack.queued.length === 0 && (
                                  <div
                                    style={{
                                      fontSize: 10.5,
                                      color: "#94a3b8",
                                      fontStyle: "italic",
                                    }}
                                  >
                                    No queued todos yet — send a message targeting {project.id}.
                                  </div>
                                )}

                                {stack.recent_terminal.slice(0, 2).map((item) => (
                                  <div className="stack-todo-row terminal" key={item.id}>
                                    <div className="stack-todo-main">
                                      <div className="stack-todo-title">
                                        [{item.status}] {item.title}
                                      </div>
                                      <div className="stack-todo-meta">
                                        <span>{item.id}</span>
                                      </div>
                                    </div>
                                    <div className="stack-todo-actions">
                                      <button
                                        type="button"
                                        className="mini-btn"
                                        onClick={() => openWorkItemView(project.id, item.id)}
                                      >
                                        Inspect →
                                      </button>
                                    </div>
                                  </div>
                                ))}
                              </div>
                            </div>
                          );
                        });
                        })()
                      )}
                    </div>

                    {/* COLLAPSIBLE BURST CONFIG & DIRECT CRATE CONTROLS */}
                    <details className="collapsible-card">
                      <summary>Burst Coalescer Config &amp; Direct Crate API</summary>
                      <div className="collapsible-body">
                        <div className="grid-2">
                          <label className="field-label">
                            quiet_ms
                            <input
                              type="number"
                              value={burstConfig.quiet_window_ms}
                              onChange={(e) =>
                                setBurstConfig({
                                  ...burstConfig,
                                  quiet_window_ms: Number(e.target.value),
                                })
                              }
                            />
                          </label>
                          <label className="field-label">
                            max_ms
                            <input
                              type="number"
                              value={burstConfig.max_window_ms}
                              onChange={(e) =>
                                setBurstConfig({
                                  ...burstConfig,
                                  max_window_ms: Number(e.target.value),
                                })
                              }
                            />
                          </label>
                          <label className="field-label">
                            max_msgs
                            <input
                              type="number"
                              min={1}
                              value={burstConfig.max_messages}
                              onChange={(e) =>
                                setBurstConfig({
                                  ...burstConfig,
                                  max_messages: Number(e.target.value),
                                })
                              }
                            />
                          </label>
                          <label
                            className="field-label"
                            title="Per-project debounced periodic checkpoint interval in seconds (0 disables scheduled_tick)"
                          >
                            checkpoint_s
                            <input
                              type="number"
                              min={0}
                              value={burstConfig.checkpoint_interval_secs ?? 90}
                              onChange={(e) =>
                                setBurstConfig({
                                  ...burstConfig,
                                  checkpoint_interval_secs: Math.max(0, Number(e.target.value)),
                                })
                              }
                            />
                          </label>
                        </div>
                        <button
                          className="btn"
                          disabled={!connectedToRustServer}
                          onClick={handleUpdateBurstConfig}
                        >
                          Apply Runtime Config
                        </button>

                        <div className="grid-2">
                          <label className="field-label">
                            Project ID
                            <input
                              type="text"
                              value={projId}
                              onChange={(e) => setProjId(e.target.value)}
                            />
                          </label>
                          <label className="field-label">
                            Name
                            <input
                              type="text"
                              value={projName}
                              onChange={(e) => setProjName(e.target.value)}
                            />
                          </label>
                        </div>
                        <div className="row">
                          <input
                            type="text"
                            placeholder="Rolling project summary"
                            value={projSummary}
                            onChange={(e) => setProjSummary(e.target.value)}
                          />
                          <button
                            className="btn purple"
                            disabled={!connectedToRustServer || Boolean(activeRecording)}
                            onClick={() =>
                              void runServerAction(async () => {
                                await bridgeApi.registerProject(projId, projName, projSummary);
                                showToast(`Registered project ${projId} on daemon`);
                              })
                            }
                          >
                            Upsert
                          </button>
                        </div>

                        <div className="row">
                          <input
                            type="text"
                            placeholder="Work item title"
                            value={workTitle}
                            onChange={(e) => setWorkTitle(e.target.value)}
                          />
                          <input
                            type="number"
                            style={{ width: 64 }}
                            title="Priority"
                            value={workPriority}
                            onChange={(e) => setWorkPriority(Number(e.target.value))}
                          />
                          <button
                            className="btn primary"
                            disabled={!connectedToRustServer || Boolean(activeRecording)}
                            onClick={() =>
                              void runServerAction(async () => {
                                const res = await bridgeApi.enqueueWork(
                                  projId,
                                  workTitle,
                                  workPriority
                                );
                                if (res?.work_id) {
                                  setActiveWorkId(res.work_id);
                                  showToast(`Queued ${res.work_id} on ${projId}`);
                                }
                              })
                            }
                          >
                            Enqueue
                          </button>
                        </div>

                        <div className="row">
                          <input
                            type="text"
                            value={progressText}
                            onChange={(e) => setProgressText(e.target.value)}
                          />
                          <button
                            className="btn"
                            disabled={!connectedToRustServer}
                            onClick={() =>
                              runServerAction(() =>
                                bridgeApi.updateProgress(projId, activeWorkId, progressText)
                              )
                            }
                          >
                            Progress
                          </button>
                        </div>

                        <div className="row">
                          <input
                            type="text"
                            value={steerText}
                            onChange={(e) => setSteerText(e.target.value)}
                          />
                          <button
                            className="btn orange"
                            disabled={!connectedToRustServer}
                            onClick={() =>
                              runServerAction(() => bridgeApi.steer(projId, steerText))
                            }
                          >
                            Steer
                          </button>
                        </div>

                        <div className="row">
                          <input
                            type="text"
                            value={kbSlug}
                            onChange={(e) => setKbSlug(e.target.value)}
                            placeholder="KB slug (e.g. conventions)"
                          />
                          <button
                            className="btn purple"
                            disabled={!connectedToRustServer}
                            onClick={() =>
                              runServerAction(() =>
                                bridgeApi.writeKb(
                                  projId,
                                  kbSlug,
                                  kbSlug,
                                  `Updated ${kbSlug}.md from live bridge.`
                                )
                              )
                            }
                          >
                            Write KB
                          </button>
                        </div>
                      </div>
                    </details>
                  </>
                  ))}

                {tab === "behaviors" && (
                  <>
                    <div className="card">
                      <div className="card-title">
                        <span>Event → Isometric Part Bindings</span>
                        <button className="pill-btn" onClick={resetRules}>
                          Reset Defaults
                        </button>
                      </div>
                      <p style={{ margin: 0, fontSize: 11, color: "#475569" }}>
                        Reassign any event to any of your <strong>{parts.length}</strong> catalog
                        parts. Changes mutate the live Rust WASM Houdini engine and regenerate the
                        Rust macros below.
                      </p>
                      {rules.map((r) => (
                        <div className="rule-row" key={r.id}>
                          <div className="rule-row-head">
                            <label style={{ display: "flex", alignItems: "center", gap: 6 }}>
                              <input
                                type="checkbox"
                                checked={r.enabled}
                                onChange={(e) => updateRule({ ...r, enabled: e.target.checked })}
                              />
                              <span>{r.event}</span>
                            </label>
                            <span className="badge">
                              {r.op} · {r.zone}
                            </span>
                          </div>
                          <div className="grid-2">
                            <select
                              value={r.part}
                              onChange={(e) => updateRule({ ...r, part: e.target.value })}
                            >
                              {groupedParts.map(([cat, list]) => (
                                <optgroup key={cat} label={cat}>
                                  {list.map((entry) => (
                                    <option key={entry.id} value={entry.part}>
                                      {entry.name} ({entry.id})
                                    </option>
                                  ))}
                                </optgroup>
                              ))}
                            </select>
                            <input
                              type="text"
                              value={r.label_template}
                              onChange={(e) =>
                                updateRule({ ...r, label_template: e.target.value })
                              }
                              title="Face badge template"
                            />
                          </div>
                        </div>
                      ))}
                    </div>

                    <div className="card">
                      <div className="card-title">
                        <span>Generated Rust Macro Source</span>
                        <button
                          className="pill-btn"
                          onClick={() => {
                            navigator.clipboard?.writeText(macroSource);
                            showToast("Copied iso_graph! + iso_behaviors! Rust macro");
                          }}
                        >
                          Copy Rust
                        </button>
                      </div>
                      <pre className="code-block">{macroSource}</pre>
                    </div>
                  </>
                )}

                {tab === "builder" &&
                  (detachedPanels.builder.open && !showcaseMode
                    ? renderDetachedPlaceholder("builder", "Builders")
                    : (() => {
                  const timeStateByProject = builderTimeStateByProject;
                  const formatPrettyRaw = (raw: string) => {
                    try {
                      return JSON.stringify(JSON.parse(raw), null, 2);
                    } catch {
                      return raw;
                    }
                  };

                  return (
                    <>
                      {inspectedProject && (
                        <section
                          className="project-inspector"
                          data-project-inspector={inspectedProject.project.id}
                          aria-label={`Inspecting ${inspectedProject.project.name}`}
                          tabIndex={-1}
                        >
                          <div className="project-inspector-head">
                            <div>
                              <span className="project-inspector-kicker">Inspecting project</span>
                              <strong>{inspectedProject.project.name}</strong>
                            </div>
                            <button
                              type="button"
                              className="mini-btn"
                              onClick={() => setInspectedProjectId(null)}
                              aria-label={`Stop inspecting ${inspectedProject.project.name}`}
                            >
                              ✕ Clear
                            </button>
                          </div>
                          {inspectedProject.project.summary && (
                            <p>{truncatePreview(inspectedProject.project.summary, 180)}</p>
                          )}
                          <div className="project-inspector-work">
                            {inspectedProject.stack.active ? (
                              <button
                                type="button"
                                className="wb-clickable-row"
                                onClick={() =>
                                  openWorkItemView(
                                    inspectedProject.project.id,
                                    inspectedProject.stack.active!.id
                                  )
                                }
                              >
                                <strong>▶ {inspectedProject.stack.active.title}</strong>
                                <span className="wb-meta-xs">
                                  {inspectedProject.stack.active.id} · ACTIVE
                                </span>
                              </button>
                            ) : (
                              <span>No active work</span>
                            )}
                            <span>{inspectedProject.stack.queued.length} queued</span>
                          </div>
                        </section>
                      )}
                      <div className="card">
                        <div className="card-title">
                          <span>Builder &amp; StackLease @ Step {timelineCursor}/{timelineEvents.length}</span>
                          <span className="badge">time-synced</span>
                        </div>
                        {globalContext.projects.length === 0 ? (
                          <div style={{ fontSize: 11.5, color: "#64748b" }}>
                            No projects yet. Create a project in Chat to inspect its `pi`, `codex`, or `claude` builder.
                          </div>
                        ) : (
                          builderProjects.map(({ project, stack }) => {
                            const ts = timeStateByProject.get(project.id);
                            const liveProps = project.properties;
                            const gitState = ts?.gitState ?? liveProps?.git_repo?.state ?? "missing";
                            const status = ts?.status ?? (gitState === "acquired" ? "idle" : "unbound");
                            const paused = Boolean(liveProps?.builder_paused);
                            const pauseControl = projectPauseControl(
                              globalPause.state,
                              project.id,
                              paused
                            );
                            const liveHarness = liveProps?.preferred_harness ?? ts?.harness ?? "pi";
                            const shownHarness = ts?.harness ?? liveHarness;
                            const isSelected = activePiProjectId === project.id;
                            const leaseState =
                              ts?.leaseState ??
                              (isSelected ? piLeaseData?.active_lease?.state : undefined);
                            const leaseClaimed =
                              ts?.leaseClaimed ??
                              (isSelected ? piLeaseData?.active_lease?.claimed_work_ids : undefined) ??
                              [];
                            const claimsQueued = (state?: string, ids?: string[]) =>
                              timelineCursor === timelineEvents.length &&
                              state === "active" && !!ids?.length &&
                              ids.every((id) => stack.queued.some((item) => item.id === id));
                            const leaseRev =
                              ts?.leaseRev ??
                              (isSelected
                                ? (piLeaseData?.stack_revision ?? project.stack_revision)
                                : project.stack_revision);
                            const leaseRound =
                              ts?.leaseRound ??
                              (isSelected ? piLeaseData?.active_lease?.negotiation_round : 0) ??
                              0;
                            const leaseNote =
                              ts?.leaseNote ??
                              (isSelected ? piLeaseData?.active_lease?.note ?? undefined : undefined);

                            return (
                              <div
                                className="stack-project-card"
                                key={`pi-${project.id}`}
                                data-builder-project={project.id}
                                style={{
                                  borderColor: isSelected ? "#0e7490" : undefined,
                                  boxShadow: isSelected ? "0 0 0 1px rgba(14,116,144,0.22)" : undefined,
                                }}
                              >
                                <div className="stack-project-head">
                                  <div className="stack-project-title">
                                    <strong>{project.name}</strong>
                                    {(() => {
                                      const liveBinding =
                                        liveProps?.git_repo?.state === "acquired"
                                          ? liveProps.git_repo.value
                                          : null;
                                      const rawWorker =
                                        ts?.workerId ?? liveBinding?.worker_id ?? "local";
                                      const hostDisp = resolveNodeDisplay(rawWorker, nodeLabelMap);
                                      return (
                                        <span className="stack-project-id">
                                          {shownHarness} · {ts?.model ?? (liveProps?.preferred_model?.split("/").pop() || "gemini-4-neon")} @{" "}
                                          <span className="wb-host-label" title={hostDisp.title}>
                                            {hostDisp.display}
                                          </span>
                                          {typeof leaseRev === "number" ? ` · r${leaseRev}` : ""}
                                        </span>
                                      );
                                    })()}
                                  </div>
                                  <span
                                    className="badge"
                                    style={{
                                      background:
                                        status === "busy"
                                          ? "#ffedd5"
                                          : gitState === "acquired"
                                            ? "#dcfce7"
                                            : "#fef3c7",
                                      color:
                                        status === "busy"
                                          ? "#c2410c"
                                          : gitState === "acquired"
                                            ? "#15803d"
                                            : "#b45309",
                                    }}
                                  >
                                    {claimsQueued(leaseState, leaseClaimed)
                                      ? "LEASE ACTIVE · WORK QUEUED"
                                      : ts?.activeTool
                                      ? `BUSY · ${ts.activeTool}`
                                      : paused
                                        ? "PAUSED"
                                        : status.toUpperCase()}
                                  </span>
                                </div>
                                {(() => {
                                  const bayList = Object.values(ts?.bays ?? {});
                                  if (bayList.length >= 2) {
                                    return (
                                      <div style={{ display: "flex", flexDirection: "column", gap: 4, marginTop: 4 }}>
                                        {bayList.map((bay) => {
                                          const badgeBg =
                                            bay.harness === "codex"
                                              ? "#dbeafe"
                                              : bay.harness === "claude"
                                                ? "#f3e8ff"
                                                : "#ecfeff";
                                          const badgeFg =
                                            bay.harness === "codex"
                                              ? "#1d4ed8"
                                              : bay.harness === "claude"
                                                ? "#7e22ce"
                                                : "#0e7490";
                                          return (
                                            <div
                                              key={`${project.id}-bay-${bay.harness}`}
                                              style={{
                                                display: "flex",
                                                alignItems: "center",
                                                gap: 6,
                                                flexWrap: "wrap",
                                                padding: "4px 6px",
                                                borderRadius: 6,
                                                background: bay.status === "busy" ? "#fff7ed" : "#f8fafc",
                                                border: `1px solid ${bay.status === "busy" ? "#fdba74" : "#e2e8f0"}`,
                                                fontSize: 10.5,
                                              }}
                                            >
                                              <span
                                                style={{
                                                  padding: "1px 5px",
                                                  borderRadius: 4,
                                                  fontWeight: 700,
                                                  background: badgeBg,
                                                  color: badgeFg,
                                                }}
                                              >
                                                {bay.harness.toUpperCase()}
                                                {bay.role ? ` · ${bay.role.toUpperCase()}` : ""}
                                                {(bay.effectiveAccess ?? bay.access) === "read_only" ? " · RO" : ""}
                                              </span>
                                              {bay.model && (
                                                <span
                                                  style={{
                                                    fontFamily: "monospace",
                                                    fontSize: 10,
                                                    padding: "1px 5px",
                                                    borderRadius: 4,
                                                    background:
                                                      bay.requestedModel &&
                                                      bay.requestedModel !== bay.model
                                                        ? "#fef3c7"
                                                        : "#f1f5f9",
                                                    color:
                                                      bay.requestedModel &&
                                                      bay.requestedModel !== bay.model
                                                        ? "#92400e"
                                                        : "#334155",
                                                  }}
                                                  title={
                                                    bay.requestedModel
                                                      ? `Requested model: ${bay.requestedModel} · Actual model: ${bay.model}`
                                                      : `Actual model: ${bay.model}`
                                                  }
                                                >
                                                  {bay.requestedModel && bay.requestedModel !== bay.model
                                                    ? `req:${bay.requestedModel} → ${bay.model}`
                                                    : bay.model}
                                                </span>
                                              )}
                                              {bay.effectiveSandbox && (
                                                <span
                                                  style={{
                                                    fontFamily: "monospace",
                                                    fontSize: 10,
                                                    padding: "1px 5px",
                                                    borderRadius: 4,
                                                    background: "#ecfdf5",
                                                    color: "#065f46",
                                                  }}
                                                >
                                                  {bay.effectiveSandbox}
                                                </span>
                                              )}
                                              <span style={{ color: "#334155", fontWeight: 600 }}>
                                                {claimsQueued(bay.leaseState, bay.claimed) ? "LEASE ACTIVE · WORK QUEUED" : bay.activeTool ? `BUSY · ${bay.activeTool}` : bay.status}
                                              </span>
                                              {bay.leaseState && (
                                                <span style={{ color: "#0e7490", fontFamily: "monospace" }}>
                                                  L:{bay.leaseState}
                                                  {bay.claimed && bay.claimed.length > 0
                                                    ? `[${bay.claimed.join(",")}]`
                                                    : ""}
                                                </span>
                                              )}
                                              {bay.skills && bay.skills.length > 0 && (
                                                <span
                                                  style={{
                                                    padding: "1px 5px",
                                                    borderRadius: 4,
                                                    background: "#ecfeff",
                                                    color: "#0e7490",
                                                    fontFamily: "monospace",
                                                    fontSize: 10,
                                                  }}
                                                >
                                                  skills:{bay.skills.join(",")}
                                                </span>
                                              )}
                                              {bay.ownedPaths && bay.ownedPaths.length > 0 && (
                                                <span style={{ color: "#15803d", fontFamily: "monospace" }}>
                                                  {bay.ownedPaths.join(", ")}
                                                </span>
                                              )}
                                            </div>
                                          );
                                        })}
                                      </div>
                                    );
                                  }
                                  return (
                                    leaseState && (
                                      <div
                                        style={{
                                          display: "flex",
                                          alignItems: "center",
                                          gap: 6,
                                          flexWrap: "wrap",
                                          marginTop: 4,
                                          padding: "4px 6px",
                                          borderRadius: 6,
                                          background:
                                            leaseState === "waiting_for_user"
                                              ? "#fef3c7"
                                              : leaseState === "negotiating"
                                                ? "#ffedd5"
                                                : leaseState === "active"
                                                  ? "#ecfeff"
                                                  : leaseState === "settled"
                                                    ? "#f0fdf4"
                                                    : "#f1f5f9",
                                          fontSize: 10.5,
                                        }}
                                      >
                                        <strong
                                          style={{
                                            color:
                                              leaseState === "waiting_for_user"
                                                ? "#b45309"
                                                : leaseState === "negotiating"
                                                  ? "#c2410c"
                                                  : leaseState === "active"
                                                    ? "#0e7490"
                                                    : leaseState === "settled"
                                                      ? "#15803d"
                                                      : "#475569",
                                          }}
                                        >
                                          LEASE · {leaseState.toUpperCase()}
                                        </strong>
                                        <span style={{ color: "#334155", fontFamily: "monospace" }}>
                                          [{leaseClaimed.length > 0 ? leaseClaimed.join(", ") : "none"}]
                                        </span>
                                        {leaseRound > 0 && (
                                          <span style={{ color: "#c2410c", fontWeight: 600 }}>
                                            round {leaseRound}/2
                                          </span>
                                        )}
                                        {leaseNote && (
                                          <span style={{ color: "#475569" }} title={leaseNote}>
                                            — {truncatePreview(leaseNote, 88)}
                                          </span>
                                        )}
                                      </div>
                                    )
                                  );
                                })()}
                                {Object.values(ts?.specialists ?? {}).length > 0 && (
                                  <div style={{ display: "flex", flexDirection: "column", gap: 4, marginTop: 4 }}>
                                    {Object.values(ts?.specialists ?? {}).map((sp) => {
                                      const spBg =
                                        sp.status === "running"
                                          ? "#fff7ed"
                                          : sp.status === "pass"
                                            ? "#f0fdf4"
                                            : sp.status === "findings" || sp.status === "escalate"
                                              ? "#fefce8"
                                              : "#fef2f2";
                                      const spBorder =
                                        sp.status === "running"
                                          ? "#fdba74"
                                          : sp.status === "pass"
                                            ? "#86efac"
                                            : sp.status === "findings" || sp.status === "escalate"
                                              ? "#fde047"
                                              : "#fca5a5";
                                      const spFg =
                                        sp.status === "running"
                                          ? "#c2410c"
                                          : sp.status === "pass"
                                            ? "#15803d"
                                            : sp.status === "findings" || sp.status === "escalate"
                                              ? "#a16207"
                                              : "#b91c1c";
                                      return (
                                        <div
                                          key={`${project.id}-spec-${sp.profileId}`}
                                          style={{
                                            padding: "4px 6px",
                                            borderRadius: 6,
                                            background: spBg,
                                            border: `1px solid ${spBorder}`,
                                            fontSize: 10.5,
                                          }}
                                        >
                                          <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                                            <strong style={{ color: spFg }}>
                                              AGENT · {sp.profileName}
                                            </strong>
                                            <span style={{ color: spFg, fontWeight: 700, fontSize: 10 }}>
                                              {sp.status.toUpperCase()}
                                            </span>
                                            <span style={{ color: "#64748b", fontFamily: "monospace", fontSize: 10 }}>
                                              {sp.access === "read_only" ? "RO" : "RW"} · {sp.trigger}
                                            </span>
                                          </div>
                                          {sp.summary && (
                                            <div style={{ color: "#334155", marginTop: 2 }} title={sp.summary}>
                                              {truncatePreview(sp.summary, 140)}
                                            </div>
                                          )}
                                          {sp.findings.length > 0 && (
                                            <div style={{ color: "#92400e", marginTop: 2, fontSize: 10 }}>
                                              {sp.findings.slice(0, 2).map((f, i) => (
                                                <div key={i}>• {f}</div>
                                              ))}
                                            </div>
                                          )}
                                        </div>
                                      );
                                    })}
                                  </div>
                                )}
                                {(Object.values(ts?.triggers ?? {}).length > 0 || ts?.lastSignal) && (
                                  <div
                                    style={{
                                      display: "flex",
                                      flexDirection: "column",
                                      gap: 4,
                                      marginTop: 4,
                                      padding: "4px 6px",
                                      borderRadius: 6,
                                      background: "#f5f3ff",
                                      border: "1px solid #ddd6fe",
                                      fontSize: 10.5,
                                    }}
                                  >
                                    <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                                      <strong style={{ color: "#6d28d9" }}>INTERNAL SIGNALS (SIG)</strong>
                                      {Object.values(ts?.triggers ?? {}).map((tr) => (
                                        <span
                                          key={`${project.id}-trg-${tr.profileId}`}
                                          style={{
                                            display: "inline-flex",
                                            alignItems: "center",
                                            gap: 4,
                                            padding: "1px 5px",
                                            borderRadius: 4,
                                            background: "#ede9fe",
                                            color: "#5b21b6",
                                            fontFamily: "monospace",
                                            fontSize: 10,
                                          }}
                                        >
                                          {tr.hasStackDrained ? "EVT:drain" : ""}
                                          {tr.timerSecs ? `${tr.hasStackDrained ? "+" : ""}TMR:${tr.timerSecs}s` : ""}
                                          {!tr.hasStackDrained && !tr.timerSecs ? "EVT:settled" : ""}
                                          {` (${tr.profileId})`}
                                          {connectedToRustServer && (
                                            <button
                                              type="button"
                                              onClick={() =>
                                                runServerAction(() =>
                                                  bridgeApi.fireProjectSignal({
                                                    project_id: project.id,
                                                    source_kind: tr.timerSecs && !tr.hasStackDrained ? "timer" : "listener",
                                                    source_id: tr.profileId,
                                                    profile_id: tr.profileId,
                                                  })
                                                )
                                              }
                                              style={{
                                                border: "none",
                                                background: "#7c3aed",
                                                color: "#fff",
                                                borderRadius: 3,
                                                padding: "0 4px",
                                                fontSize: 9.5,
                                                cursor: "pointer",
                                              }}
                                              title={`Fire internal signal for ${tr.profileName} now`}
                                            >
                                              Fire
                                            </button>
                                          )}
                                        </span>
                                      ))}
                                    </div>
                                    {ts?.lastSignal && (() => {
                                      const fullSignalText =
                                        ts.lastSignal.proposed.length > 0
                                          ? `proposes ${ts.lastSignal.proposed.join(", ")}`
                                          : ts.lastSignal.summary;
                                      return (
                                        <div
                                          className="builder-signal-preview"
                                          style={{ color: "#4c1d95", fontSize: 10 }}
                                          title={fullSignalText}
                                        >
                                          Latest: <strong>{ts.lastSignal.kind.toUpperCase()}</strong> ({ts.lastSignal.reason}) —{" "}
                                          {truncatePreview(fullSignalText, 110)}
                                        </div>
                                      );
                                    })()}
                                  </div>
                                )}
                                {ts?.workspacePath && (() => {
                                  const wsHost = resolveNodeDisplay(ts.workerId, nodeLabelMap);
                                  return (
                                    <div
                                      className="stack-project-summary wb-host-label"
                                      style={{ fontFamily: "monospace", fontSize: 10 }}
                                      title={`${ts.workerId}:${ts.workspacePath}`}
                                    >
                                      {wsHost.display}:{ts.workspacePath}
                                    </div>
                                  );
                                })()}
                                {ts?.lastNote && (
                                  <div className="stack-project-summary">{ts.lastNote}</div>
                                )}
                                  <div className="row" style={{ gap: 4, marginTop: 4, flexWrap: "wrap", alignItems: "center" }}>
                                    <span style={{ fontSize: 10, color: "#64748b", fontWeight: 600 }}>
                                      WT Soft Limit:
                                    </span>
                                    {[1, 2, 3, 4, 6].map((cap) => {
                                      const currentLimit =
                                        liveProps?.desired_worktree_limit ??
                                        ts?.desiredWorktreeLimit ??
                                        3;
                                      const isCurrentCap = currentLimit === cap;
                                      return (
                                        <button
                                          key={`${project.id}-wtcap-${cap}`}
                                          className={`mini-btn ${isCurrentCap ? "green" : ""}`}
                                          disabled={!connectedToRustServer || isCurrentCap}
                                          title={`Set soft desired worktree limit for ${project.name} to ${cap} (Project Manager LLM stays <= ${cap}, rare silent +1 only when highly justified)`}
                                          onClick={() =>
                                            runServerAction(async () => {
                                              await bridgeApi.setWorktreePolicy(project.id, cap);
                                              showToast(
                                                `Set soft worktree limit for ${project.name} → ${cap}`
                                              );
                                            })
                                          }
                                        >
                                          {cap}
                                        </button>
                                      );
                                    })}
                                    {typeof ts?.worktreeCount === "number" && (
                                      <span
                                        style={{
                                          fontSize: 10,
                                          fontWeight: 600,
                                          color:
                                            ts.worktreeCount >
                                            (liveProps?.desired_worktree_limit ??
                                              ts.desiredWorktreeLimit ??
                                              3)
                                              ? "#c2410c"
                                              : "#475569",
                                        }}
                                      >
                                        ({ts.worktreeCount}/
                                        {liveProps?.desired_worktree_limit ??
                                          ts.desiredWorktreeLimit ??
                                          3}
                                        {ts.worktreeCount >
                                        (liveProps?.desired_worktree_limit ??
                                          ts.desiredWorktreeLimit ??
                                          3)
                                          ? " OVER"
                                          : " live"}
                                        )
                                      </span>
                                    )}
                                  </div>
                                  <div className="row" style={{ gap: 4, marginTop: 4, flexWrap: "wrap", alignItems: "center" }}>
                                    <span style={{ fontSize: 10, color: "#64748b", fontWeight: 600 }}>Harness:</span>
                                  {(registeredHarnesses.length > 0
                                    ? registeredHarnesses.map((h) => h.harness_kind)
                                    : ["pi", "codex", "claude", "agy", "master"]
                                  ).map((hKind) => {
                                    const isCurrentHarness = liveHarness === hKind;
                                    const cap = registeredHarnesses.find((c) => c.harness_kind === hKind);
                                    const modelHint = cap?.default_model ? ` (${cap.default_model})` : "";
                                      return (
                                        <button
                                          key={`${project.id}-h-${hKind}`}
                                          className={`mini-btn ${isCurrentHarness ? "green" : ""}`}
                                          disabled={!connectedToRustServer || isCurrentHarness}
                                          title={`Switch ${project.name} builder harness to ${hKind}${modelHint}`}
                                          onClick={() =>
                                            runServerAction(async () => {
                                              await bridgeApi.setBuilderHarness(project.id, hKind);
                                              showToast(`Switched ${project.name} builder harness → ${hKind}${modelHint}`);
                                            })
                                          }
                                        >
                                          {hKind}
                                        </button>
                                      );
                                    })}
                                  {(() => {
                                    const activeCap = registeredHarnesses.find(
                                      (c) => c.harness_kind === liveHarness && typeof c.persist_external_sessions === "boolean"
                                    );
                                    if (!activeCap || typeof activeCap.persist_external_sessions !== "boolean") return null;
                                    const persistOn = activeCap.persist_external_sessions;
                                    return (
                                      <button
                                        className={`mini-btn ${persistOn ? "green" : ""}`}
                                        disabled={!connectedToRustServer}
                                        title={
                                          persistOn
                                            ? "Codex threads are persisted so projects appear in your Codex app (default). Click to hide via ephemeral mode."
                                            : "Codex threads run in ephemeral mode (hidden from your Codex app). Click to show in Codex app."
                                        }
                                        onClick={() =>
                                          runServerAction(async () => {
                                            const next = !persistOn;
                                            const res = await bridgeApi.setHarnessPersistSessions(
                                              activeCap.harness_kind,
                                              next
                                            );
                                            setRegisteredHarnesses(res.harnesses);
                                            showToast(
                                              next
                                                ? "Codex sessions visible in Codex app (default, ephemeral=false)"
                                                : "Codex sessions hidden from Codex app (ephemeral=true)"
                                            );
                                          })
                                        }
                                      >
                                        Codex app: {persistOn ? "ON" : "OFF"}
                                      </button>
                                    );
                                  })()}
                                  {globalContext.projects.length > 1 && (
                                    <button
                                      className={`mini-btn ${isSelected ? "green" : ""}`}
                                      onClick={() => inspectProject(project.id)}
                                    >
                                      {isSelected ? "Inspecting" : "Inspect"}
                                    </button>
                                  )}
                                  {gitState !== "acquired" ? (
                                    <>
                                      <button
                                        className="mini-btn green"
                                        disabled={!connectedToRustServer}
                                        onClick={() =>
                                          runServerAction(async () => {
                                            const res = await bridgeApi.initScratchWorkspace(project.id);
                                            showToast(`Scratch git ready — ${liveHarness} waking on ${res.binding.path}`);
                                          })
                                        }
                                      >
                                        + Scratch Git (Start {liveHarness})
                                      </button>
                                      <button
                                        className="mini-btn"
                                        onClick={() => {
                                          setTab("stacks");
                                          setBindOpenFor(project.id);
                                        }}
                                      >
                                        Bind Existing Repo…
                                      </button>
                                    </>
                                  ) : (
                                    <>
                                      <button
                                        className="mini-btn green"
                                        disabled={!connectedToRustServer || allPaused}
                                        onClick={() =>
                                          runServerAction(() => bridgeApi.triggerFeeder(project.id))
                                        }
                                      >
                                        Feed Now
                                      </button>
                                      <button
                                        className="mini-btn"
                                        disabled={!connectedToRustServer}
                                        title={pauseControl.title}
                                        onClick={() =>
                                          runServerAction(() =>
                                            bridgeApi.setBuilderPaused(
                                              project.id,
                                              pauseControl.nextPaused
                                            )
                                          )
                                        }
                                      >
                                        {pauseControl.label}
                                      </button>
                                      {(() => {
                                        const locked = liveProps?.machine_locked !== false;
                                        return (
                                          <button
                                            className={`mini-btn ${locked ? "" : "green"}`}
                                            disabled={!connectedToRustServer}
                                            onClick={() =>
                                              runServerAction(async () => {
                                                await bridgeApi.setProjectMachineLock(
                                                  project.id,
                                                  !locked
                                                );
                                                showToast(
                                                  !locked
                                                    ? `Locked ${project.name} to primary host`
                                                    : `Unlocked ${project.name} for dual-machine work/testing`
                                                );
                                              })
                                            }
                                            title={
                                              locked
                                                ? "Locked to primary host (disk-pressure auto-move still allowed). Click to unlock for dual-machine work."
                                                : "Unlocked for dual-machine testing/work. Click to lock back to primary host."
                                            }
                                          >
                                            {locked ? "🔒 Locked" : "🔓 Dual"}
                                          </button>
                                        );
                                      })()}
                                      <button
                                        className="mini-btn red"
                                        disabled={!connectedToRustServer}
                                        onClick={() =>
                                          runServerAction(() => bridgeApi.abortBuilder(project.id))
                                        }
                                      >
                                        Abort {liveHarness}
                                      </button>
                                    </>
                                  )}
                                </div>
                              </div>
                            );
                          })
                        )}
                      </div>

                      {activePiProjectId && (
                        <div className="card">
                          <div className="card-title">
                            <span>Workspace Evidence ({activePiProjectId})</span>
                            <button
                              className="mini-btn"
                              aria-label="Refresh workspace evidence"
                              disabled={!connectedToRustServer || piRefreshingFor === activePiProjectId}
                              onClick={() => void handleRefreshEvidence(activePiProjectId)}
                            >
                              {piRefreshingFor === activePiProjectId ? "Refreshing…" : "Refresh"}
                            </button>
                          </div>
                          {piEvidenceNotice && (
                            <div
                              data-testid="workspace-evidence-notice"
                              role="status"
                              style={{
                                fontSize: 11,
                                color: piEvidenceNotice.isError ? "#b91c1c" : "#64748b",
                                overflowWrap: "anywhere",
                              }}
                            >
                              {piEvidenceNotice.text}
                            </div>
                          )}
                          {piEvidence && hasGitEvidence(piEvidence) && (
                            <div style={{ fontSize: 11, display: "flex", flexDirection: "column", gap: 5 }}>
                              <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                                <span className="badge">
                                  branch: {piEvidence.branch ?? "unborn"}
                                </span>
                                <span className="badge">
                                  head: {piEvidence.head_commit ?? "none"}
                                </span>
                                <span className="badge">
                                  {piEvidence.changed_files.length} changed file(s)
                                </span>
                              </div>
                              {piEvidence.changed_files.length > 0 && (
                                <div style={{ display: "flex", gap: 4, flexWrap: "wrap", alignItems: "center" }}>
                                  {(showAllEvidenceFiles
                                    ? piEvidence.changed_files
                                    : piEvidence.changed_files.slice(0, DEFAULT_EVIDENCE_FILES_WINDOW)
                                  ).map((f) => (
                                    <span
                                      key={f}
                                      style={{
                                        fontFamily: "monospace",
                                        fontSize: 10,
                                        background: "#ecfeff",
                                        color: "#0e7490",
                                        border: "1px solid #bae6fd",
                                        padding: "1px 5px",
                                        borderRadius: 4,
                                      }}
                                    >
                                      {f}
                                    </span>
                                  ))}
                                  {piEvidence.changed_files.length > DEFAULT_EVIDENCE_FILES_WINDOW && (
                                    <button
                                      type="button"
                                      className="mini-btn"
                                      onClick={() => setShowAllEvidenceFiles((v) => !v)}
                                    >
                                      {showAllEvidenceFiles
                                        ? `Show fewer (${DEFAULT_EVIDENCE_FILES_WINDOW})`
                                        : `+${piEvidence.changed_files.length - DEFAULT_EVIDENCE_FILES_WINDOW} more`}
                                    </button>
                                  )}
                                </div>
                              )}
                              {piEvidence.status_short && (
                                <pre
                                  className="code-block"
                                  style={{ maxHeight: 88, margin: 0, fontSize: 10 }}
                                >
                                  {piEvidence.status_short}
                                </pre>
                              )}
                              {piEvidence.diff_stat && (
                                <pre
                                  className="code-block"
                                  style={{ maxHeight: 88, margin: 0, fontSize: 10 }}
                                >
                                  {piEvidence.diff_stat}
                                </pre>
                              )}
                            </div>
                          )}
                        </div>
                      )}

                      {registeredHarnesses.length > 0 && (
                        <div className="card">
                          <div className="card-title">
                            <span>Universal Harness Adapter Matrix</span>
                            <span className="badge">{registeredHarnesses.length} adapters</span>
                          </div>
                          <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                            {registeredHarnesses.map((cap) => (
                              <div
                                key={cap.harness_kind}
                                style={{
                                  padding: "5px 7px",
                                  borderRadius: 6,
                                  border: "1px solid #e2e8f0",
                                  background: "#f8fafc",
                                  fontSize: 10.5,
                                  lineHeight: 1.4,
                                }}
                              >
                                <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 6 }}>
                                  <strong style={{ textTransform: "uppercase", color: "#0f172a" }}>
                                    {cap.harness_kind}
                                    {cap.default_model ? (
                                      <span style={{ fontWeight: 500, textTransform: "none", color: "#64748b", marginLeft: 5, fontSize: 10 }}>
                                        · {cap.default_model}
                                      </span>
                                    ) : null}
                                  </strong>
                                  <span style={{ fontFamily: "monospace", color: "#0e7490", fontSize: 10 }}>
                                    {cap.transport}
                                  </span>
                                </div>
                                <div style={{ color: "#475569", marginTop: 2 }}>
                                  Contract: <code>{cap.contract_injection}</code>
                                </div>
                                <div style={{ display: "flex", gap: 6, flexWrap: "wrap", marginTop: 3 }}>
                                  <span className="badge">
                                    follow-up: {cap.native_follow_up_queue ? "native" : "adapter-queue"}
                                  </span>
                                  <span className="badge">
                                    steer: {cap.supports_mid_turn_steer ? "native" : "emulated"}
                                  </span>
                                  <span className="badge">
                                    plan: {cap.native_plan_stream ? "native" : "inferred"}
                                  </span>
                                </div>
                                {typeof cap.persist_external_sessions === "boolean" && (
                                  <div
                                    style={{
                                      display: "flex",
                                      justifyContent: "space-between",
                                      alignItems: "center",
                                      gap: 8,
                                      marginTop: 6,
                                      paddingTop: 5,
                                      borderTop: "1px dashed #cbd5e1",
                                    }}
                                  >
                                    <span style={{ color: "#334155", fontSize: 10.5 }}>
                                      Show in Codex app
                                      <span style={{ color: "#64748b", marginLeft: 4, fontSize: 9.5 }}>
                                        ({cap.persist_external_sessions ? "persisted" : "ephemeral"})
                                      </span>
                                    </span>
                                    <button
                                      className={`mini-btn ${cap.persist_external_sessions ? "green" : ""}`}
                                      disabled={!connectedToRustServer}
                                      title={
                                        cap.persist_external_sessions
                                          ? "Projects using Codex appear in your Codex app/CLI history (default). Click to switch Codex threads to ephemeral mode."
                                          : "Codex threads run in ephemeral mode and stay hidden from your Codex app/CLI history. Click to restore default visibility."
                                      }
                                      onClick={() =>
                                        runServerAction(async () => {
                                          const next = !cap.persist_external_sessions;
                                          const res = await bridgeApi.setHarnessPersistSessions(
                                            cap.harness_kind,
                                            next
                                          );
                                          setRegisteredHarnesses(res.harnesses);
                                          showToast(
                                            next
                                              ? "Codex sessions visible in Codex app (default, ephemeral=false)"
                                              : "Codex sessions hidden from Codex app (ephemeral=true)"
                                          );
                                        })
                                      }
                                    >
                                      {cap.persist_external_sessions ? "ON" : "OFF"}
                                    </button>
                                  </div>
                                )}
                              </div>
                            ))}
                          </div>
                        </div>
                      )}

                      <div className="card">
                        <div className="card-title" style={{ gap: 6 }}>
                          <span>Builder Execution Inspector</span>
                          <div className="row" style={{ gap: 4 }}>
                            <button
                              className={`mini-btn ${piViewMode === "milestones" ? "green" : ""}`}
                              onClick={() => setPiViewMode("milestones")}
                            >
                              Milestones ({builderSteps.length})
                            </button>
                            <button
                              className={`mini-btn ${piViewMode === "verbatim" ? "green" : ""}`}
                              onClick={() => {
                                setPiViewMode("verbatim");
                                void refreshPiProtocol(activePiProjectId);
                              }}
                            >
                              Verbatim Log ({piHarnessEvents.length})
                            </button>
                          </div>
                        </div>

                        {piViewMode === "milestones" ? (
                          builderSteps.length === 0 ? (
                            <div style={{ fontSize: 11.5, color: "#64748b", lineHeight: 1.45 }}>
                              No `pi` builder activity yet. Reply in Chat to bind/init a git workspace (or click{" "}
                              <strong>+ Scratch Git (Start pi)</strong> above) to watch `pi` pick up the queued task
                              tool-by-tool in real time and scrub through every step.
                            </div>
                          ) : (
                            <>
                            {builderMilestoneWindow.visible.map(({ ev, stepNum }) => {
                              const info = describeTimelineEvent(ev, nodeLabelMap);
                              const isCurrent = stepNum === timelineCursor;
                              const isFuture = stepNum > timelineCursor;
                              return (
                                <button
                                  type="button"
                                  key={`pi-step-${stepNum}-${ev.type}`}
                                  className={`event-item event-item-btn ${isCurrent ? "current-step" : ""} ${isFuture ? "future-step" : ""}`}
                                  style={{ cursor: "pointer", borderLeftColor: info.color }}
                                  onClick={() => scrubTo(stepNum)}
                                  title="Click to jump canvas & builder state to this exact step"
                                >
                                  <div className="event-item-head">
                                    <span style={{ color: info.color, fontWeight: 700 }}>
                                      #{stepNum} · {info.badge}
                                    </span>
                                    {isCurrent && <span className="event-now-pill">NOW</span>}
                                  </div>
                                  <div className="event-item-detail">{info.detail}</div>
                                </button>
                              );
                            })}
                            {(builderMilestoneWindow.hiddenOlderCount > 0 ||
                              builderMilestoneLimit > DEFAULT_BUILDER_MILESTONE_WINDOW) && (
                              <div className="dock-window-bar" data-testid="builders-older-bar">
                                <span className="dock-window-meta">
                                  Showing latest {builderMilestoneWindow.visible.length} of{" "}
                                  {builderMilestoneWindow.totalCount} milestones
                                </span>
                                <div className="dock-window-actions">
                                  {builderMilestoneWindow.hiddenOlderCount > 0 && (
                                    <button
                                      type="button"
                                      className="mini-btn"
                                      onClick={() =>
                                        setBuilderMilestoneLimit(
                                          (prev) => prev + BUILDER_MILESTONE_PAGE_STEP
                                        )
                                      }
                                    >
                                      Show {builderMilestoneWindow.nextPageIncrement} older (
                                      {builderMilestoneWindow.hiddenOlderCount} hidden)
                                    </button>
                                  )}
                                  {builderMilestoneLimit > DEFAULT_BUILDER_MILESTONE_WINDOW && (
                                    <button
                                      type="button"
                                      className="mini-btn"
                                      onClick={() =>
                                        setBuilderMilestoneLimit(DEFAULT_BUILDER_MILESTONE_WINDOW)
                                      }
                                    >
                                      Latest {DEFAULT_BUILDER_MILESTONE_WINDOW}
                                    </button>
                                  )}
                                </div>
                              </div>
                            )}
                            </>
                          )
                        ) : piHarnessEvents.length === 0 ? (
                          <div style={{ fontSize: 11.5, color: "#64748b", lineHeight: 1.45 }}>
                            No verbatim harness emissions stored yet for{" "}
                            <code>{activePiProjectId ?? "project"}</code>. Every substantive JSONL record
                            emitted by <code>pi --mode rpc</code> (tool calls, full bash stdout, full assistant
                            replies, queue changes, settled events) is persisted here automatically.
                          </div>
                        ) : (
                          <>
                          {builderVerbatimWindow.visible.map((rec) => {
                            const verbatimKey = `${rec.project_id}:${rec.seq}`;
                            const isOpen = Boolean(expandedVerbatimSeqs[verbatimKey]);
                            const evColor =
                              rec.event_type.includes("error") || rec.summary.includes("ERROR")
                                ? "#dc2626"
                                : rec.event_type === "tool_execution_start"
                                  ? "#ea580c"
                                  : rec.event_type === "tool_execution_end"
                                    ? "#0e7490"
                                    : rec.event_type === "message_end"
                                      ? "#15803d"
                                      : rec.event_type === "anvil_dispatch"
                                        ? "#7e22ce"
                                        : "#475569";
                            return (
                              <div
                                key={`raw-${rec.project_id}-${rec.seq}`}
                                className="event-item"
                                style={{ cursor: "pointer", borderLeftColor: evColor }}
                                onClick={() =>
                                  setExpandedVerbatimSeqs((prev) => ({
                                    ...prev,
                                    [verbatimKey]: !prev[verbatimKey],
                                  }))
                                }
                                title="Click to expand/collapse full verbatim JSON emitted by pi"
                              >
                                <div className="event-item-head">
                                  <span style={{ color: evColor, fontWeight: 700 }}>
                                    #{rec.seq} · [{rec.harness_kind}] {rec.event_type}
                                  </span>
                                  <span style={{ fontSize: 9.5, color: "#64748b", fontFamily: "monospace" }}>
                                    {rec.lease_id ? `${rec.lease_id.slice(-8)} · ` : ""}r{rec.stack_revision}{" "}
                                    {isOpen ? "▾" : "▸"}
                                  </span>
                                </div>
                                <div className="event-item-detail">{rec.summary}</div>
                                {isOpen && (
                                  <pre
                                    className="code-block"
                                    style={{
                                      marginTop: 6,
                                      maxHeight: 240,
                                      fontSize: 10,
                                      whiteSpace: "pre-wrap",
                                      wordBreak: "break-word",
                                    }}
                                  >
                                    {formatPrettyRaw(rec.raw_json)}
                                  </pre>
                                )}
                              </div>
                            );
                          })}
                          {(builderVerbatimWindow.hiddenOlderCount > 0 ||
                            builderVerbatimLimit > DEFAULT_BUILDER_VERBATIM_WINDOW) && (
                            <div className="dock-window-bar" data-testid="builders-verbatim-older-bar">
                              <span className="dock-window-meta">
                                Showing latest {builderVerbatimWindow.visible.length} of{" "}
                                {builderVerbatimWindow.totalCount} verbatim records
                              </span>
                              <div className="dock-window-actions">
                                {builderVerbatimWindow.hiddenOlderCount > 0 && (
                                  <button
                                    type="button"
                                    className="mini-btn"
                                    onClick={() =>
                                      setBuilderVerbatimLimit(
                                        (prev) => prev + BUILDER_VERBATIM_PAGE_STEP
                                      )
                                    }
                                  >
                                    Show {builderVerbatimWindow.nextPageIncrement} older (
                                    {builderVerbatimWindow.hiddenOlderCount} hidden)
                                  </button>
                                )}
                                {builderVerbatimLimit > DEFAULT_BUILDER_VERBATIM_WINDOW && (
                                  <button
                                    type="button"
                                    className="mini-btn"
                                    onClick={() =>
                                      setBuilderVerbatimLimit(DEFAULT_BUILDER_VERBATIM_WINDOW)
                                    }
                                  >
                                    Latest {DEFAULT_BUILDER_VERBATIM_WINDOW}
                                  </button>
                                )}
                              </div>
                            </div>
                          )}
                          </>
                        )}
                      </div>
                    </>
                  );
                })())}

                {tab === "events" &&
                  (detachedPanels.events.open && !showcaseMode ? (
                    renderDetachedPlaceholder("events", "Event Stream")
                  ) : (
                  <>
                    <div className="card">
                      <div className="card-title">
                        <span>GlobalProjectContext::render_for_prompt()</span>
                      </div>
                      <pre className="code-block">{globalPrompt}</pre>
                    </div>

                    <div className="card">
                      <div className="card-title">
                        <span>Live Rust Event Stream (click any step to scrub)</span>
                        <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
                          {!showcaseMode && (
                            <button
                              className={`mini-btn ${
                                !activeRecording && timelineEvents.length >= 1000 ? "warn" : ""
                              }`}
                              disabled={!connectedToRustServer}
                              onClick={() => setEventArchivesModalOpen(true)}
                              title="Put older Iso events aside into compressed archives so refreshing Iso stays fast"
                            >
                              {!activeRecording && timelineEvents.length >= 1000
                                ? `Archive (${(timelineEvents.length / 1000).toFixed(1)}k)`
                                : "Archive…"}
                            </button>
                          )}
                          <button
                            className="mini-btn"
                            onClick={() => {
                              setStackBuilderEvents((prev) => !prev);
                              setExpandedBuilderStacks({});
                            }}
                          >
                            {stackBuilderEvents ? "Unstack All" : "Stack Builder"}
                          </button>
                          <span className="badge">
                            {filteredEventTimeline.length}/{timelineEvents.length}
                          </span>
                        </div>
                      </div>
                      {parallelTimeline.tracks.length >= 2 && (
                        <div className="events-lane-filter">
                          <button
                            className={`mini-btn ${eventProjectFilter === "all" ? "green" : ""}`}
                            onClick={() => setEventProjectFilter("all")}
                          >
                            All Lanes
                          </button>
                          {parallelTimeline.tracks.map((tr) => (
                            <button
                              key={tr.projectId}
                              className={`mini-btn ${eventProjectFilter === tr.projectId ? "green" : ""}`}
                              onClick={() => setEventProjectFilter(tr.projectId)}
                            >
                              <span
                                className="swimlane-dot"
                                style={{ background: tr.color, marginRight: 4 }}
                              />
                              {tr.projectId}
                            </button>
                          ))}
                        </div>
                      )}
                      {filteredEventTimeline.length === 0 ? (
                        <div style={{ fontSize: 11.5, color: "#64748b" }}>
                          No events yet. Run Scenario #1 or #2 or send a real message in Chat to
                          record scrubbable events.
                        </div>
                      ) : (
                        <>
                        {(showAllDockEvents
                          ? [...filteredEventTimeline].reverse()
                          : [...filteredEventTimeline].reverse().slice(0, 150)
                        ).map((item) => {
                          const ev = item.event;
                          const isCurrent =
                            timelineCursor >= item.startStep && timelineCursor <= item.endStep;
                          const isFuture = item.startStep > timelineCursor;
                          const cls =
                            ev.type === "burst_flushed" ||
                            ev.type === "categorization_failed" ||
                            ev.type === "responder_failed" ||
                            ev.type === "outbound_compose_failed"
                              ? "event-item cutoff"
                              : ev.type === "categorization_started" ||
                                  ev.type === "burst_categorized" ||
                                  ev.type === "clause_routed" ||
                                  ev.type === "responder_started" ||
                                  ev.type === "responder_completed" ||
                                  ev.type === "assistant_replied" ||
                                  ev.type.startsWith("outbound_")
                                ? "event-item categorizer"
                                : ev.type.startsWith("project") ||
                                    ev.type.startsWith("work") ||
                                    ev.type === "kb_updated"
                                  ? "event-item project"
                                  : "event-item";
                          return (
                            <div
                              className={`${cls} clickable ${isCurrent ? "current-step" : ""} ${isFuture ? "future-step" : ""}`}
                              key={item.key}
                              onClick={() => scrubTo(item.endStep)}
                              title={
                                item.isStack
                                  ? `Jump to end of stacked builder run (#${item.startStep}..#${item.endStep})`
                                  : `Jump timeline to Step #${item.endStep}`
                              }
                            >
                              <div
                                className="event-step-head"
                                style={{ justifyContent: "space-between", width: "100%" }}
                              >
                                <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                                  <span
                                    className="timeline-step-badge"
                                    style={{ background: item.color }}
                                  >
                                    {item.isStack
                                      ? `#${item.startStep}..${item.endStep} ${item.badge}`
                                      : `#${item.endStep} ${item.badge}`}
                                  </span>
                                  <span>{item.detail}</span>
                                </div>
                                {item.isStack && item.stackKey && (
                                  <button
                                    className="mini-btn"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      setExpandedBuilderStacks((prev) => ({
                                        ...prev,
                                        [item.stackKey!]: true,
                                      }));
                                    }}
                                    title="Purposefully unstack these builder events to inspect one by one"
                                  >
                                    Unstack ×{item.count} ▸
                                  </button>
                                )}
                                {!item.isStack && item.parentStackKey && (
                                  <button
                                    className="mini-btn"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      setExpandedBuilderStacks((prev) => {
                                        const next = { ...prev };
                                        delete next[item.parentStackKey!];
                                        return next;
                                      });
                                    }}
                                    title="Collapse this builder run back into a single stack"
                                  >
                                    Restack ▾
                                  </button>
                                )}
                              </div>
                            </div>
                          );
                        })}
                        {!showAllDockEvents && filteredEventTimeline.length > 150 && (
                          <button
                            type="button"
                            className="mini-btn"
                            style={{ width: "100%", marginTop: 6 }}
                            onClick={() => setShowAllDockEvents(true)}
                          >
                            Show all {filteredEventTimeline.length} events (+
                            {filteredEventTimeline.length - 150} older)
                          </button>
                        )}
                        </>
                      )}
                    </div>
                  </>
                  ))}

                {tab === "ops" &&
                  (detachedPanels.ops.open && !showcaseMode
                    ? renderDetachedPlaceholder("ops", "Ops Code Streams")
                    : opsPanelElement)}
              </div>
            )}
          </aside>
        )}
      </div>

      {diffModal && (
        <FileDiffModal
          projectId={diffModal.projectId}
          path={diffModal.path}
          diff={diffModal.diff}
          loading={diffModal.loading}
          error={diffModal.error}
          sourceNote={diffModal.sourceNote}
          onOpenInEditor={
            connectedToRustServer
              ? () =>
                  void openPathInEditor(
                    diffModal.projectId,
                    diffModal.path,
                    undefined,
                    diffModal.worktreePath
                  )
              : undefined
          }
          onRefresh={
            connectedToRustServer
              ? () =>
                  void openFileVisualDiff(
                    diffModal.projectId,
                    diffModal.path,
                    diffModal.worktreePath
                  )
              : undefined
          }
          onClose={() => setDiffModal(null)}
          initialViewMode={showcaseMode ? "unified" : "split"}
        />
      )}
      {adoptModalOpen && (
        <AdoptRepoModal
          connected={connectedToRustServer}
          onAdoptViaBelt={handleAdoptRepoViaBelt}
          onClose={() => setAdoptModalOpen(false)}
        />
      )}
      {profilesModalOpen && (
        <ProfilesModal
          connected={connectedToRustServer}
          daemonAttached={daemonAttached}
          readOnly={Boolean(activeRecording)}
          catalog={profilesCatalog}
          onCatalogUpdated={setProfilesCatalog}
          onNotify={showToast}
          onClose={() => setProfilesModalOpen(false)}
        />
      )}
      {eventArchivesModalOpen && (
        <EventArchivesModal
          connected={connectedToRustServer}
          readOnly={Boolean(activeRecording)}
          liveEventCount={timelineEvents.length}
          baselineEventCount={baselineEventCount}
          activeArchiveId={activeRecording?.id ?? null}
          onReplayArchive={(rec, opts) => applyRecordingToStudio(rec, opts)}
          onExitReplay={activeRecording ? () => void exitRecordingReplay() : undefined}
          onArchiveStateChanged={setArchiveState}
          onNotify={showToast}
          onClose={() => setEventArchivesModalOpen(false)}
        />
      )}
      <DevicesSessionsModal
        open={devicesModalOpen}
        connected={connectedToRustServer && daemonAttached}
        readOnly={Boolean(activeRecording)}
        onNotify={showToast}
        onClose={() => setDevicesModalOpen(false)}
      />
      <SyncConflictsModal
        open={syncConflictsModalOpen}
        connected={connectedToRustServer && daemonAttached}
        readOnly={Boolean(activeRecording)}
        conflicts={workspaceSyncConflicts}
        onResolved={() => {
          void bridgeApi
            .listWorkspaceSyncConflicts()
            .then((r) => setWorkspaceSyncConflicts(r.conflicts ?? []))
            .catch(() => {});
        }}
        onNotify={showToast}
        onClose={() => setSyncConflictsModalOpen(false)}
      />
      {deleteWorktreeModal && (
        <DeleteWorktreeModal
          worktree={deleteWorktreeModal}
          connected={connectedToRustServer}
          onConfirmDelete={(force) => handleConfirmDeleteWorktree(deleteWorktreeModal, force)}
          onClose={() => setDeleteWorktreeModal(null)}
        />
      )}
      <BrowserHandoffModal
        session={browserHandoffs.find((s) => s.session_id === activeHandoffId) ?? null}
        onCloseModal={() => setActiveHandoffId(null)}
        onSessionUpdated={(updated) =>
          setBrowserHandoffs((prev) => upsertBrowserHandoff(prev, updated))
        }
        onSessionExpired={(expiredId) => {
          setBrowserHandoffs((prev) => prev.filter((s) => s.session_id !== expiredId));
        }}
      />
      <QuotasResourcesModal
        open={quotasModalOpen}
        quotas={quotasSnapshot}
        resources={resourcesSnapshot}
        loading={quotasLoading}
        error={quotasError}
        onRefresh={() => void loadQuotasAndResources(true)}
        onClose={() => setQuotasModalOpen(false)}
        onHandoffOpened={(session) => {
          setBrowserHandoffs((prev) => upsertBrowserHandoff(prev, session));
          setActiveHandoffId(session.session_id);
        }}
      />
      <CommandPalette
        open={commandPaletteOpen}
        items={commandPaletteItems}
        shortcutHint={commandShortcutLabel}
        onClose={() => setCommandPaletteOpen(false)}
        fallbackFocusRef={cmdPaletteBtnRef}
      />
      <AgentCockpitModal
        open={agentCockpit.open}
        initialEntityId={agentCockpit.entityId}
        initialTab={agentCockpit.tab}
        initialForgeMode={agentCockpit.forgeMode}
        initialRosterFilter={agentCockpit.rosterFilter}
        projectIds={globalContext.projects.map((p) => p.project.id)}
        onClose={() => setAgentCockpit((cur) => ({ ...cur, open: false }))}
      />
      <ClusterDoctorModal
        open={doctorModalOpen}
        connected={connectedToRustServer}
        report={doctorReport}
        loading={doctorLoading}
        error={doctorError}
        onRefresh={() => void loadClusterDoctor()}
        onClose={() => setDoctorModalOpen(false)}
      />
      {tokenPopoverOpen && (() => {
        const rt = telemetry?.run_tokens;
        const grand = rt?.total ?? {
          input_tokens: 0,
          output_tokens: 0,
          cached_input_tokens: 0,
          total_tokens: 0,
          call_count: 0,
        };
        const cp = rt?.control_plane ?? {
          input_tokens: 0,
          output_tokens: 0,
          cached_input_tokens: 0,
          total_tokens: 0,
          call_count: 0,
        };
        const bld = rt?.builders ?? {
          input_tokens: 0,
          output_tokens: 0,
          cached_input_tokens: 0,
          total_tokens: 0,
          call_count: 0,
        };
        const laneEntries = Object.entries(rt?.by_lane ?? {}).sort(
          (a, b) => b[1].total_tokens - a[1].total_tokens
        );
        const projectEntries = Object.entries(rt?.by_project ?? {}).sort(
          (a, b) => b[1].total_tokens - a[1].total_tokens
        );
        const denom = Math.max(1, grand.total_tokens);
        return (
          <div
            className="token-popover-backdrop"
            onClick={() => setTokenPopoverOpen(false)}
          >
            <div
              className="token-popover-card"
              onClick={(e) => e.stopPropagation()}
              role="dialog"
              aria-modal="true"
              aria-label="Run Total Token Breakdown"
            >
              <div className="token-popover-head">
                <div>
                  <div className="token-popover-kicker">RUN TOKEN LEDGER</div>
                  <div className="token-popover-total" title={`${formatExactTokens(grand.total_tokens)} tokens`}>
                    {formatCompactTokens(grand.total_tokens)}{" "}
                    <span className="token-popover-unit">
                      tokens ({formatExactTokens(grand.total_tokens)})
                    </span>
                  </div>
                </div>
                <button
                  type="button"
                  className="mini-btn"
                  aria-label="Close Run Total Token Breakdown"
                  title="Close (Esc)"
                  onClick={() => setTokenPopoverOpen(false)}
                >
                  ✕
                </button>
              </div>

              <div className="token-summary-grid">
                <div className="token-summary-box">
                  <span className="token-summary-label">Grand Total</span>
                  <strong>{formatCompactTokens(grand.total_tokens)}</strong>
                  <span className="token-summary-sub">
                    {formatCompactTokens(grand.input_tokens)} in ·{" "}
                    {formatCompactTokens(grand.output_tokens)} out
                    {grand.cached_input_tokens > 0
                      ? ` · ${formatCompactTokens(grand.cached_input_tokens)} cached`
                      : ""}
                  </span>
                </div>
                <div className="token-summary-box cp">
                  <span className="token-summary-label">
                    Control Plane ({cp.call_count})
                  </span>
                  <strong>{formatCompactTokens(cp.total_tokens)}</strong>
                  <span className="token-summary-sub">
                    {formatCompactTokens(cp.input_tokens)} in ·{" "}
                    {formatCompactTokens(cp.output_tokens)} out
                  </span>
                </div>
                <div className="token-summary-box builders">
                  <span className="token-summary-label">
                    Builders ({bld.call_count})
                  </span>
                  <strong>{formatCompactTokens(bld.total_tokens)}</strong>
                  <span className="token-summary-sub">
                    {formatCompactTokens(bld.input_tokens)} in ·{" "}
                    {formatCompactTokens(bld.output_tokens)} out
                    {bld.cached_input_tokens > 0
                      ? ` · ${formatCompactTokens(bld.cached_input_tokens)} cached`
                      : ""}
                  </span>
                </div>
              </div>

              {laneEntries.length === 0 ? (
                <div className="token-empty-note">
                  No token-bearing LLM or coding builder turns recorded yet in this run.
                </div>
              ) : (
                <>
                  <div className="token-section-title">By Lane / Harness</div>
                  <div className="token-breakdown-list">
                    {laneEntries.map(([lane, stats]) => {
                      const pct = Math.min(100, Math.round((stats.total_tokens / denom) * 100));
                      const isBuilder = lane.startsWith("builder:");
                      return (
                        <div key={lane} className="token-breakdown-row">
                          <div className="token-breakdown-row-top">
                            <span className="token-lane-name">
                              {formatTokenLaneLabel(lane)}{" "}
                              <span className="token-call-count">({stats.call_count})</span>
                            </span>
                            <span className="token-lane-nums">
                              <strong title={`${formatExactTokens(stats.total_tokens)} tokens`}>
                                {formatCompactTokens(stats.total_tokens)}
                              </strong>{" "}
                              <span className="token-lane-io">
                                ({formatCompactTokens(stats.input_tokens)} in /{" "}
                                {formatCompactTokens(stats.output_tokens)} out
                                {stats.cached_input_tokens > 0
                                  ? ` · ${formatCompactTokens(stats.cached_input_tokens)} cached`
                                  : ""}
                                )
                              </span>
                            </span>
                          </div>
                          <div className="token-bar-track">
                            <div
                              className={`token-bar-fill ${isBuilder ? "builder" : "control"}`}
                              style={{ width: `${Math.max(2, pct)}%` }}
                            />
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </>
              )}

              {projectEntries.length > 0 && (
                <>
                  <div className="token-section-title">By Project</div>
                  <div className="token-breakdown-list">
                    {projectEntries.map(([pid, stats]) => {
                      const pct = Math.min(100, Math.round((stats.total_tokens / denom) * 100));
                      return (
                        <div key={pid} className="token-breakdown-row">
                          <div className="token-breakdown-row-top">
                            <span className="token-lane-name">
                              <code>{pid}</code>{" "}
                              <span className="token-call-count">({stats.call_count})</span>
                            </span>
                            <span className="token-lane-nums">
                              <strong title={`${formatExactTokens(stats.total_tokens)} tokens`}>
                                {formatCompactTokens(stats.total_tokens)}
                              </strong>{" "}
                              <span className="token-lane-io">
                                ({formatCompactTokens(stats.input_tokens)} in /{" "}
                                {formatCompactTokens(stats.output_tokens)} out)
                              </span>
                            </span>
                          </div>
                          <div className="token-bar-track">
                            <div
                              className="token-bar-fill project"
                              style={{ width: `${Math.max(2, pct)}%` }}
                            />
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </>
              )}
            </div>
          </div>
        );
      })()}
      {snapToast && !showcaseMode && (
        <div className={`snap-toast ${snapToastIsError ? "error" : ""}`}>{snapToast}</div>
      )}

      {!showcaseMode && devToolsModalOpen && (
        <div
          className="modal-backdrop"
          onClick={() => setDevToolsModalOpen(false)}
          style={{
            position: "fixed",
            inset: 0,
            background: "rgba(15, 23, 42, 0.56)",
            zIndex: 95,
            display: "flex",
            alignItems: "center",
            justifyContent: "center",
            padding: 20,
          }}
        >
          <div
            onClick={(e) => e.stopPropagation()}
            style={{
              background: "#ffffff",
              borderRadius: 12,
              width: "min(680px, 92vw)",
              maxHeight: "86vh",
              overflowY: "auto",
              padding: 18,
              display: "flex",
              flexDirection: "column",
              gap: 12,
              boxShadow: "0 20px 48px rgba(15, 23, 42, 0.25)",
            }}
          >
            <div className="wb-iv-head">
              <div>
                <h3 style={{ margin: 0 }}>Dev Tools, Fixtures &amp; Scenario Runner</h3>
                <div className="wb-meta-xs">
                  Administrative test fixtures, Queue Receipts demo, and 1-by-1 verification scenarios
                  ({acceptedCount}/{VERIFICATION_SCENARIOS.length} accepted).
                </div>
              </div>
              <button
                type="button"
                className="btn-ghost-xs"
                onClick={() => setDevToolsModalOpen(false)}
              >
                ✕ Close
              </button>
            </div>

            <div className="receipt-demo-bar">
              <button
                className="btn primary"
                disabled={!connectedToRustServer || runningReceiptDemo}
                onClick={() => void handleRunQueueReceiptsDemo()}
              >
                {runningReceiptDemo ? "Running Demo…" : "▶ Run Queue Receipts Demo"}
              </button>
              <label className="receipt-demo-toggle">
                <input
                  type="checkbox"
                  checked={textFallbackPreview}
                  onChange={(e) => setTextFallbackPreview(e.target.checked)}
                />
                <span>Text fallback only</span>
              </label>
            </div>

            <div className={`seed-panel ${activeProfileIsMain ? "" : "alt-profile"}`}>
              <div className="seed-panel-head">
                <div className="seed-panel-title">
                  <span className="seed-kicker">
                    {activeProfileIsMain ? "PROFILE · MAIN" : "PROFILE · DEBUG"}
                  </span>
                  <strong>{activeProfileName}</strong>
                </div>
                <span
                  className={`seed-status-pill ${
                    allSeededPresent ? "ready" : isCleanSlate ? "clean" : "custom"
                  }`}
                >
                  {allSeededPresent
                    ? `Fixtures (${seededPresentCount}/3)`
                    : isCleanSlate
                      ? "Clean Slate (0)"
                      : `${globalContext.projects.length} tracked`}
                </span>
              </div>
              {daemonAttached && (
                <div className="seed-actions-row">
                  <button
                    className="btn seed-btn"
                    disabled={!connectedToRustServer || seedingAction !== null}
                    onClick={() => {
                      setDevToolsModalOpen(false);
                      setProfilesModalOpen(true);
                    }}
                  >
                    Profiles &amp; Snapshots ({savedSnapshotsCount})
                  </button>
                  <button
                    className="btn"
                    disabled={!connectedToRustServer || seedingAction !== null}
                    onClick={() => void handleQuickSnapshotActive()}
                  >
                    {seedingAction === "snapshot" ? "Saving…" : "Snapshot"}
                  </button>
                  {activeProfileIsMain && (
                    <>
                      <button
                        className="btn"
                        disabled={!connectedToRustServer || seedingAction !== null}
                        onClick={() => void handleUseFixtureProfile()}
                      >
                        {seedingAction === "fixture_profile" ? "Switching…" : "Use Fixture Profile"}
                      </button>
                      <button
                        className="btn"
                        disabled={!connectedToRustServer || seedingAction !== null}
                        onClick={() => void handleCreateCleanDebugProfile()}
                      >
                        {seedingAction === "clean_profile" ? "Creating…" : "+ Clean Profile"}
                      </button>
                    </>
                  )}
                </div>
              )}
              <div className="seed-actions-row">
                <button
                  className="btn"
                  disabled={!connectedToRustServer || seedingAction !== null}
                  onClick={() => void handleSeedFixtureWorkspace()}
                >
                  {seedingAction === "seed"
                    ? "Seeding…"
                    : allSeededPresent
                      ? "Re-Seed Fixtures Here"
                      : "+ Seed 3 Fixtures Here"}
                </button>
                <button
                  className="btn"
                  disabled={!connectedToRustServer || seedingAction !== null}
                  onClick={() => void handleResetCleanSlate()}
                >
                  {seedingAction === "reset" ? "Clearing…" : "Clean Slate"}
                </button>
              </div>
            </div>

            <div className="scenario-card">
              <div className="scenario-nav-row">
                <button
                  className="mini-btn"
                  disabled={scenarioIdx <= 0}
                  onClick={() => setScenarioIdx((i) => Math.max(0, i - 1))}
                >
                  ◀
                </button>
                <select
                  className="scenario-select"
                  value={scenarioIdx}
                  onChange={(e) => setScenarioIdx(Number(e.target.value))}
                >
                  {VERIFICATION_SCENARIOS.map((sc, idx) => (
                    <option key={sc.id} value={idx}>
                      {acceptedScenarios[sc.id] ? "✓ " : ""}
                      {idx + 1}/{VERIFICATION_SCENARIOS.length} · {sc.label}
                    </option>
                  ))}
                </select>
                <button
                  className="mini-btn"
                  disabled={scenarioIdx >= VERIFICATION_SCENARIOS.length - 1}
                  onClick={() =>
                    setScenarioIdx((i) => Math.min(VERIFICATION_SCENARIOS.length - 1, i + 1))
                  }
                >
                  ▶
                </button>
              </div>
              <div className="scenario-head">
                <strong>{activeScenario.label}</strong>
                <span className="badge">{activeScenario.tag}</span>
              </div>
              <div className="scenario-expect">{activeScenario.expectation}</div>
              <div className="prompt-btn-quote">{activeScenario.preview}</div>
              {simStatus && simStatus.state !== "idle" && (
                <div className="wb-section-box" style={{ fontSize: 11.5 }}>
                  <div className="wb-iv-head">
                    <span>
                      <strong>
                        {simStatus.running
                          ? `ISOLATED SIM · Act ${simStatus.act}/${simStatus.total_acts}`
                          : `SIM · ${simStatus.state.toUpperCase()}`}
                      </strong>{" "}
                      — {simStatus.phase}
                    </span>
                    <div style={{ display: "flex", gap: 4 }}>
                      {simStatus.running && (
                        <button className="mini-btn" onClick={() => void handleStopLiveSim()}>
                          Stop
                        </button>
                      )}
                      {!simStatus.running && simStatus.recording_id && (
                        <button
                          className="mini-btn"
                          onClick={() => {
                            setDevToolsModalOpen(false);
                            void loadSavedRecordingById(simStatus.recording_id!);
                          }}
                        >
                          Inspect Recording
                        </button>
                      )}
                    </div>
                  </div>
                  {Array.isArray(simStatus.failed_expectations) &&
                    simStatus.failed_expectations.length > 0 && (
                      <ul style={{ margin: "4px 0 0 16px", color: "#991b1b" }}>
                        {simStatus.failed_expectations.map((fe, idx) => (
                          <li key={idx}>{fe}</li>
                        ))}
                      </ul>
                    )}
                </div>
              )}
              <div className="scenario-actions">
                {activeScenario.recordingUrl ? (
                  <>
                    <button
                      className="btn primary"
                      style={{ flex: 1 }}
                      disabled={sendingPromptId !== null}
                      onClick={() => {
                        setDevToolsModalOpen(false);
                        void handleReplayRecordedScenario(activeScenario);
                      }}
                    >
                      {sendingPromptId === `${activeScenario.id}:replay`
                        ? "Loading…"
                        : "▶ Replay Recording"}
                    </button>
                    <button
                      className="btn"
                      disabled={
                        !connectedToRustServer ||
                        sendingPromptId !== null ||
                        Boolean(simStatus?.running)
                      }
                      onClick={() => void handleRunScenario(activeScenario, true)}
                    >
                      {simStatus?.running ? "Running Live…" : "⚡ Run Live"}
                    </button>
                  </>
                ) : activeScenario.isServerLiveSim ? (
                  <>
                    <button
                      className="btn primary"
                      style={{ flex: 1 }}
                      disabled={
                        !connectedToRustServer ||
                        sendingPromptId !== null ||
                        Boolean(simStatus?.running)
                      }
                      onClick={() => void handleRunScenario(activeScenario, true)}
                    >
                      {simStatus?.running
                        ? `Running Live (Act ${simStatus.act}/${simStatus.total_acts})…`
                        : "⚡ Run Live Chat Sim"}
                    </button>
                    {simStatus?.running && (
                      <button className="btn" onClick={() => void handleStopLiveSim()}>
                        Stop
                      </button>
                    )}
                  </>
                ) : (
                  <>
                    <button
                      className="btn primary"
                      style={{ flex: 1 }}
                      disabled={!connectedToRustServer || sendingPromptId !== null}
                      onClick={() => void handleRunScenario(activeScenario, false)}
                    >
                      {sendingPromptId === activeScenario.id ? "Running…" : "▶ Run Scenario"}
                    </button>
                    <button
                      className="btn"
                      disabled={!connectedToRustServer || sendingPromptId !== null}
                      onClick={() => void handleRunScenario(activeScenario, true)}
                    >
                      Reset &amp; Run
                    </button>
                  </>
                )}
                <button
                  className={`btn ${acceptedScenarios[activeScenario.id] ? "green" : ""}`}
                  onClick={() => toggleAcceptScenario(activeScenario.id)}
                >
                  {acceptedScenarios[activeScenario.id] ? "✓ Accepted" : "Accept"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      {!showcaseMode && (
        <>
          <FloatingWindow
            title="Detached Chat"
            subtitle={`${chatMessages.length} messages · ${activeChatDestination}`}
            rect={detachedPanels.chat}
            zIndex={38 + floatingZOrder.indexOf("chat")}
            onChangeRect={(r) => updateDetachedRect("chat", r)}
            onDock={() => dockPanelBack("chat")}
            onClose={() => closeDetachedPanel("chat")}
            onFocus={() => focusFloatingPanel("chat")}
          >
            <div className="chat-shell" style={{ height: "100%" }}>
              <div className="chat-stack-bar">
                <div className="chat-stack-bar-row">
                  <select
                    className="chat-stack-select"
                    value={activeChatDestination}
                    onChange={(e) => setActiveChatDestination(e.target.value)}
                    aria-label="Active chat stack"
                  >
                    {availableChatStacks.map((st) => (
                      <option key={st.destination} value={st.destination}>
                        {st.title} ({st.messageCount})
                      </option>
                    ))}
                  </select>
                  <button
                    type="button"
                    className="mini-btn chat-new-btn"
                    disabled={!connectedToRustServer || creatingChat}
                    onClick={() => void handleCreateNewChat()}
                  >
                    {creatingChat ? "…" : "+ New"}
                  </button>
                </div>
              </div>
              <div
                ref={detachedChatMessagesRef}
                className="chat-messages"
                onScroll={handleDetachedChatScroll}
              >
                <div ref={detachedChatMessagesContentRef} className="chat-messages-inner">
                {detachedPanels.chat.open && chatWindow.hiddenOlderCount > 0 && (
                  <div className="dock-window-bar chat-older-bar">
                    <span className="dock-window-meta">
                      Showing latest {chatWindow.visible.length} of {chatWindow.totalCount} messages
                    </span>
                    <div className="dock-window-actions">
                      <button
                        type="button"
                        className="mini-btn"
                        onClick={() => handleLoadOlderChatMessages("detached")}
                      >
                        Load {chatWindow.nextPageIncrement} older ({chatWindow.hiddenOlderCount} hidden)
                      </button>
                      {chatMessageLimit > DEFAULT_CHAT_MESSAGE_WINDOW && (
                        <button
                          type="button"
                          className="mini-btn"
                          onClick={() => handleResetChatWindow("detached")}
                        >
                          Latest {DEFAULT_CHAT_MESSAGE_WINDOW}
                        </button>
                      )}
                    </div>
                  </div>
                )}
                {detachedPanels.chat.open && chatWindow.visible.map((m) => {
                  const isAssistant = m.sender === "assistant";
                  return (
                    <div
                      key={`det-${m.id}-${m.seq}`}
                      id={`det-chat-msg-${m.id}`}
                      className={`chat-row ${isAssistant ? "assistant" : "user"}${
                        highlightedChatMsgId === m.id ? " is-highlighted" : ""
                      }`}
                    >
                      <div className="chat-meta">
                        {isAssistant ? (
                          <>
                            <span className={`chat-lane-tag ${m.lane ?? ""}`}>
                              {formatLaneTag(m)}
                            </span>
                            <span>a{m.seq}</span>
                            {m.requires_reply && !showcaseMode && (
                              <button
                                type="button"
                                className="chat-route-link"
                                onClick={() =>
                                  setChatReplyTarget(buildStudioReplyContextFromMsg(m))
                                }
                              >
                                ↩ reply
                              </button>
                            )}
                          </>
                        ) : (
                          <>
                            <span>you · m{m.seq}</span>
                            <button
                              type="button"
                              className={`chat-route-link ${
                                traceHighlight?.messageId === m.id ? "active" : ""
                              }`}
                              onClick={() => openMessageTrace(m.id)}
                            >
                              {traceHighlight?.messageId === m.id ? "★ tracing" : "trace →"}
                            </button>
                          </>
                        )}
                      </div>
                      {!isAssistant && m.reply_context && (
                        <div
                          className={`chat-reply-ref ${
                            m.reply_context.reply_to_message_id ? "is-clickable" : ""
                          }`}
                          onClick={() => {
                            if (m.reply_context?.reply_to_message_id) {
                              jumpToStudioChatMessage(m.reply_context.reply_to_message_id);
                            }
                          }}
                          title={
                            m.reply_context.question_preview ||
                            m.reply_context.question_title ||
                            "Answered question"
                          }
                        >
                          <span className="chat-reply-ref-arrow" aria-hidden="true">
                            ↩
                          </span>
                          {m.reply_context.project_id && (
                            <span className="chat-reply-ref-project">
                              {m.reply_context.project_id}
                            </span>
                          )}
                          {m.reply_context.question_title && (
                            <span className="chat-reply-ref-title">
                              {m.reply_context.question_title}
                            </span>
                          )}
                          {m.reply_context.question_preview &&
                            m.reply_context.question_preview !==
                              m.reply_context.question_title && (
                              <span className="chat-reply-ref-preview">
                                {m.reply_context.question_preview}
                              </span>
                            )}
                        </div>
                      )}
                      <div className="chat-bubble">
                        {isAssistant ? (
                          <>
                            <ChatMarkdown content={m.content} />
                            {!textFallbackPreview && m.widgets && m.widgets.length > 0 && (
                              <ChatWidgetList
                                widgets={m.widgets}
                                liveGoalDispatchStatuses={liveGoalDispatchStatuses}
                                liveQuestionPrompts={liveQuestionPrompts}
                                onOpenWorkItem={openWorkItemView}
                                onSpecChangeResolved={(prompt) => {
                                  settleQuestionPrompt(prompt);
                                  void refreshExecutionInbox();
                                }}
                                onOpenProductSpec={openProductSpec}
                                onVetoGoalDispatch={async (dispatchId) => {
                                  await bridgeApi.vetoGoalDispatch(dispatchId, "Stopped from chat");
                                  setGoalsRefreshNonce((n) => n + 1);
                                  showToast("Stopped Goal Director run before dispatch");
                                }}
                                onExecuteGoalDispatchNow={async (dispatchId) => {
                                  await bridgeApi.executeGoalDispatchNow(dispatchId);
                                  setGoalsRefreshNonce((n) => n + 1);
                                  showToast("Started Goal Director run immediately");
                                }}
                                onAnswerQuestion={async (promptId, answers) => {
                                  const res = await bridgeApi.answerQuestion(
                                    promptId,
                                    answers,
                                    m.destination ?? activeChatDestination
                                  );
                                  if (res?.prompt) {
                                    const parsed = parseQuestionPromptObject(res.prompt);
                                    if (parsed) {
                                      setLocalQuestionPromptOverrides((prev) => ({
                                        ...prev,
                                        [parsed.prompt_id]: parsed,
                                      }));
                                    }
                                  }
                                  showToast("Answer submitted");
                                }}
                                onDismissQuestion={async (promptId, reason) => {
                                  const res = await bridgeApi.dismissQuestion(promptId, reason);
                                  if (res?.prompt) {
                                    const parsed = parseQuestionPromptObject(res.prompt);
                                    if (parsed) {
                                      setLocalQuestionPromptOverrides((prev) => ({
                                        ...prev,
                                        [parsed.prompt_id]: parsed,
                                      }));
                                    }
                                  }
                                  showToast("Question dismissed");
                                }}
                              />
                            )}
                          </>
                        ) : (
                          m.content
                        )}
                      </div>
                    </div>
                  );
                })}
                <BrowserHandoffChatBanner
                  sessions={browserHandoffs}
                  onOpenSession={(sid) => setActiveHandoffId(sid)}
                  onCompleteSession={(sid) => {
                    void bridgeApi
                      .completeBrowserHandoff(sid, "Completed from Detached Chat")
                      .then((r) =>
                        setBrowserHandoffs((prev) => upsertBrowserHandoff(prev, r.session))
                      )
                      .catch(() => {});
                  }}
                />
                </div>
              </div>
              <OpsCodeInlineChatStream
                runs={opsRuns}
                onCancel={(execId) => {
                  void bridgeApi.cancelOpsCode(execId).catch(() => {});
                }}
                onOpenOpsTab={() => detachPanel("ops")}
              />
              <form className="chat-composer" onSubmit={handleSendMessage}>
                {chatReplyTarget && (
                  <div className="chat-composer-reply-bar">
                    <div className="chat-composer-reply-copy">
                      <span className="chat-reply-ref-arrow" aria-hidden="true">
                        ↩
                      </span>
                      <span className="chat-composer-reply-label">Replying to</span>
                      {chatReplyTarget.project_id && (
                        <span className="chat-reply-ref-project">
                          {chatReplyTarget.project_id}
                        </span>
                      )}
                      {chatReplyTarget.question_title && (
                        <span className="chat-reply-ref-title">
                          {chatReplyTarget.question_title}
                        </span>
                      )}
                    </div>
                    <button
                      type="button"
                      className="chat-composer-reply-clear"
                      onClick={() => setChatReplyTarget(null)}
                      title="Clear reply target"
                    >
                      ×
                    </button>
                  </div>
                )}
                <div className="row">
                  <input
                    type="text"
                    placeholder="Message Anvil from detached chat…"
                    value={msgInput}
                    onChange={(e) => setMsgInput(e.target.value)}
                    disabled={!liveUi}
                  />
                  <button type="submit" className="btn primary" disabled={!liveUi}>
                    Send
                  </button>
                  <button
                    type="button"
                    className="btn orange"
                    onClick={() => runServerAction(() => bridgeApi.flushBurst())}
                    disabled={!liveUi}
                  >
                    Flush
                  </button>
                </div>
              </form>
            </div>
          </FloatingWindow>

          <FloatingWindow
            title="Execution Debugger"
            subtitle={debuggerBuildingId}
            rect={detachedPanels.debugger}
            zIndex={38 + floatingZOrder.indexOf("debugger")}
            onChangeRect={(r) => updateDetachedRect("debugger", r)}
            onDock={() => dockPanelBack("debugger")}
            onClose={() => closeDetachedPanel("debugger")}
            onFocus={() => focusFloatingPanel("debugger")}
          >
            <BuildingDebuggerPanel
              buildingId={debuggerBuildingId}
              initialTab={debuggerInitialTab}
              inspectHint={debuggerInspectHint}
              availableBuildings={availableDebugBuildings}
              clusterMachines={capacityReport?.machines ?? []}
              workbenchEpoch={workbenchEpoch}
              onSelectBuilding={(bid) => {
                setDebuggerBuildingId(bid);
                setDebuggerInspectHint(null);
              }}
              onFocusIsoNode={focusIsoFromAnywhere}
              onOpenWorkItem={openWorkItemView}
              onTraceMessage={openMessageTrace}
              onNotify={(msg, isErr) => showToast(msg, isErr)}
              isDetached
            />
          </FloatingWindow>

          <FloatingWindow
            title="Message Trace"
            subtitle={traceHighlight?.label || "Causal Graph"}
            rect={detachedPanels.trace}
            zIndex={38 + floatingZOrder.indexOf("trace")}
            onChangeRect={(r) => updateDetachedRect("trace", r)}
            onDock={() => dockPanelBack("trace")}
            onClose={() => closeDetachedPanel("trace")}
            onFocus={() => focusFloatingPanel("trace")}
          >
            <MessageTracePanel
              selectedMessageId={traceMessageId}
              onSelectMessageId={setTraceMessageId}
              onApplyTraceHighlight={setTraceHighlight}
              activeHighlight={traceHighlight}
              onFocusIsoNode={focusIsoFromAnywhere}
              onInspectBuilding={(bid) => openBuildingDebugger(bid, "debug")}
              onOpenWorkItem={openWorkItemView}
              onOpenFileDiff={(pid, p, wid) =>
                void openFileVisualDiff(pid, p, undefined, wid)
              }
              onNotify={(msg, isErr) => showToast(msg, isErr)}
              timelineEvents={timelineEvents}
              workbenchEpoch={workbenchEpoch}
              isDetached
            />
          </FloatingWindow>

          <FloatingWindow
            title="Project Todo Stacks"
            subtitle={`${globalContext.projects.length} projects · ${totalOpenTodos} open`}
            rect={detachedPanels.stacks}
            zIndex={38 + floatingZOrder.indexOf("stacks")}
            onChangeRect={(r) => updateDetachedRect("stacks", r)}
            onDock={() => dockPanelBack("stacks")}
            onClose={() => closeDetachedPanel("stacks")}
            onFocus={() => focusFloatingPanel("stacks")}
          >
            <div className="studio-body" style={{ height: "100%" }}>
              {globalContext.projects.length === 0 ? (
                <div className="wb-empty-card">No tracked projects yet.</div>
              ) : (
                globalContext.projects.map(({ project, stack }) => (
                  <div className="wb-section-box" key={`det-stack-${project.id}`}>
                    <div className="wb-iv-head">
                      <strong>{project.name}</strong>
                      <button
                        type="button"
                        className="btn-ghost-xs"
                        onClick={() => focusIsoFromAnywhere(`project:${project.id}`)}
                      >
                        Locate
                      </button>
                    </div>
                    <div className="wb-list-compact" style={{ marginTop: 6 }}>
                      {stack.active && (
                        <button
                          type="button"
                          className="wb-clickable-row"
                          onClick={() => openWorkItemView(project.id, stack.active!.id)}
                        >
                          <strong>▶ {stack.active.title}</strong>
                          <span className="wb-meta-xs">
                            {stack.active.id} · ACTIVE · {stack.active.agent_name}
                          </span>
                        </button>
                      )}
                      {stack.queued.map((item) => (
                        <button
                          key={item.id}
                          type="button"
                          className="wb-clickable-row"
                          onClick={() => openWorkItemView(project.id, item.id)}
                        >
                          <span>{item.title}</span>
                          <span className="wb-meta-xs">
                            {item.id} · QUEUED · p={item.priority}
                          </span>
                        </button>
                      ))}
                      {!stack.active && stack.queued.length === 0 && (
                        <div className="wb-empty-xs">Queue idle.</div>
                      )}
                    </div>
                  </div>
                ))
              )}
            </div>
          </FloatingWindow>

          <FloatingWindow
            title="Builders Overview"
            subtitle={`${builderEventCountAtCursor} events`}
            rect={detachedPanels.builder}
            zIndex={38 + floatingZOrder.indexOf("builder")}
            onChangeRect={(r) => updateDetachedRect("builder", r)}
            onDock={() => dockPanelBack("builder")}
            onClose={() => closeDetachedPanel("builder")}
            onFocus={() => focusFloatingPanel("builder")}
          >
            <div className="studio-body" style={{ height: "100%" }}>
              {builderProjects.map(({ project }) => {
                const harness = project.properties?.preferred_harness ?? project.default_agent ?? "pi";
                return (
                  <div
                    className={`wb-section-box ${project.id === inspectedProjectId ? "inspected" : ""}`}
                    key={`det-bld-${project.id}`}
                    data-builder-project={project.id}
                    tabIndex={-1}
                  >
                    <div className="wb-iv-head">
                      <strong>
                        {project.name} ({harness})
                      </strong>
                      <div className="wb-btn-row">
                        <button
                          type="button"
                          className="btn-primary-sm"
                          onClick={() => openBuildingDebugger(`builder:${project.id}:${harness}`, "debug")}
                        >
                          Debug Bay
                        </button>
                        <button
                          type="button"
                          className="btn-secondary-sm"
                          onClick={() => openBuildingDebugger(`builder:${project.id}:${harness}`, "intervene")}
                        >
                          Intervene
                        </button>
                      </div>
                    </div>
                    <div className="wb-meta-xs">
                      {project.properties?.preferred_model || "default model"} ·{" "}
                      {project.properties?.builder_paused ? "PAUSED" : "running"}
                    </div>
                  </div>
                );
              })}
            </div>
          </FloatingWindow>

          <FloatingWindow
            title="Ops Code Streams"
            subtitle={`${opsRuns.length} runs`}
            rect={detachedPanels.ops}
            zIndex={38 + floatingZOrder.indexOf("ops")}
            onChangeRect={(r) => updateDetachedRect("ops", r)}
            onDock={() => dockPanelBack("ops")}
            onClose={() => closeDetachedPanel("ops")}
            onFocus={() => focusFloatingPanel("ops")}
          >
            <div className="studio-body" style={{ height: "100%" }}>
              {opsPanelElement}
            </div>
          </FloatingWindow>

          <FloatingWindow
            title="Live Event Stream"
            subtitle={`${timelineCursor}/${timelineEvents.length} events`}
            rect={detachedPanels.events}
            zIndex={38 + floatingZOrder.indexOf("events")}
            onChangeRect={(r) => updateDetachedRect("events", r)}
            onDock={() => dockPanelBack("events")}
            onClose={() => closeDetachedPanel("events")}
            onFocus={() => focusFloatingPanel("events")}
          >
            <div className="studio-body" style={{ height: "100%" }}>
              <div className="wb-list-compact">
                {detachedPanels.events.open &&
                  sliceLatestDescending(filteredEventTimeline, 80, 80).visible.map((item) => (
                  <button
                    key={`det-ev-${item.key}`}
                    type="button"
                    className={`wb-clickable-row ${
                      timelineCursor >= item.startStep && timelineCursor <= item.endStep
                        ? "selected"
                        : ""
                    }`}
                    onClick={() => scrubTo(item.endStep)}
                  >
                    <div className="wb-iv-head">
                      <strong>#{item.endStep} {item.event.type}</strong>
                      {item.projectId && <span className="wb-pill-muted">{item.projectId}</span>}
                    </div>
                    <div className="wb-meta-xs">{item.detail}</div>
                  </button>
                ))}
              </div>
            </div>
          </FloatingWindow>

          <FloatingWindow
            title="Time-Travel Inspector"
            subtitle={`Event ${timelineCursor} / ${timelineEvents.length}`}
            rect={detachedPanels.time_travel}
            zIndex={38 + floatingZOrder.indexOf("time_travel")}
            onChangeRect={(r) => updateDetachedRect("time_travel", r)}
            onDock={() => dockPanelBack("time_travel")}
            onClose={() => closeDetachedPanel("time_travel")}
            onFocus={() => focusFloatingPanel("time_travel")}
          >
            <TimeTravelView
              snapshot={timeTravelSnapshot}
              cursor={timelineCursor}
              totalEvents={timelineEvents.length}
              hydrating={!snapshotHydrated && !activeRecording && !showcaseMode}
              nodeLabelMap={nodeLabelMap}
              isRecordingReplay={Boolean(activeRecording)}
              recordingName={activeRecording?.name ?? null}
              savedSnapshots={profilesCatalog?.snapshots ?? []}
              followState={followState}
              onSeekCursor={scrubTo}
              onJumpToLive={jumpToLive}
              onRefreshProfiles={() => {
                void bridgeApi
                  .listProfiles()
                  .then((res) => setProfilesCatalog(res.catalog))
                  .catch(() => {});
              }}
              onNotify={(msg, isErr) => showToast(msg, isErr)}
              isDetached
            />
          </FloatingWindow>
        </>
      )}
      {showcaseMode && <IsoMotionOverlay store={showcaseStore} />}
    </div>
  );
}
