import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { bridgeApi } from "./client";
import { InlineCodeText } from "./InlineCodeText";
import {
  deckEntityOriginBadge,
  deckSearchAliases,
  deckUnitModel,
  deckUnitStats,
  formatCompactTokens,
  humanTrierEngine,
  matchesDeckRosterFilter,
  reconcileDeckSelection,
} from "./studioPolish";
import type {
  AgentDirectoryDto,
  AgentEntityDescriptorDto,
  AgentPrivilege,
  BuildingDebugSnapshotDto,
  BuiltinAttachedToolCatalogEntryDto,
  ContextCompositionReportDto,
  ContextExclusionItemDto,
  ContextSelectionItemDto,
  EfficiencyArchitectResultDto,
  EntityAttachedToolDto,
  EntityAttachedToolKind,
  InterAgentMessageDto,
  ModelExpertiseEntryDto,
  PromptOverrideRevisionDto,
  SettingActorDto,
  SystemPromptCatalogEntryDto,
} from "./types";

export interface AgentCockpitModalProps {
  open: boolean;
  initialEntityId?: string | null;
  initialTab?: CockpitTab;
  initialForgeMode?: boolean;
  /** Roster category to open on; every open starts from this (default: all units). */
  initialRosterFilter?: RosterFilter;
  projectIds: string[];
  onClose: () => void;
  onDirectoryChanged?: () => void;
}

/** How often live status and counters are re-read while the deck is open. */
const DECK_LIVE_REFRESH_MS = 6_000;

export type CockpitTab = "loadout" | "context" | "prompts" | "comms" | "telemetry";

export type RosterFilter =
  | "all"
  | "efficiency_architect"
  | "control_plane"
  | "project_manager"
  | "builder"
  | "agent_hall"
  | "custom";

type ContextBucketFilter =
  | "all"
  | "instructions"
  | "kb"
  | "history"
  | "skills"
  | "conversations"
  | "excluded";

const PRIVILEGE_SPECS: Array<{
  id: AgentPrivilege;
  code: string;
  label: string;
  desc: string;
  highTrust: boolean;
}> = [
  {
    id: "mutate_agent_prompts",
    code: "PRMT",
    label: "Mutate Agent Prompts",
    desc: "May autonomously hot-patch another agent's system prompt on verified adverse actions (30m cooldown, evidence required, operator-pinned prompts still require human approval).",
    highTrust: true,
  },
  {
    id: "dispatch_self_improvement",
    code: "SELF",
    label: "Dispatch Self-Improvement",
    desc: "May dock verified code/harness improvement packets directly onto the backing `anvil-agents` Project Manager stack.",
    highTrust: true,
  },
  {
    id: "route_inter_agent_comms",
    code: "COMM",
    label: "Inter-Agent Router Comms",
    desc: "May transmit direct or capability-routed messages to peer entities through the central Switchboard (hop cap <= 3, cycle-guarded).",
    highTrust: false,
  },
  {
    id: "forge_custom_entities",
    code: "FORG",
    label: "Forge Custom Entities",
    desc: "May register new reusable Agent Hall specialist entities (cannot self-grant high-trust mutation privileges).",
    highTrust: true,
  },
];

function formatActor(actor?: SettingActorDto | string | null): string {
  if (!actor) return "canonical";
  if (typeof actor === "string") return actor;
  switch (actor.kind) {
    case "operator":
      return `operator:${actor.principal}`;
    case "agent":
      return `agent:${actor.factory_id}`;
    case "automated_watcher":
      return `watcher:${actor.watcher_id}`;
    case "system_migration":
      return "system";
  }
}

function formatShortTime(iso?: string | null): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

interface DiffLine {
  kind: "same" | "add" | "del";
  text: string;
}

function computeLineDiff(baseline: string, live: string): DiffLine[] {
  const a = baseline.split("\n");
  const b = live.split("\n");
  const maxLines = 220;
  const aSlice = a.slice(0, maxLines);
  const bSlice = b.slice(0, maxLines);

  // Compact LCS line diff capped cleanly for interactive responsiveness.
  const n = aSlice.length;
  const m = bSlice.length;
  const dp: Uint16Array[] = Array.from({ length: n + 1 }, () => new Uint16Array(m + 1));
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      if (aSlice[i] === bSlice[j]) {
        dp[i][j] = dp[i + 1][j + 1] + 1;
      } else {
        dp[i][j] = dp[i + 1][j] >= dp[i][j + 1] ? dp[i + 1][j] : dp[i][j + 1];
      }
    }
  }
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (aSlice[i] === bSlice[j]) {
      out.push({ kind: "same", text: aSlice[i] });
      i++;
      j++;
    } else if (dp[i + 1][j] >= dp[i][j + 1]) {
      out.push({ kind: "del", text: aSlice[i] });
      i++;
    } else {
      out.push({ kind: "add", text: bSlice[j] });
      j++;
    }
  }
  while (i < n) out.push({ kind: "del", text: aSlice[i++] });
  while (j < m) out.push({ kind: "add", text: bSlice[j++] });
  if (a.length > maxLines || b.length > maxLines) {
    out.push({
      kind: "same",
      text: `… (truncated diff preview after ${maxLines} lines; full live text is in Edit mode)`,
    });
  }
  return out;
}

function matchInitialEntity(
  entities: AgentEntityDescriptorDto[],
  wanted?: string | null
): AgentEntityDescriptorDto | null {
  if (!entities.length) return null;
  if (!wanted || !wanted.trim()) return entities[0];
  const raw = wanted.trim().toLowerCase();
  const exact = entities.find(
    (e) =>
      e.entity_id.toLowerCase() === raw ||
      e.building_id.toLowerCase() === raw ||
      (e.custom_profile_id && e.custom_profile_id.toLowerCase() === raw)
  );
  if (exact) return exact;
  if (raw.startsWith("project:")) {
    const pid = raw.slice("project:".length);
    const pm = entities.find((e) => e.entity_id.toLowerCase() === `project_manager:${pid}`);
    if (pm) return pm;
  }
  if (raw.startsWith("builder:")) {
    const pid = raw.split(":")[1] ?? "";
    const bld = entities.find((e) => e.entity_id.toLowerCase() === `builder:${pid}`);
    if (bld) return bld;
  }
  const byRole = entities.find((e) => e.role_id.toLowerCase() === raw);
  return byRole ?? entities[0];
}

export const AgentCockpitModal: React.FC<AgentCockpitModalProps> = ({
  open,
  initialEntityId,
  initialTab,
  initialForgeMode,
  initialRosterFilter = "all",
  projectIds,
  onClose,
  onDirectoryChanged,
}) => {
  const [directory, setDirectory] = useState<AgentDirectoryDto | null>(null);
  const [promptCatalog, setPromptCatalog] = useState<SystemPromptCatalogEntryDto[]>([]);
  const [catalogModels, setCatalogModels] = useState<ModelExpertiseEntryDto[]>([]);
  const [loadingDir, setLoadingDir] = useState(false);
  const [banner, setBanner] = useState<{ kind: "ok" | "warn" | "err"; text: string } | null>(null);

  // Navigation & selection
  const [selectedEntityId, setSelectedEntityId] = useState<string>("");
  const [rosterSearch, setRosterSearch] = useState("");
  const [rosterFilter, setRosterFilter] = useState<RosterFilter>("all");
  const [activeTab, setActiveTab] = useState<CockpitTab>(initialTab ?? "loadout");
  const [forgeMode, setForgeMode] = useState<boolean>(Boolean(initialForgeMode));

  // Per-entity live detail caches
  const [contextReport, setContextReport] = useState<ContextCompositionReportDto | null>(null);
  const [loadingContext, setLoadingContext] = useState(false);
  const [contextFilter, setContextFilter] = useState<ContextBucketFilter>("all");
  const [expandedContextId, setExpandedContextId] = useState<string | null>(null);

  const [telemetry, setTelemetry] = useState<{
    entityId: string;
    snapshot: BuildingDebugSnapshotDto | null;
    error: string | null;
  } | null>(null);
  const [liveTick, setLiveTick] = useState(0);
  const directorySeqRef = useRef(0);
  const [expandedSpanId, setExpandedSpanId] = useState<string | null>(null);

  // Loadout quick-actions
  const [draftModel, setDraftModel] = useState("");
  const [savingModel, setSavingModel] = useState(false);
  const [savingPrivKey, setSavingPrivKey] = useState<string | null>(null);

  // Entity-Attached Tools state (operator-governed per-entity tools + usage context)
  const [attachedToolEditorOpen, setAttachedToolEditorOpen] = useState(false);
  const [editingAttachedToolName, setEditingAttachedToolName] = useState<string | null>(null);
  const [toolDraftKind, setToolDraftKind] = useState<"builtin" | "command">("builtin");
  const [toolDraftHandlerId, setToolDraftHandlerId] = useState("self_update_from_source");
  const [toolDraftName, setToolDraftName] = useState("");
  const [toolDraftDisplayName, setToolDraftDisplayName] = useState("");
  const [toolDraftDescription, setToolDraftDescription] = useState("");
  const [toolDraftUsageContext, setToolDraftUsageContext] = useState("");
  const [toolDraftCommand, setToolDraftCommand] = useState("");
  const [toolDraftArgs, setToolDraftArgs] = useState("");
  const [toolDraftCwd, setToolDraftCwd] = useState("");
  const [toolDraftTimeoutSecs, setToolDraftTimeoutSecs] = useState("300");
  const [toolDraftDetached, setToolDraftDetached] = useState(false);
  const [toolDraftEnabled, setToolDraftEnabled] = useState(true);
  const [savingAttachedTool, setSavingAttachedTool] = useState(false);
  const [busyAttachedToolKey, setBusyAttachedToolKey] = useState<string | null>(null);

  // Prompt workbench state
  const [selectedPromptId, setSelectedPromptId] = useState<string>("");
  const [promptDraftText, setPromptDraftText] = useState<string>("");
  const [promptRationale, setPromptRationale] = useState<string>("");
  const [promptPinned, setPromptPinned] = useState<boolean>(false);
  const [promptViewMode, setPromptViewMode] = useState<"edit" | "diff">("edit");
  const [promptHistory, setPromptHistory] = useState<PromptOverrideRevisionDto[]>([]);
  const [savingPrompt, setSavingPrompt] = useState(false);

  // Inter-Agent Comms state
  const [commsMessages, setCommsMessages] = useState<InterAgentMessageDto[]>([]);
  const [commsAllFleet, setCommsAllFleet] = useState(false);
  const [loadingComms, setLoadingComms] = useState(false);
  const [routeMode, setRouteMode] = useState<"direct" | "auto">("direct");
  const [routeTargetId, setRouteTargetId] = useState<string>("efficiency_architect");
  const [routeCapabilityQuery, setRouteCapabilityQuery] = useState<string>("");
  const [routeSubject, setRouteSubject] = useState<string>("");
  const [routeMessage, setRouteMessage] = useState<string>("");
  const [routeWaitReply, setRouteWaitReply] = useState<boolean>(true);
  const [sendingRoute, setSendingRoute] = useState(false);

  // Efficiency Architect summon console
  const [effDirective, setEffDirective] = useState("");
  const [summoningEff, setSummoningEff] = useState(false);
  const [effResult, setEffResult] = useState<EfficiencyArchitectResultDto | null>(null);

  // Custom Entity Forge form
  const [forgeName, setForgeName] = useState("");
  const [forgeGlyph, setForgeGlyph] = useState("AGT");
  const [forgeKind, setForgeKind] = useState<"specialist" | "human_trier" | "artifact_producer">(
    "specialist"
  );
  const [forgeBackingProject, setForgeBackingProject] = useState<string>("anvil-agents");
  const [forgeModel, setForgeModel] = useState<string>("");
  const [forgeDesc, setForgeDesc] = useState("");
  const [forgeInstructions, setForgeInstructions] = useState("");
  const [forgePrivileges, setForgePrivileges] = useState<AgentPrivilege[]>([
    "route_inter_agent_comms",
  ]);
  const [forgingEntity, setForgingEntity] = useState(false);

  const selectedEntity = useMemo(
    () => directory?.entities.find((e) => e.entity_id === selectedEntityId) ?? null,
    [directory, selectedEntityId]
  );

  // Telemetry belongs to one unit; never show it under another while the next one loads.
  const unitTelemetry = telemetry?.entityId === selectedEntityId ? telemetry : null;
  const debugSnapshot = unitTelemetry?.snapshot ?? null;
  const selectedStats = selectedEntity ? deckUnitStats(selectedEntity, debugSnapshot) : null;

  const selectedEntityModel = selectedEntity
    ? deckUnitModel(selectedEntity, directory?.entities ?? [])
    : null;

  // "Human Trier" appears twice in the deck: as the engine and as Agent Hall personas it runs.
  const trierCounterpart = useMemo(() => {
    if (!selectedEntity || selectedEntity.role_id !== "human_trier") return null;
    const all = directory?.entities ?? [];
    const engine = humanTrierEngine(all);
    if (selectedEntity.entity_id !== engine?.entity_id) {
      return engine && { entity: engine, note: "A persona run by the Human Trier engine.", action: "Open engine" };
    }
    const persona = all.find((e) => e.entity_id === "agent_hall:human-trier")
      ?? all.find((e) => e.role_id === "human_trier" && e !== engine);
    return persona
      ? { entity: persona, note: "The engine that runs every Human Trier persona.", action: "Open persona" }
      : null;
  }, [selectedEntity, directory]);

  const refreshCore = useCallback(
    async (preferEntityId?: string | null) => {
      const seq = ++directorySeqRef.current;
      setLoadingDir(true);
      try {
        const [dirRes, promptsRes, catRes] = await Promise.all([
          bridgeApi.getAgentDirectory(),
          bridgeApi.listSystemPrompts(),
          bridgeApi.getCatalog().catch(() => null),
        ]);
        if (dirRes?.directory && seq === directorySeqRef.current) {
          setDirectory(dirRes.directory);
          setSelectedEntityId((cur) => {
            const target = preferEntityId ?? cur ?? initialEntityId;
            const matched = matchInitialEntity(dirRes.directory.entities, target);
            return matched ? matched.entity_id : cur;
          });
        }
        if (promptsRes?.catalog?.entries) {
          setPromptCatalog(promptsRes.catalog.entries);
        }
        if (catRes?.models) {
          setCatalogModels(catRes.models);
        }
      } catch (err) {
        setBanner({
          kind: "err",
          text: `Failed loading Agent Deck: ${err instanceof Error ? err.message : String(err)}`,
        });
      } finally {
        setLoadingDir(false);
      }
    },
    [initialEntityId]
  );

  // Open lifecycle & Escape close
  useEffect(() => {
    if (!open) return;
    setBanner(null);
    setForgeMode(Boolean(initialForgeMode));
    setRosterFilter(initialRosterFilter);
    setRosterSearch("");
    if (initialTab) setActiveTab(initialTab);
    void refreshCore(initialEntityId);
  }, [open, initialEntityId, initialTab, initialForgeMode, initialRosterFilter, refreshCore]);

  useEffect(() => {
    if (!open) return;
    const onKey = (ev: KeyboardEvent) => {
      if (ev.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  // Runs start and finish while the deck is open, so status and counters are re-read quietly.
  useEffect(() => {
    if (!open || forgeMode) return;
    const timer = window.setInterval(() => {
      if (document.hidden) return;
      setLiveTick((n) => n + 1);
      const seq = directorySeqRef.current;
      bridgeApi
        .getAgentDirectory()
        .then((res) => {
          if (res?.directory && seq === directorySeqRef.current) setDirectory(res.directory);
        })
        .catch(() => {
          // Keep the last directory; the next tick tries again.
        });
    }, DECK_LIVE_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [open, forgeMode]);

  // Reset drafts when the unit or its saved settings change, not on every live refresh.
  const selectedPromptKey = selectedEntity?.prompt_ids.join("|") ?? "";
  useEffect(() => {
    if (!selectedEntity) return;
    setDraftModel(selectedEntity.effective_model ?? "");
    const firstPrompt = selectedEntity.prompt_ids[0] ?? "";
    setSelectedPromptId((cur) =>
      selectedEntity.prompt_ids.includes(cur) ? cur : firstPrompt
    );
  }, [selectedEntity?.entity_id, selectedEntity?.effective_model, selectedPromptKey]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (!selectedEntity) return;
    setEffDirective(
      `Audit \`${selectedEntity.entity_id}\` (${selectedEntity.display_name}): recent_runs=${selectedEntity.recent_runs}, recent_errors=${selectedEntity.recent_errors}, cache_hit=${selectedEntity.avg_cache_hit_pct}%. Identify any context bloat, prompt misalignment, or code-level efficiency fix.`
    );
    setEffResult(null);
  }, [selectedEntity?.entity_id]); // eslint-disable-line react-hooks/exhaustive-deps

  // Load Context Composition when Context or Loadout tab is active
  useEffect(() => {
    if (!open || forgeMode || !selectedEntity) return;
    if (activeTab !== "context" && activeTab !== "loadout") return;
    let cancelled = false;
    setLoadingContext(true);
    bridgeApi
      .inspectContextComposition({
        project_id: selectedEntity.project_id ?? selectedEntity.backing_project_id ?? undefined,
        target_role: selectedEntity.role_id,
        harness: selectedEntity.harness ?? undefined,
      })
      .then((res) => {
        if (!cancelled) setContextReport(res?.report ?? null);
      })
      .catch(() => {
        if (!cancelled) setContextReport(null);
      })
      .finally(() => {
        if (!cancelled) setLoadingContext(false);
      });
    return () => {
      cancelled = true;
    };
  }, [
    open,
    forgeMode,
    selectedEntity?.entity_id,
    selectedEntity?.project_id,
    selectedEntity?.backing_project_id,
    selectedEntity?.role_id,
    selectedEntity?.harness,
    activeTab,
  ]); // eslint-disable-line react-hooks/exhaustive-deps

  // Load Telemetry Spans while the Telemetry tab is active, and again on every live refresh.
  const telemetryActive = open && !forgeMode && activeTab === "telemetry";
  const telemetryEntityId = selectedEntity?.entity_id;
  const telemetryBuildingId = selectedEntity?.building_id;
  useEffect(() => {
    // Off this tab nothing keeps the spans current, so counters return to the directory's figures.
    if (!telemetryActive) setTelemetry(null);
  }, [telemetryActive]);
  useEffect(() => {
    if (!telemetryActive || !telemetryEntityId || !telemetryBuildingId) return;
    let cancelled = false;
    bridgeApi
      .inspectBuildingExecution(telemetryBuildingId, 25)
      .then((res) => {
        if (cancelled) return;
        setTelemetry({ entityId: telemetryEntityId, snapshot: res?.snapshot ?? null, error: null });
      })
      .catch((err) => {
        if (cancelled) return;
        const error = err instanceof Error ? err.message : String(err);
        setTelemetry((prev) => ({
          entityId: telemetryEntityId,
          snapshot: prev?.entityId === telemetryEntityId ? prev.snapshot : null,
          error,
        }));
      });
    return () => {
      cancelled = true;
    };
  }, [telemetryActive, telemetryEntityId, telemetryBuildingId, liveTick]);

  // Load Inter-Agent Comms when Comms tab is active
  const loadComms = useCallback(async () => {
    if (!selectedEntity) return;
    setLoadingComms(true);
    try {
      const res = await bridgeApi.listInterAgentMessages(
        commsAllFleet ? null : selectedEntity.entity_id,
        60
      );
      setCommsMessages(res?.messages ?? []);
    } catch {
      setCommsMessages([]);
    } finally {
      setLoadingComms(false);
    }
  }, [selectedEntity?.entity_id, commsAllFleet]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (!open || forgeMode || !selectedEntity || activeTab !== "comms") return;
    void loadComms();
  }, [open, forgeMode, selectedEntity?.entity_id, activeTab, loadComms]); // eslint-disable-line react-hooks/exhaustive-deps

  // Sync Prompt Workbench editor & history when selectedPromptId or catalog updates
  const selectedPromptEntry = useMemo(
    () => promptCatalog.find((p) => p.id === selectedPromptId) ?? null,
    [promptCatalog, selectedPromptId]
  );

  useEffect(() => {
    if (!selectedPromptEntry) {
      setPromptDraftText("");
      setPromptPinned(false);
      setPromptHistory([]);
      return;
    }
    setPromptDraftText(selectedPromptEntry.prompt_text);
    setPromptPinned(Boolean(selectedPromptEntry.pinned_by_operator));
    setPromptRationale("");
    let cancelled = false;
    bridgeApi
      .getPromptHistory(selectedPromptEntry.id)
      .then((res) => {
        if (!cancelled) setPromptHistory(res?.history ?? []);
      })
      .catch(() => {
        if (!cancelled) setPromptHistory([]);
      });
    return () => {
      cancelled = true;
    };
  }, [selectedPromptEntry]);

  // Filtered roster
  const filteredEntities = useMemo(() => {
    const all = directory?.entities ?? [];
    const q = rosterSearch.trim().toLowerCase();
    return all.filter((e) => {
      if (!matchesDeckRosterFilter(e, rosterFilter)) return false;
      if (!q) return true;
      return (
        e.entity_id.toLowerCase().includes(q) ||
        e.display_name.toLowerCase().includes(q) ||
        e.role_id.toLowerCase().includes(q) ||
        (e.effective_model ?? "").toLowerCase().includes(q) ||
        deckSearchAliases(e).includes(q) ||
        e.capabilities.some((c) => c.toLowerCase().includes(q))
      );
    });
  }, [directory, rosterSearch, rosterFilter]);

  const filterCounts = useMemo(() => {
    const all = directory?.entities ?? [];
    const keys: RosterFilter[] = [
      "all",
      "efficiency_architect",
      "control_plane",
      "project_manager",
      "builder",
      "agent_hall",
      "custom",
    ];
    const counts: Record<RosterFilter, number> = {
      all: all.length,
      efficiency_architect: 0,
      control_plane: 0,
      project_manager: 0,
      builder: 0,
      agent_hall: 0,
      custom: 0,
    };
    for (const key of keys) {
      if (key === "all") continue;
      counts[key] = all.filter((e) => matchesDeckRosterFilter(e, key)).length;
    }
    return counts;
  }, [directory]);

  // Keep inspected unit synced with the active filter so switching categories never leaves a hidden unit displayed.
  useEffect(() => {
    if (!open || forgeMode || !directory) return;
    const nextId =
      reconcileDeckSelection(
        filteredEntities.map((e) => e.entity_id),
        selectedEntityId || null
      ) ?? "";
    if (nextId !== selectedEntityId) {
      setSelectedEntityId(nextId);
    }
  }, [open, forgeMode, directory, filteredEntities, selectedEntityId]);

  const diffLines = useMemo(() => {
    if (!selectedPromptEntry) return [];
    const base = selectedPromptEntry.canonical_baseline ?? selectedPromptEntry.prompt_text;
    return computeLineDiff(base, promptDraftText);
  }, [selectedPromptEntry, promptDraftText]);

  const contextItems = useMemo(() => {
    if (!contextReport) return { included: [] as ContextSelectionItemDto[], excluded: [] as ContextExclusionItemDto[] };
    const buckets: Array<{ key: ContextBucketFilter; items: ContextSelectionItemDto[] }> = [
      { key: "instructions", items: contextReport.active_instructions },
      { key: "kb", items: contextReport.included_kb_docs },
      { key: "history", items: contextReport.project_history },
      { key: "skills", items: contextReport.selected_skills },
      { key: "conversations", items: contextReport.relevant_conversations },
    ];
    if (contextFilter === "excluded") {
      return { included: [], excluded: contextReport.excluded_context };
    }
    if (contextFilter === "all") {
      return {
        included: buckets.flatMap((b) => b.items),
        excluded: contextReport.excluded_context,
      };
    }
    const found = buckets.find((b) => b.key === contextFilter);
    return { included: found ? found.items : [], excluded: [] };
  }, [contextReport, contextFilter]);

  // --- Handlers ---

  const handleSaveModel = async (overrideModel?: string | null) => {
    if (!selectedEntity?.model_slot) return;
    setSavingModel(true);
    setBanner(null);
    try {
      const next = overrideModel !== undefined ? overrideModel : draftModel.trim() || null;
      await bridgeApi.setBuildingModel(selectedEntity.model_slot, next);
      setBanner({
        kind: "ok",
        text: `Updated model slot \`${selectedEntity.model_slot}\` -> ${next ?? "default"}.`,
      });
      await refreshCore(selectedEntity.entity_id);
      onDirectoryChanged?.();
    } catch (err) {
      setBanner({
        kind: "err",
        text: `Model update failed: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setSavingModel(false);
    }
  };

  const builtinAttachableTools: BuiltinAttachedToolCatalogEntryDto[] =
    directory?.builtin_attachable_tools ?? [];

  const openNewAttachedToolEditor = (kind: "builtin" | "command") => {
    setEditingAttachedToolName(null);
    setToolDraftKind(kind);
    setToolDraftEnabled(true);
    if (kind === "builtin") {
      const first = builtinAttachableTools[0];
      setToolDraftHandlerId(first?.handler_id ?? "self_update_from_source");
      setToolDraftName(first?.default_tool_name ?? "self_update_from_source");
      setToolDraftDisplayName(first?.display_name ?? "Self-Update From Source");
      setToolDraftDescription(first?.description ?? "");
      setToolDraftUsageContext(first?.default_usage_context ?? "");
    } else {
      setToolDraftName("");
      setToolDraftDisplayName("");
      setToolDraftDescription("");
      setToolDraftUsageContext("");
      setToolDraftCommand("");
      setToolDraftArgs("");
      setToolDraftCwd("");
      setToolDraftTimeoutSecs("300");
      setToolDraftDetached(false);
    }
    setAttachedToolEditorOpen(true);
  };

  const openEditAttachedTool = (tool: EntityAttachedToolDto) => {
    setEditingAttachedToolName(tool.tool_name);
    setToolDraftName(tool.tool_name);
    setToolDraftDisplayName(tool.display_name);
    setToolDraftDescription(tool.description);
    setToolDraftUsageContext(tool.usage_context);
    setToolDraftEnabled(tool.enabled);
    if (tool.backend.kind === "builtin") {
      setToolDraftKind("builtin");
      setToolDraftHandlerId(tool.backend.handler_id);
    } else {
      setToolDraftKind("command");
      setToolDraftCommand(tool.backend.command);
      setToolDraftArgs((tool.backend.args ?? []).join(" "));
      setToolDraftCwd(tool.backend.cwd ?? "");
      setToolDraftTimeoutSecs(String(tool.backend.timeout_secs ?? 300));
      setToolDraftDetached(Boolean(tool.backend.detached));
    }
    setAttachedToolEditorOpen(true);
  };

  const handleSaveAttachedTool = async () => {
    if (!selectedEntity) return;
    setSavingAttachedTool(true);
    setBanner(null);
    try {
      const backend: EntityAttachedToolKind =
        toolDraftKind === "builtin"
          ? { kind: "builtin", handler_id: toolDraftHandlerId.trim(), config: {} }
          : {
              kind: "command",
              command: toolDraftCommand.trim(),
              args: toolDraftArgs
                .trim()
                .split(/\s+/)
                .filter(Boolean),
              cwd: toolDraftCwd.trim() || null,
              timeout_secs: Math.max(1, Number(toolDraftTimeoutSecs) || 300),
              detached: toolDraftDetached,
            };
      await bridgeApi.upsertEntityAttachedTool(selectedEntity.entity_id, {
        entity_id: selectedEntity.entity_id,
        tool_name: toolDraftName.trim(),
        display_name: toolDraftDisplayName.trim() || null,
        description: toolDraftDescription.trim() || null,
        usage_context: toolDraftUsageContext,
        backend,
        enabled: toolDraftEnabled,
      });
      setBanner({
        kind: "ok",
        text: `Saved attached tool \`${toolDraftName.trim()}\` on \`${selectedEntity.entity_id}\`.`,
      });
      setAttachedToolEditorOpen(false);
      await refreshCore(selectedEntity.entity_id);
      onDirectoryChanged?.();
    } catch (err) {
      setBanner({
        kind: "err",
        text: `Attach tool failed: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setSavingAttachedTool(false);
    }
  };

  const handleToggleAttachedTool = async (tool: EntityAttachedToolDto) => {
    if (!selectedEntity) return;
    setBusyAttachedToolKey(tool.tool_name);
    setBanner(null);
    try {
      await bridgeApi.upsertEntityAttachedTool(selectedEntity.entity_id, {
        entity_id: selectedEntity.entity_id,
        tool_name: tool.tool_name,
        display_name: tool.display_name,
        description: tool.description,
        usage_context: tool.usage_context,
        backend: tool.backend,
        scopes: tool.scopes,
        enabled: !tool.enabled,
      });
      setBanner({
        kind: "ok",
        text: `${tool.enabled ? "Disabled" : "Enabled"} \`${tool.tool_name}\` on \`${selectedEntity.entity_id}\`.`,
      });
      await refreshCore(selectedEntity.entity_id);
      onDirectoryChanged?.();
    } catch (err) {
      setBanner({
        kind: "err",
        text: `Toggle tool failed: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setBusyAttachedToolKey(null);
    }
  };

  const handleDeleteAttachedTool = async (toolName: string) => {
    if (!selectedEntity) return;
    setBusyAttachedToolKey(toolName);
    setBanner(null);
    try {
      await bridgeApi.deleteEntityAttachedTool(selectedEntity.entity_id, toolName);
      setBanner({
        kind: "ok",
        text: `Removed attached tool \`${toolName}\` from \`${selectedEntity.entity_id}\`.`,
      });
      await refreshCore(selectedEntity.entity_id);
      onDirectoryChanged?.();
    } catch (err) {
      setBanner({
        kind: "err",
        text: `Remove tool failed: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setBusyAttachedToolKey(null);
    }
  };

  const handleTogglePrivilege = async (priv: AgentPrivilege) => {
    if (!selectedEntity) return;
    setSavingPrivKey(priv);
    setBanner(null);
    try {
      const has = selectedEntity.privileges.includes(priv);
      const next = has
        ? selectedEntity.privileges.filter((p) => p !== priv)
        : [...selectedEntity.privileges, priv];
      await bridgeApi.updateEntityPrivileges(selectedEntity.entity_id, next);
      setBanner({
        kind: "ok",
        text: `${has ? "Revoked" : "Granted"} \`${priv}\` on \`${selectedEntity.entity_id}\`.`,
      });
      await refreshCore(selectedEntity.entity_id);
      onDirectoryChanged?.();
    } catch (err) {
      setBanner({
        kind: "err",
        text: `Privilege update failed: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setSavingPrivKey(null);
    }
  };

  const handleSavePrompt = async () => {
    if (!selectedPromptEntry) return;
    setSavingPrompt(true);
    setBanner(null);
    try {
      const res = await bridgeApi.upsertPromptOverride(selectedPromptEntry.id, {
        override_text: promptDraftText,
        pinned_by_operator: promptPinned,
        rationale:
          promptRationale.trim() || "Operator hot-updated prompt from Agent Game Menu",
      });
      const out = res.outcome;
      setBanner({
        kind: out.status === "applied" ? "ok" : out.status === "approval_required" ? "warn" : "err",
        text: out.message,
      });
      await refreshCore(selectedEntityId);
      const hist = await bridgeApi.getPromptHistory(selectedPromptEntry.id);
      setPromptHistory(hist.history ?? []);
      onDirectoryChanged?.();
    } catch (err) {
      setBanner({
        kind: "err",
        text: `Hot-apply failed: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setSavingPrompt(false);
    }
  };

  const handleRevertPrompt = async (toVersion?: number | null) => {
    if (!selectedPromptEntry) return;
    setSavingPrompt(true);
    setBanner(null);
    try {
      const res = await bridgeApi.revertPromptOverride(selectedPromptEntry.id, {
        to_version: toVersion ?? null,
        rationale: toVersion
          ? `Restored v${toVersion} from Agent Game Menu`
          : "Reverted to canonical Rust baseline from Agent Game Menu",
      });
      setBanner({
        kind: res.outcome.status === "rejected" ? "err" : "ok",
        text: res.outcome.message,
      });
      await refreshCore(selectedEntityId);
      const hist = await bridgeApi.getPromptHistory(selectedPromptEntry.id);
      setPromptHistory(hist.history ?? []);
      onDirectoryChanged?.();
    } catch (err) {
      setBanner({
        kind: "err",
        text: `Revert failed: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setSavingPrompt(false);
    }
  };

  const handleSendRouteMessage = async (ev: React.FormEvent) => {
    ev.preventDefault();
    if (!selectedEntity || !routeMessage.trim()) return;
    setSendingRoute(true);
    setBanner(null);
    try {
      const res = await bridgeApi.routeInterAgentMessage({
        from_entity_id: "operator",
        target_entity_id: routeMode === "direct" ? routeTargetId : null,
        capability_query:
          routeMode === "auto" ? routeCapabilityQuery.trim() || routeSubject.trim() : null,
        subject: routeSubject.trim() || `Operator dispatch (${selectedEntity.entity_id})`,
        message: routeMessage.trim(),
        project_id: selectedEntity.project_id ?? selectedEntity.backing_project_id ?? null,
        wait_for_reply: routeWaitReply,
      });
      const m = res.message;
      setBanner({
        kind: m.status.startsWith("blocked") || m.status === "failed" ? "warn" : "ok",
        text: `[${m.routing_mode.toUpperCase()} -> ${m.to_entity_id}] ${m.routing_reason}`,
      });
      setRouteSubject("");
      setRouteMessage("");
      await loadComms();
    } catch (err) {
      setBanner({
        kind: "err",
        text: `Router dispatch failed: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setSendingRoute(false);
    }
  };

  const handleSummonEfficiency = async () => {
    if (!effDirective.trim()) return;
    setSummoningEff(true);
    setBanner(null);
    try {
      const res = await bridgeApi.invokeEfficiencyArchitect({
        directive: effDirective.trim(),
        project_id: selectedEntity?.project_id ?? selectedEntity?.backing_project_id ?? null,
        error_context:
          debugSnapshot?.recent_spans
            .filter((s) => s.failure_detail)
            .slice(0, 3)
            .map((s) => `[${s.span_id}] ${s.failure_detail}`)
            .join("\n") || null,
      });
      setEffResult(res.result);
      setBanner({
        kind: "ok",
        text: `Efficiency Architect completed audit via ${res.result.model} (${res.result.tool_calls_executed} tool calls).`,
      });
      await refreshCore(selectedEntityId);
      onDirectoryChanged?.();
    } catch (err) {
      setBanner({
        kind: "err",
        text: `Efficiency Architect summon failed: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setSummoningEff(false);
    }
  };

  const handleForgeEntity = async (ev: React.FormEvent) => {
    ev.preventDefault();
    setForgingEntity(true);
    setBanner(null);
    try {
      const res = await bridgeApi.createCustomEntity({
        name: forgeName.trim(),
        icon_glyph: forgeGlyph.trim().toUpperCase().slice(0, 4) || "CST",
        agent_kind: forgeKind,
        backing_project_id: forgeBackingProject.trim() || null,
        model: forgeModel.trim() || null,
        description: forgeDesc.trim() || `${forgeName.trim()} custom agent entity`,
        job_instructions: forgeInstructions.trim(),
        privileges: forgePrivileges,
      });
      setBanner({
        kind: "ok",
        text: `Forged live entity \`${res.entity.entity_id}\` — now active in Directory, Agent Hall, and Switchboard.`,
      });
      setForgeName("");
      setForgeDesc("");
      setForgeInstructions("");
      setForgeMode(false);
      setActiveTab("loadout");
      await refreshCore(res.entity.entity_id);
      onDirectoryChanged?.();
    } catch (err) {
      setBanner({
        kind: "err",
        text: `Entity Forge failed: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      setForgingEntity(false);
    }
  };

  if (!open) return null;

  const tb = contextReport?.token_breakdown;
  const totalCtxTokens = Math.max(tb?.total_estimated_tokens ?? 0, 1);

  return (
    <div
      className="fd-cockpit-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Anvil Forge Deck Agent Game Menu"
      onMouseDown={(ev) => {
        if (ev.target === ev.currentTarget) onClose();
      }}
    >
      <div className="fd-cockpit-chassis">
        {/* TOP TACTICAL HEADER STRIP */}
        <div className="fd-cockpit-topbar">
          <div className="fd-cockpit-brand">
            <span className="fd-cockpit-emblem">ANV</span>
            <div>
              <div className="fd-cockpit-kicker">FORGE DECK // HARNESS UNIT INSPECTOR</div>
              <div className="fd-cockpit-sub">
                {directory
                  ? `${directory.entities.length} LIVE UNITS · ${
                      directory.entities.filter((e) => e.has_prompt_override).length
                    } HOT-PATCHED · HYBRID SWITCHBOARD ONLINE`
                  : "SYNCHRONIZING LIVE AGENT DIRECTORY…"}
              </div>
            </div>
          </div>
          <div className="fd-cockpit-top-actions">
            <button
              type="button"
              className="fd-skew-btn fd-skew-btn-emerald"
              onClick={() => {
                setForgeMode(false);
                setSelectedEntityId("efficiency_architect");
                setActiveTab("telemetry");
              }}
              title="Jump to the dedicated Efficiency Architect backed by anvil-agents"
            >
              <span>⚡ EFFICIENCY ARCHITECT</span>
            </button>
            <button
              type="button"
              className={`fd-skew-btn ${forgeMode ? "fd-skew-btn-active" : ""}`}
              onClick={() => setForgeMode((v) => !v)}
            >
              <span>{forgeMode ? "← BACK TO UNIT" : "+ FORGE ENTITY"}</span>
            </button>
            <button
              type="button"
              className="fd-icon-close"
              onClick={onClose}
              aria-label="Close Agent Game Menu"
              title="Close (Esc)"
            >
              ESC ✕
            </button>
          </div>
        </div>

        {banner && (
          <div className={`fd-banner fd-banner-${banner.kind}`} role="status">
            <span>{banner.text}</span>
            <button
              type="button"
              className="fd-banner-dismiss"
              onClick={() => setBanner(null)}
              aria-label="Dismiss notice"
            >
              ✕
            </button>
          </div>
        )}

        <div className="fd-cockpit-body">
          {/* LEFT UNIT ROSTER */}
          <div className="fd-roster-pane" role="region" aria-label="Agent Unit Roster">
            <div className="fd-roster-controls">
              <input
                type="search"
                className="fd-input fd-roster-search"
                value={rosterSearch}
                onChange={(ev) => setRosterSearch(ev.target.value)}
                placeholder="SEARCH UNITS, ROLES, MODELS…"
                aria-label="Filter units"
              />
              <div className="fd-filter-strip" role="tablist" aria-label="Category filters">
                {(
                  [
                    ["all", "ALL"],
                    ["efficiency_architect", "EFF"],
                    ["control_plane", "CTRL"],
                    ["project_manager", "PM"],
                    ["builder", "BLD"],
                    ["agent_hall", "AGENT HALL"],
                    ["custom", "CUST"],
                  ] as Array<[RosterFilter, string]>
                ).map(([key, label]) => (
                  <button
                    key={key}
                    type="button"
                    role="tab"
                    aria-selected={rosterFilter === key}
                    className={`fd-filter-chip ${rosterFilter === key ? "active" : ""}`}
                    title={
                      key === "agent_hall"
                        ? "Agent Hall: every shared persona, built-in and custom"
                        : key === "custom"
                          ? "Custom Agent Hall personas only"
                          : undefined
                    }
                    onClick={() => setRosterFilter(key)}
                  >
                    {label} ({filterCounts[key]})
                  </button>
                ))}
              </div>
            </div>

            <div className="fd-roster-list">
              {rosterFilter === "agent_hall" && (
                <div className="fd-roster-heading">
                  <h3>Agent Hall</h3>
                  <p>Shared personas any project can use, built-in and custom.</p>
                </div>
              )}
              {loadingDir && !directory ? (
                <div className="fd-empty-note">SCANNING DAEMON DIRECTORY…</div>
              ) : filteredEntities.length === 0 ? (
                <div className="fd-empty-note">NO MATCHING UNITS</div>
              ) : (
                filteredEntities.map((unit) => {
                  const isSelected = !forgeMode && unit.entity_id === selectedEntityId;
                  const originBadge = deckEntityOriginBadge(unit);
                  const stats = deckUnitStats(
                    unit,
                    unit.entity_id === selectedEntityId ? debugSnapshot : null
                  );
                  return (
                    <button
                      key={unit.entity_id}
                      type="button"
                      className={`fd-unit-card ${isSelected ? "selected" : ""}`}
                      onClick={() => {
                        setForgeMode(false);
                        setSelectedEntityId(unit.entity_id);
                      }}
                    >
                      <span
                        className="fd-unit-glyph"
                        style={{
                          borderColor: unit.accent_color,
                          color: unit.accent_color,
                        }}
                      >
                        {unit.icon_glyph}
                      </span>
                      <div className="fd-unit-meta">
                        <div className="fd-unit-name-row">
                          <span className="fd-unit-name">{unit.display_name}</span>
                          <span
                            className={`fd-status-dot fd-status-${stats.status}`}
                            role="img"
                            aria-label={`Status: ${stats.status}`}
                            title={stats.status}
                          />
                        </div>
                        <div className="fd-unit-sub-row">
                          <span className="fd-unit-model">
                            {deckUnitModel(unit, directory?.entities ?? []) ?? unit.harness ?? "default"}
                          </span>
                          <span className="fd-unit-badges">
                            {originBadge && (
                              <span
                                className={`fd-chip ${
                                  originBadge === "HALL · BUILT-IN"
                                    ? "fd-chip-mint"
                                    : originBadge === "CTRL ENGINE"
                                      ? "fd-chip-amber"
                                      : "fd-chip-mono"
                                }`}
                              >
                                {originBadge}
                              </span>
                            )}
                            {unit.has_prompt_override && (
                              <span className="fd-chip fd-chip-mint">MOD</span>
                            )}
                            {unit.prompt_pinned_by_operator && (
                              <span className="fd-chip fd-chip-amber">PIN</span>
                            )}
                            {stats.errors > 0 && (
                              <span className="fd-chip fd-chip-red">
                                {stats.errors} ERR
                              </span>
                            )}
                          </span>
                        </div>
                      </div>
                    </button>
                  );
                })
              )}
            </div>

            <div className="fd-roster-footer">
              <button
                type="button"
                className="fd-forge-cta"
                onClick={() => setForgeMode(true)}
              >
                + FORGE NEW AGENT ENTITY
              </button>
            </div>
          </div>

          {/* RIGHT MAIN STAGE */}
          <div className="fd-stage-pane">
            {forgeMode ? (
              <section className="fd-stage-scroll fd-forge-stage">
                <div className="fd-plate fd-forge-hero">
                  <div className="fd-plate-kicker">ENTITY FORGE // DEPLOY NEW UNIT</div>
                  <h2 className="fd-hero-title">CREATE REUSABLE AGENT ENTITY</h2>
                  <p className="fd-prose">
                    New entities persist as live Agent Hall profiles and immediately join the
                    Directory, Game Menu, and Hybrid Inter-Agent Router. Operator-forged units
                    can carry explicit privileges; autonomous agents cannot self-escalate mutation
                    flags.
                  </p>
                </div>

                <form className="fd-forge-form" onSubmit={handleForgeEntity}>
                  <div className="fd-grid-2">
                    <label className="fd-field">
                      <span className="fd-field-label">UNIT DISPLAY NAME *</span>
                      <input
                        className="fd-input"
                        required
                        minLength={2}
                        value={forgeName}
                        onChange={(ev) => setForgeName(ev.target.value)}
                        placeholder="e.g. Prompt Drift Sentinel"
                      />
                    </label>
                    <div className="fd-grid-2-tight">
                      <label className="fd-field">
                        <span className="fd-field-label">GLYPH (2-4 CHAR)</span>
                        <input
                          className="fd-input fd-mono"
                          maxLength={4}
                          value={forgeGlyph}
                          onChange={(ev) => setForgeGlyph(ev.target.value.toUpperCase())}
                          placeholder="SEN"
                        />
                      </label>
                      <label className="fd-field">
                        <span className="fd-field-label">ARCHETYPE</span>
                        <select
                          className="fd-input"
                          value={forgeKind}
                          onChange={(ev) =>
                            setForgeKind(
                              ev.target.value as
                                | "specialist"
                                | "human_trier"
                                | "artifact_producer"
                            )
                          }
                        >
                          <option value="specialist">Specialist Agent</option>
                          <option value="human_trier">Human Trier QA</option>
                          <option value="artifact_producer">Artifact Producer</option>
                        </select>
                      </label>
                    </div>
                  </div>

                  <div className="fd-grid-2">
                    <label className="fd-field">
                      <span className="fd-field-label">BACKING PROJECT (OPTIONAL)</span>
                      <select
                        className="fd-input"
                        value={forgeBackingProject}
                        onChange={(ev) => setForgeBackingProject(ev.target.value)}
                      >
                        <option value="">None (Cluster-wide)</option>
                        {Array.from(new Set(["anvil-agents", ...projectIds])).map((pid) => (
                          <option key={pid} value={pid}>
                            {pid}
                          </option>
                        ))}
                      </select>
                    </label>
                    <label className="fd-field">
                      <span className="fd-field-label">MODEL OVERRIDE (OPTIONAL)</span>
                      <input
                        className="fd-input fd-mono"
                        list="fd-catalog-models"
                        value={forgeModel}
                        onChange={(ev) => setForgeModel(ev.target.value)}
                        placeholder="Leave blank for fleet default"
                      />
                    </label>
                  </div>

                  <label className="fd-field">
                    <span className="fd-field-label">UNIT DESCRIPTION (VISIBLE TO ROUTER)</span>
                    <input
                      className="fd-input"
                      value={forgeDesc}
                      onChange={(ev) => setForgeDesc(ev.target.value)}
                      placeholder="What capability or problem should the Inter-Agent Router send to this unit?"
                    />
                  </label>

                  <label className="fd-field">
                    <span className="fd-field-label">SYSTEM / JOB INSTRUCTIONS * (MIN 20 CHARS)</span>
                    <textarea
                      className="fd-textarea fd-mono"
                      required
                      minLength={20}
                      rows={6}
                      value={forgeInstructions}
                      onChange={(ev) => setForgeInstructions(ev.target.value)}
                      placeholder="Define this entity's exact mission, guardrails, verification steps, and reporting format…"
                    />
                  </label>

                  <div className="fd-plate">
                    <div className="fd-plate-kicker">PRIVILEGE GRANTS (OPERATOR AUTHORIZED)</div>
                    <div className="fd-priv-grid">
                      {PRIVILEGE_SPECS.map((spec) => {
                        const active = forgePrivileges.includes(spec.id);
                        return (
                          <button
                            key={spec.id}
                            type="button"
                            className={`fd-priv-tile ${active ? "granted" : ""} ${
                              spec.highTrust ? "high-trust" : ""
                            }`}
                            onClick={() =>
                              setForgePrivileges((prev) =>
                                prev.includes(spec.id)
                                  ? prev.filter((p) => p !== spec.id)
                                  : [...prev, spec.id]
                              )
                            }
                          >
                            <div className="fd-priv-head">
                              <span className="fd-chip fd-chip-mono">{spec.code}</span>
                              <span className="fd-priv-title">{spec.label}</span>
                              <span className={`fd-priv-state ${active ? "on" : "off"}`}>
                                {active ? "GRANTED" : "LOCKED"}
                              </span>
                            </div>
                            <p className="fd-priv-desc">{spec.desc}</p>
                          </button>
                        );
                      })}
                    </div>
                  </div>

                  <div className="fd-action-row">
                    <button
                      type="submit"
                      className="fd-skew-btn fd-skew-btn-emerald"
                      disabled={forgingEntity}
                    >
                      <span>{forgingEntity ? "FORGING…" : "FORGE ENTITY INTO LIVE ROSTER"}</span>
                    </button>
                    <button
                      type="button"
                      className="fd-skew-btn"
                      onClick={() => setForgeMode(false)}
                    >
                      <span>CANCEL</span>
                    </button>
                  </div>
                </form>
              </section>
            ) : !selectedEntity ? (
              <div className="fd-empty-note">
                {directory && filteredEntities.length === 0 ? (
                  <div style={{ display: "flex", flexDirection: "column", alignItems: "center", gap: 10 }}>
                    <span>NO UNITS MATCH THE CURRENT FILTER</span>
                    {(rosterFilter !== "all" || rosterSearch.trim()) && (
                      <button
                        type="button"
                        className="fd-skew-btn"
                        onClick={() => {
                          setRosterFilter("all");
                          setRosterSearch("");
                        }}
                      >
                        <span>SHOW ALL UNITS</span>
                      </button>
                    )}
                  </div>
                ) : (
                  "SELECT ANY UNIT FROM THE ROSTER TO INSPECT"
                )}
              </div>
            ) : (
              <>
                {/* SELECTED UNIT HERO BANNER */}
                <div className="fd-unit-hero">
                  <div className="fd-unit-hero-left">
                    <div
                      className="fd-hero-emblem"
                      style={{
                        borderColor: selectedEntity.accent_color,
                        color: selectedEntity.accent_color,
                      }}
                    >
                      {selectedEntity.icon_glyph}
                    </div>
                    <div>
                      <div className="fd-hero-badges">
                        <span className="fd-chip fd-chip-mono">{selectedEntity.entity_id}</span>
                        <span className="fd-chip">{selectedEntity.category.replace("_", " ")}</span>
                        {(() => {
                          const heroOrigin = deckEntityOriginBadge(selectedEntity);
                          return heroOrigin ? (
                            <span
                              className={`fd-chip ${
                                heroOrigin === "HALL · BUILT-IN"
                                  ? "fd-chip-mint"
                                  : heroOrigin === "CTRL ENGINE"
                                    ? "fd-chip-amber"
                                    : "fd-chip-mono"
                              }`}
                            >
                              {heroOrigin}
                            </span>
                          ) : null;
                        })()}
                        {selectedEntity.backing_project_id && (
                          <span className="fd-chip fd-chip-mint">
                            BACKED BY: {selectedEntity.backing_project_id}
                          </span>
                        )}
                        {selectedEntity.has_prompt_override && (
                          <span className="fd-chip fd-chip-mint">LIVE PROMPT OVERRIDE</span>
                        )}
                        {selectedEntity.prompt_pinned_by_operator && (
                          <span className="fd-chip fd-chip-amber">PIN LOCKED</span>
                        )}
                      </div>
                      <h2 className="fd-hero-title">{selectedEntity.display_name}</h2>
                      <p className="fd-hero-desc">
                        <InlineCodeText text={selectedEntity.description} codeClassName="fd-inline-code" />
                      </p>
                      {trierCounterpart && (
                        <p className="fd-hero-related">
                          {trierCounterpart.note}{" "}
                          <button
                            type="button"
                            onClick={() => {
                              // The counterpart may be outside the current filter, which would undo this.
                              setRosterFilter("all");
                              setRosterSearch("");
                              setSelectedEntityId(trierCounterpart.entity.entity_id);
                            }}
                          >
                            {trierCounterpart.action}
                          </button>
                        </p>
                      )}
                    </div>
                  </div>

                  <div className="fd-hero-actions">
                    <button
                      type="button"
                      className="fd-skew-btn fd-skew-btn-amber"
                      onClick={() => setActiveTab("telemetry")}
                      title="Audit this unit's efficiency, cache hits, or errors with Efficiency Architect"
                    >
                      <span>⚡ AUDIT UNIT</span>
                    </button>
                  </div>
                </div>

                {/* 5 SLANTED FORGE DECK TABS */}
                <nav className="fd-tab-bar" role="tablist" aria-label="Unit Inspection Tabs">
                  {(
                    [
                      ["loadout", "LOADOUT"],
                      [
                        "context",
                        `CONTEXT${
                          contextReport
                            ? ` (${formatCompactTokens(
                                contextReport.token_breakdown.total_estimated_tokens
                              )})`
                            : ""
                        }`,
                      ],
                      [
                        "prompts",
                        `PROMPTS (${selectedEntity.prompt_ids.length})${
                          selectedEntity.has_prompt_override ? " ●" : ""
                        }`,
                      ],
                      ["comms", "COMMS ROUTER"],
                      ["telemetry", `TELEMETRY (${selectedStats?.runs ?? 0})`],
                    ] as Array<[CockpitTab, string]>
                  ).map(([id, label]) => (
                    <button
                      key={id}
                      type="button"
                      role="tab"
                      aria-selected={activeTab === id}
                      className={`fd-skew-tab ${activeTab === id ? "active" : ""}`}
                      onClick={() => setActiveTab(id)}
                    >
                      <span>{label}</span>
                    </button>
                  ))}
                </nav>

                {/* TAB STAGE CONTENT */}
                <div className="fd-stage-scroll">
                  {/* TAB 1: LOADOUT */}
                  {activeTab === "loadout" && (
                    <div className="fd-tab-stack">
                      <div className="fd-stat-grid">
                        <div className="fd-stat-plate">
                          <span className="fd-stat-label">LIVE CONTEXT BUDGET</span>
                          <span className="fd-stat-val fd-mono">
                            {loadingContext
                              ? "…"
                              : contextReport
                                ? `${formatCompactTokens(
                                    contextReport.token_breakdown.total_estimated_tokens
                                  )} tok`
                                : "—"}
                          </span>
                          <span className="fd-stat-sub">
                            {contextReport
                              ? `${formatCompactTokens(
                                  contextReport.token_breakdown.excluded_estimated_tokens
                                )} tok excluded`
                              : "Pre-execution snapshot"}
                          </span>
                        </div>
                        <div className="fd-stat-plate">
                          <span className="fd-stat-label">PROMPT CACHE HIT</span>
                          <span
                            className={`fd-stat-val fd-mono ${
                              selectedEntity.avg_cache_hit_pct >= 60
                                ? "fd-text-mint"
                                : selectedEntity.recent_runs > 0
                                  ? "fd-text-amber"
                                  : ""
                            }`}
                          >
                            {selectedEntity.avg_cache_hit_pct.toFixed(1)}%
                          </span>
                          <span className="fd-stat-sub">
                            {formatCompactTokens(selectedEntity.total_recent_tokens)} recent tok
                          </span>
                        </div>
                        <div className="fd-stat-plate">
                          <span className="fd-stat-label">RECENT RUNS / ERRORS</span>
                          <span className="fd-stat-val fd-mono">
                            {selectedStats?.runs ?? 0}
                            <span
                              className={
                                (selectedStats?.errors ?? 0) > 0 ? "fd-text-red" : "fd-text-muted"
                              }
                            >
                              {" "}
                              / {selectedStats?.errors ?? 0}
                            </span>
                          </span>
                          <span className="fd-stat-sub">
                            Last active: {formatShortTime(selectedStats?.lastActiveAt)}
                          </span>
                        </div>
                        <div className="fd-stat-plate">
                          <span className="fd-stat-label">STATUS / HARNESS</span>
                          <span className="fd-stat-val fd-mono">
                            {(selectedStats?.status ?? selectedEntity.live_status).toUpperCase()}
                          </span>
                          <span className="fd-stat-sub">
                            {selectedEntity.harness ?? "harness-core"}
                          </span>
                        </div>
                      </div>

                      {/* LIVE MODEL SLOT SWAPPER */}
                      <div className="fd-plate">
                        <div className="fd-plate-head">
                          <div>
                            <div className="fd-plate-kicker">NEURAL ENGINE // MODEL ASSIGNMENT</div>
                            <div className="fd-mono fd-model-active">
                              {selectedEntityModel ?? "Inherits fleet default"}
                              {selectedEntityModel && !selectedEntity.effective_model && " (engine default)"}
                            </div>
                          </div>
                          {selectedEntity.model_slot ? (
                            <span className="fd-chip fd-chip-mono">
                              SLOT: {selectedEntity.model_slot}
                            </span>
                          ) : (
                            <span className="fd-chip fd-chip-amber">
                              MANAGED VIA PROJECT / PROFILE
                            </span>
                          )}
                        </div>
                        {selectedEntity.model_slot ? (
                          <div className="fd-model-swap-row">
                            <input
                              className="fd-input fd-mono"
                              list="fd-catalog-models"
                              value={draftModel}
                              onChange={(ev) => setDraftModel(ev.target.value)}
                              placeholder="provider/model or decisions/gemini-decision-2"
                            />
                            <button
                              type="button"
                              className="fd-skew-btn fd-skew-btn-emerald"
                              disabled={savingModel}
                              onClick={() => void handleSaveModel()}
                            >
                              <span>{savingModel ? "APPLYING…" : "EQUIP MODEL"}</span>
                            </button>
                            <button
                              type="button"
                              className="fd-skew-btn"
                              disabled={savingModel}
                              onClick={() => void handleSaveModel(null)}
                            >
                              <span>RESET DEFAULT</span>
                            </button>
                          </div>
                        ) : (
                          <p className="fd-amber-note">
                            Model for `{selectedEntity.entity_id}` is controlled by its{" "}
                            {selectedEntity.category === "builder"
                              ? "project builder harness settings"
                              : "Agent Hall profile specification"}
                            .
                          </p>
                        )}
                      </div>

                      {/* EQUIPPED SLOTS & JUMP CARDS */}
                      <div className="fd-grid-2">
                        <div className="fd-plate">
                          <div className="fd-plate-kicker">
                            EQUIPPED TOOLS ({selectedEntity.tools.length})
                          </div>
                          <div className="fd-chip-cloud">
                            {selectedEntity.tools.length > 0 ? (
                              selectedEntity.tools.map((t) => (
                                <span key={t} className="fd-gear-chip fd-mono">
                                  {t}
                                </span>
                              ))
                            ) : (
                              <span className="fd-text-muted">Zero LLM tools (pure schema/pass)</span>
                            )}
                          </div>
                        </div>

                        <div className="fd-plate">
                          <div className="fd-plate-kicker">
                            OWNED SYSTEM PROMPTS &amp; CAPABILITIES
                          </div>
                          <div className="fd-chip-cloud">
                            {selectedEntity.prompt_ids.map((pid) => {
                              const entry = promptCatalog.find((p) => p.id === pid);
                              return (
                                <button
                                  key={pid}
                                  type="button"
                                  className={`fd-gear-chip fd-gear-chip-btn fd-mono ${
                                    entry?.is_overridden ? "overridden" : ""
                                  }`}
                                  onClick={() => {
                                    setSelectedPromptId(pid);
                                    setActiveTab("prompts");
                                  }}
                                  title="Open in Hot Prompt Workbench"
                                >
                                  ✎ {pid}
                                  {entry?.is_overridden ? ` v${entry.override_version}` : ""}
                                </button>
                              );
                            })}
                          </div>
                          <div className="fd-chip-cloud fd-mt-sm">
                            {selectedEntity.capabilities.map((cap) => (
                              <span key={cap} className="fd-chip">
                                #{cap}
                              </span>
                            ))}
                          </div>
                        </div>
                      </div>

                      {/* GOVERNANCE & PRIVILEGE MATRIX */}
                      <div className="fd-plate">
                        <div className="fd-plate-head">
                          <div>
                            <div className="fd-plate-kicker">
                              PRIVILEGE MATRIX // OPERATOR AUTHORITY
                            </div>
                            <p className="fd-prose-sm">
                              Dedicated privileges gate autonomous prompt hot-patching,
                              self-improvement docking, inter-agent Switchboard comms, and entity
                              forging. Click any tile to grant or revoke live.
                            </p>
                          </div>
                        </div>
                        <div className="fd-priv-grid">
                          {PRIVILEGE_SPECS.map((spec) => {
                            const granted = selectedEntity.privileges.includes(spec.id);
                            const busy = savingPrivKey === spec.id;
                            return (
                              <button
                                key={spec.id}
                                type="button"
                                disabled={busy}
                                className={`fd-priv-tile ${granted ? "granted" : ""} ${
                                  spec.highTrust ? "high-trust" : ""
                                }`}
                                onClick={() => void handleTogglePrivilege(spec.id)}
                              >
                                <div className="fd-priv-head">
                                  <span className="fd-chip fd-chip-mono">{spec.code}</span>
                                  <span className="fd-priv-title">{spec.label}</span>
                                  <span className={`fd-priv-state ${granted ? "on" : "off"}`}>
                                    {busy ? "…" : granted ? "GRANTED" : "LOCKED"}
                                  </span>
                                </div>
                                <p className="fd-priv-desc">{spec.desc}</p>
                              </button>
                            );
                          })}
                        </div>
                      </div>

                      {/* ATTACHED ENTITY TOOLS (PER-ENTITY TOOLS + USAGE CONTEXT) */}
                      <div className="fd-plate">
                        <div className="fd-plate-head">
                          <div>
                            <div className="fd-plate-kicker">
                              ATTACHED ENTITY TOOLS // SCOPED CAPABILITIES &amp; USAGE CONTEXT
                            </div>
                            <p className="fd-prose-sm">
                              Attach specialized built-in runtime tools (like{" "}
                              <code>self_update_from_source</code>) or custom project commands
                              exclusively to <code>{selectedEntity.entity_id}</code> with custom
                              usage instructions injected only into this entity&apos;s prompt.
                            </p>
                          </div>
                          <div style={{ display: "flex", gap: "6px", flexWrap: "wrap" }}>
                            <button
                              type="button"
                              className="fd-btn fd-btn-ghost"
                              onClick={() => openNewAttachedToolEditor("builtin")}
                            >
                              + Attach Built-in
                            </button>
                            <button
                              type="button"
                              className="fd-btn fd-btn-ghost"
                              onClick={() => openNewAttachedToolEditor("command")}
                            >
                              + Attach Command
                            </button>
                          </div>
                        </div>

                        {(selectedEntity.attached_tools ?? []).length === 0 &&
                        !attachedToolEditorOpen ? (
                          <p className="fd-prose-sm" style={{ opacity: 0.72, marginTop: "6px" }}>
                            No entity-specific tools attached to <code>{selectedEntity.entity_id}</code>.
                          </p>
                        ) : (
                          <div style={{ display: "flex", flexDirection: "column", gap: "8px", marginTop: "8px" }}>
                            {(selectedEntity.attached_tools ?? []).map((tool) => {
                              const busy = busyAttachedToolKey === tool.tool_name;
                              return (
                                <div
                                  key={tool.tool_name}
                                  style={{
                                    border: "1px solid rgba(255,255,255,0.12)",
                                    borderRadius: "8px",
                                    padding: "10px 12px",
                                    background: "rgba(15,23,42,0.45)",
                                  }}
                                >
                                  <div
                                    style={{
                                      display: "flex",
                                      alignItems: "center",
                                      justifyContent: "space-between",
                                      gap: "8px",
                                      flexWrap: "wrap",
                                    }}
                                  >
                                    <div style={{ display: "flex", alignItems: "center", gap: "8px", flexWrap: "wrap" }}>
                                      <span className="fd-chip fd-chip-mono">{tool.tool_name}</span>
                                      <strong style={{ fontSize: "13px" }}>{tool.display_name}</strong>
                                      <span className="fd-chip">
                                        {tool.backend.kind === "builtin"
                                          ? `builtin:${tool.backend.handler_id}`
                                          : `cmd:${tool.backend.command}`}
                                      </span>
                                      <span className={`fd-priv-state ${tool.enabled ? "on" : "off"}`}>
                                        {tool.enabled ? "ENABLED" : "DISABLED"}
                                      </span>
                                    </div>
                                    <div style={{ display: "flex", gap: "6px" }}>
                                      <button
                                        type="button"
                                        className="fd-btn fd-btn-ghost"
                                        disabled={busy}
                                        onClick={() => openEditAttachedTool(tool)}
                                      >
                                        Edit Context
                                      </button>
                                      <button
                                        type="button"
                                        className="fd-btn fd-btn-ghost"
                                        disabled={busy}
                                        onClick={() => void handleToggleAttachedTool(tool)}
                                      >
                                        {busy ? "…" : tool.enabled ? "Disable" : "Enable"}
                                      </button>
                                      <button
                                        type="button"
                                        className="fd-btn fd-btn-ghost"
                                        disabled={busy}
                                        onClick={() => void handleDeleteAttachedTool(tool.tool_name)}
                                      >
                                        Remove
                                      </button>
                                    </div>
                                  </div>
                                  <p className="fd-prose-sm" style={{ marginTop: "6px", marginBottom: "4px" }}>
                                    {tool.description}
                                  </p>
                                  {tool.usage_context && (
                                    <details style={{ marginTop: "4px" }}>
                                      <summary style={{ cursor: "pointer", fontSize: "12px", opacity: 0.85 }}>
                                        Usage context injected into prompt ({tool.usage_context.length} chars)
                                      </summary>
                                      <pre
                                        style={{
                                          whiteSpace: "pre-wrap",
                                          fontSize: "11px",
                                          marginTop: "6px",
                                          padding: "8px",
                                          borderRadius: "6px",
                                          background: "rgba(0,0,0,0.3)",
                                          maxHeight: "220px",
                                          overflow: "auto",
                                        }}
                                      >
                                        {tool.usage_context}
                                      </pre>
                                    </details>
                                  )}
                                </div>
                              );
                            })}
                          </div>
                        )}

                        {attachedToolEditorOpen && (
                          <div
                            style={{
                              marginTop: "10px",
                              padding: "12px",
                              borderRadius: "8px",
                              border: "1px solid rgba(45,212,191,0.35)",
                              background: "rgba(15,23,42,0.7)",
                              display: "flex",
                              flexDirection: "column",
                              gap: "8px",
                            }}
                          >
                            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
                              <strong style={{ fontSize: "13px" }}>
                                {editingAttachedToolName
                                  ? `Edit Attached Tool: ${editingAttachedToolName}`
                                  : `Attach ${toolDraftKind === "builtin" ? "Built-in" : "Command"} Tool to ${selectedEntity.entity_id}`}
                              </strong>
                              <button
                                type="button"
                                className="fd-btn fd-btn-ghost"
                                onClick={() => setAttachedToolEditorOpen(false)}
                              >
                                Cancel
                              </button>
                            </div>

                            {toolDraftKind === "builtin" && (
                              <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
                                Built-in Handler
                                <select
                                  className="fd-input"
                                  value={toolDraftHandlerId}
                                  onChange={(e) => {
                                    const hid = e.target.value;
                                    setToolDraftHandlerId(hid);
                                    const found = builtinAttachableTools.find((b) => b.handler_id === hid);
                                    if (found && !editingAttachedToolName) {
                                      setToolDraftName(found.default_tool_name);
                                      setToolDraftDisplayName(found.display_name);
                                      setToolDraftDescription(found.description);
                                      setToolDraftUsageContext(found.default_usage_context);
                                    }
                                  }}
                                >
                                  {builtinAttachableTools.map((b) => (
                                    <option key={b.handler_id} value={b.handler_id}>
                                      {b.display_name} ({b.handler_id})
                                    </option>
                                  ))}
                                </select>
                              </label>
                            )}

                            <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: "8px" }}>
                              <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
                                Tool Name (snake_case)
                                <input
                                  className="fd-input"
                                  value={toolDraftName}
                                  disabled={Boolean(editingAttachedToolName)}
                                  placeholder="e.g. deploy_staging"
                                  onChange={(e) => setToolDraftName(e.target.value)}
                                />
                              </label>
                              <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
                                Display Name
                                <input
                                  className="fd-input"
                                  value={toolDraftDisplayName}
                                  placeholder="e.g. Deploy Staging"
                                  onChange={(e) => setToolDraftDisplayName(e.target.value)}
                                />
                              </label>
                            </div>

                            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
                              Tool Description (schema summary)
                              <input
                                className="fd-input"
                                value={toolDraftDescription}
                                placeholder="Concise description shown in the tool schema"
                                onChange={(e) => setToolDraftDescription(e.target.value)}
                              />
                            </label>

                            {toolDraftKind === "command" && (
                              <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: "8px" }}>
                                <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
                                  Executable Command
                                  <input
                                    className="fd-input"
                                    value={toolDraftCommand}
                                    placeholder="./scripts/deploy.sh"
                                    onChange={(e) => setToolDraftCommand(e.target.value)}
                                  />
                                </label>
                                <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
                                  Default Args (space-separated)
                                  <input
                                    className="fd-input"
                                    value={toolDraftArgs}
                                    placeholder="--env staging"
                                    onChange={(e) => setToolDraftArgs(e.target.value)}
                                  />
                                </label>
                                <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
                                  Working Directory (optional, relative to repo)
                                  <input
                                    className="fd-input"
                                    value={toolDraftCwd}
                                    placeholder="leave blank for repo root"
                                    onChange={(e) => setToolDraftCwd(e.target.value)}
                                  />
                                </label>
                                <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
                                  Timeout (seconds)
                                  <input
                                    className="fd-input"
                                    type="number"
                                    value={toolDraftTimeoutSecs}
                                    onChange={(e) => setToolDraftTimeoutSecs(e.target.value)}
                                  />
                                </label>
                                <label style={{ display: "flex", alignItems: "center", gap: "6px", fontSize: "12px" }}>
                                  <input
                                    type="checkbox"
                                    checked={toolDraftDetached}
                                    onChange={(e) => setToolDraftDetached(e.target.checked)}
                                  />
                                  Launch detached (fire-and-forget)
                                </label>
                              </div>
                            )}

                            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
                              Usage Context (injected ONLY into {selectedEntity.entity_id}&apos;s system prompt)
                              <textarea
                                className="fd-input"
                                rows={6}
                                value={toolDraftUsageContext}
                                placeholder="Explain when and how this entity should use this tool, safety constraints, and caveats..."
                                onChange={(e) => setToolDraftUsageContext(e.target.value)}
                              />
                            </label>

                            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
                              <label style={{ display: "flex", alignItems: "center", gap: "6px", fontSize: "12px" }}>
                                <input
                                  type="checkbox"
                                  checked={toolDraftEnabled}
                                  onChange={(e) => setToolDraftEnabled(e.target.checked)}
                                />
                                Enabled immediately
                              </label>
                              <button
                                type="button"
                                className="fd-btn fd-btn-primary"
                                disabled={savingAttachedTool || !toolDraftName.trim()}
                                onClick={() => void handleSaveAttachedTool()}
                              >
                                {savingAttachedTool ? "Saving…" : "Save Attached Tool"}
                              </button>
                            </div>
                          </div>
                        )}
                      </div>
                    </div>
                  )}

                  {/* TAB 2: CONTEXT ANALYZER */}
                  {activeTab === "context" && (
                    <div className="fd-tab-stack">
                      <div className="fd-plate">
                        <div className="fd-plate-head">
                          <div>
                            <div className="fd-plate-kicker">
                              LIVE PRE-EXECUTION CONTEXT COMPOSITION
                            </div>
                            <div className="fd-ctx-summary-line fd-mono">
                              {loadingContext
                                ? "INSPECTING LIVE CONTEXT…"
                                : tb
                                  ? `TOTAL ~${tb.total_estimated_tokens.toLocaleString()} TOK · EXCLUDED ~${tb.excluded_estimated_tokens.toLocaleString()} TOK · POLICY: ${contextReport?.context_policy}`
                                  : "No composition data available."}
                            </div>
                          </div>
                          {contextReport?.repeated_unchanged_estimated_tokens ? (
                            <span className="fd-chip fd-chip-amber">
                              BLOAT ALERT: ~
                              {contextReport.repeated_unchanged_estimated_tokens.toLocaleString()}{" "}
                              REPEATED TOK
                            </span>
                          ) : null}
                        </div>

                        {tb && (
                          <>
                            <div className="fd-budget-bar" aria-label="Context token breakdown">
                              {(
                                [
                                  ["PROMPTS", tb.instructions_tokens, "#5cf0b0"],
                                  ["KB", tb.kb_tokens, "#38bdf8"],
                                  ["HISTORY", tb.project_history_tokens, "#a855f7"],
                                  ["SKILLS", tb.skills_tokens, "#f59e0b"],
                                  ["CHAT", tb.conversations_tokens, "#f472b6"],
                                ] as Array<[string, number, string]>
                              )
                                .filter(([, v]) => v > 0)
                                .map(([label, val, color]) => (
                                  <div
                                    key={label}
                                    className="fd-budget-seg"
                                    style={{
                                      width: `${Math.max((val / totalCtxTokens) * 100, 3)}%`,
                                      background: color,
                                    }}
                                    title={`${label}: ~${val.toLocaleString()} tokens`}
                                  />
                                ))}
                            </div>
                            <div className="fd-budget-legend fd-mono">
                              <span>
                                <i style={{ background: "#5cf0b0" }} /> PROMPTS{" "}
                                {formatCompactTokens(tb.instructions_tokens)}
                              </span>
                              <span>
                                <i style={{ background: "#38bdf8" }} /> KB{" "}
                                {formatCompactTokens(tb.kb_tokens)}
                              </span>
                              <span>
                                <i style={{ background: "#a855f7" }} /> HISTORY{" "}
                                {formatCompactTokens(tb.project_history_tokens)}
                              </span>
                              <span>
                                <i style={{ background: "#f59e0b" }} /> SKILLS{" "}
                                {formatCompactTokens(tb.skills_tokens)}
                              </span>
                              <span>
                                <i style={{ background: "#f472b6" }} /> CHAT{" "}
                                {formatCompactTokens(tb.conversations_tokens)}
                              </span>
                              {typeof contextReport?.stable_prefix_estimated_tokens === "number" && (
                                <span className="fd-text-mint">
                                  PREFIX {formatCompactTokens(contextReport.stable_prefix_estimated_tokens)}
                                </span>
                              )}
                            </div>
                          </>
                        )}

                        <div className="fd-filter-strip fd-mt-sm">
                          {(
                            [
                              ["all", "ALL PIECES"],
                              [
                                "instructions",
                                `PROMPTS (${contextReport?.active_instructions.length ?? 0})`,
                              ],
                              ["kb", `KB (${contextReport?.included_kb_docs.length ?? 0})`],
                              [
                                "history",
                                `HISTORY (${contextReport?.project_history.length ?? 0})`,
                              ],
                              ["skills", `SKILLS (${contextReport?.selected_skills.length ?? 0})`],
                              [
                                "conversations",
                                `CHAT (${contextReport?.relevant_conversations.length ?? 0})`,
                              ],
                              [
                                "excluded",
                                `EXCLUDED (${contextReport?.excluded_context.length ?? 0})`,
                              ],
                            ] as Array<[ContextBucketFilter, string]>
                          ).map(([k, label]) => (
                            <button
                              key={k}
                              type="button"
                              className={`fd-filter-chip ${contextFilter === k ? "active" : ""}`}
                              onClick={() => setContextFilter(k)}
                            >
                              {label}
                            </button>
                          ))}
                        </div>
                      </div>

                      <div className="fd-ctx-list">
                        {contextItems.included.map((item) => {
                          const expanded = expandedContextId === item.id;
                          const isOverride = item.origin_kind === "live_prompt_override";
                          return (
                            <div
                              key={item.id}
                              className={`fd-ctx-card ${isOverride ? "override" : ""}`}
                            >
                              <button
                                type="button"
                                className="fd-ctx-card-head"
                                onClick={() =>
                                  setExpandedContextId((cur) =>
                                    cur === item.id ? null : item.id
                                  )
                                }
                              >
                                <div className="fd-ctx-title-wrap">
                                  <span
                                    className={`fd-chip ${
                                      isOverride ? "fd-chip-mint" : "fd-chip-mono"
                                    }`}
                                  >
                                    {item.origin_label ?? item.category}
                                  </span>
                                  <span className="fd-ctx-title">{item.title}</span>
                                </div>
                                <span className="fd-mono fd-ctx-tok">
                                  ~{item.estimated_tokens.toLocaleString()} tok {expanded ? "▴" : "▾"}
                                </span>
                              </button>
                              <div className="fd-ctx-meta-line">
                                <span>
                                  <InlineCodeText text={item.selection_reason} codeClassName="fd-inline-code" />
                                </span>
                                {item.origin_location && (
                                  <code className="fd-mono">{item.origin_location}</code>
                                )}
                              </div>
                              {expanded && (
                                <pre className="fd-code-block fd-mono">
                                  {item.full_content ?? item.preview ?? "(no preview)"}
                                </pre>
                              )}
                            </div>
                          );
                        })}

                        {contextItems.excluded.map((ex) => (
                          <div key={`ex:${ex.id}`} className="fd-ctx-card excluded">
                            <div className="fd-ctx-card-head">
                              <div className="fd-ctx-title-wrap">
                                <span className="fd-chip fd-chip-amber">EXCLUDED</span>
                                <span className="fd-ctx-title">{ex.title}</span>
                              </div>
                              <span className="fd-mono fd-ctx-tok">
                                ~{ex.estimated_tokens.toLocaleString()} tok saved
                              </span>
                            </div>
                            <div className="fd-ctx-meta-line">
                              <span>{ex.exclusion_reason}</span>
                              <code className="fd-mono">{ex.source}</code>
                            </div>
                          </div>
                        ))}
                      </div>
                    </div>
                  )}

                  {/* TAB 3: HOT-CONFIGURABLE PROMPTS WORKBENCH */}
                  {activeTab === "prompts" && (
                    <div className="fd-tab-stack">
                      <div className="fd-plate">
                        <div className="fd-plate-head">
                          <div>
                            <div className="fd-plate-kicker">
                              HOT-RELOADABLE SYSTEM PROMPT WORKBENCH
                            </div>
                            <div className="fd-chip-cloud fd-mt-xs">
                              {selectedEntity.prompt_ids.map((pid) => {
                                const entry = promptCatalog.find((p) => p.id === pid);
                                return (
                                  <button
                                    key={pid}
                                    type="button"
                                    className={`fd-filter-chip ${
                                      selectedPromptId === pid ? "active" : ""
                                    }`}
                                    onClick={() => setSelectedPromptId(pid)}
                                  >
                                    {pid}
                                    {entry?.is_overridden ? ` (v${entry.override_version})` : ""}
                                    {entry?.pinned_by_operator ? " 🔒" : ""}
                                  </button>
                                );
                              })}
                            </div>
                          </div>
                          <div className="fd-mode-toggle">
                            <button
                              type="button"
                              className={`fd-filter-chip ${
                                promptViewMode === "edit" ? "active" : ""
                              }`}
                              onClick={() => setPromptViewMode("edit")}
                            >
                              EDIT LIVE
                            </button>
                            <button
                              type="button"
                              className={`fd-filter-chip ${
                                promptViewMode === "diff" ? "active" : ""
                              }`}
                              onClick={() => setPromptViewMode("diff")}
                            >
                              BASELINE DIFF
                            </button>
                          </div>
                        </div>

                        {!selectedPromptEntry ? (
                          <div className="fd-empty-note">
                            Prompt `{selectedPromptId || "none"}` is dynamically synthesized per
                            project (not a static override slot).
                          </div>
                        ) : (
                          <>
                            <div className="fd-prompt-status-bar fd-mono">
                              <span>
                                SOURCE: {selectedPromptEntry.source_file} ::{" "}
                                {selectedPromptEntry.source_symbol}
                              </span>
                              <span>
                                {selectedPromptEntry.is_overridden
                                  ? `LIVE OVERRIDE v${selectedPromptEntry.override_version} BY ${
                                      selectedPromptEntry.override_updated_by ?? "operator"
                                    }`
                                  : "CANONICAL RUST BASELINE"}
                              </span>
                              <span>
                                {promptDraftText.length.toLocaleString()} CHARS (~
                                {Math.ceil(promptDraftText.length / 4).toLocaleString()} TOK)
                              </span>
                            </div>

                            {promptViewMode === "edit" ? (
                              <textarea
                                className="fd-textarea fd-prompt-editor fd-mono"
                                rows={14}
                                value={promptDraftText}
                                onChange={(ev) => setPromptDraftText(ev.target.value)}
                                spellCheck={false}
                              />
                            ) : (
                              <div className="fd-diff-viewer fd-mono">
                                {diffLines.map((line, idx) => (
                                  <div key={idx} className={`fd-diff-line fd-diff-${line.kind}`}>
                                    <span className="fd-diff-sigil">
                                      {line.kind === "add"
                                        ? "+"
                                        : line.kind === "del"
                                          ? "-"
                                          : " "}
                                    </span>
                                    <span>{line.text || " "}</span>
                                  </div>
                                ))}
                              </div>
                            )}

                            <div className="fd-prompt-controls">
                              <label className="fd-pin-toggle">
                                <input
                                  type="checkbox"
                                  checked={promptPinned}
                                  onChange={(ev) => setPromptPinned(ev.target.checked)}
                                />
                                <span>
                                  <strong>OPERATOR PIN LOCK</strong> — Prevent autonomous agents
                                  from hot-patching this prompt (forces Inbox human approval)
                                </span>
                              </label>
                              <input
                                className="fd-input"
                                value={promptRationale}
                                onChange={(ev) => setPromptRationale(ev.target.value)}
                                placeholder="Change rationale (stored in AutonomyEngine revision ledger)…"
                              />
                              <div className="fd-action-row">
                                <button
                                  type="button"
                                  className="fd-skew-btn fd-skew-btn-emerald"
                                  disabled={savingPrompt || promptDraftText.trim().length < 40}
                                  onClick={() => void handleSavePrompt()}
                                >
                                  <span>
                                    {savingPrompt ? "HOT-APPLYING…" : "HOT-APPLY LIVE PROMPT"}
                                  </span>
                                </button>
                                {selectedPromptEntry.is_overridden && (
                                  <button
                                    type="button"
                                    className="fd-skew-btn fd-skew-btn-amber"
                                    disabled={savingPrompt}
                                    onClick={() => void handleRevertPrompt(null)}
                                  >
                                    <span>↺ REVERT TO CANONICAL BASELINE</span>
                                  </button>
                                )}
                              </div>
                            </div>
                          </>
                        )}
                      </div>

                      {/* PROMPT REVISION HISTORY */}
                      <div className="fd-plate">
                        <div className="fd-plate-kicker">
                          REVISION LEDGER ({promptHistory.length})
                        </div>
                        {promptHistory.length === 0 ? (
                          <div className="fd-empty-note">
                            Running unmodified canonical Rust prompt — no overrides recorded yet.
                          </div>
                        ) : (
                          <div className="fd-history-list">
                            {promptHistory.map((rev) => (
                              <div key={rev.revision_id} className="fd-history-row">
                                <div>
                                  <div className="fd-history-head">
                                    <span className="fd-chip fd-chip-mono">v{rev.version}</span>
                                    <span className="fd-chip">
                                      {formatActor(rev.actor)}
                                    </span>
                                    {rev.pinned_by_operator && (
                                      <span className="fd-chip fd-chip-amber">PINNED</span>
                                    )}
                                    {!rev.prompt_text && (
                                      <span className="fd-chip fd-chip-mint">REVERTED TO BASE</span>
                                    )}
                                    <span className="fd-mono fd-text-muted">
                                      {formatShortTime(rev.created_at)}
                                    </span>
                                  </div>
                                  <div className="fd-history-rationale">{rev.rationale}</div>
                                  {rev.evidence && (
                                    <div className="fd-history-evidence fd-mono">
                                      Evidence: {rev.evidence}
                                    </div>
                                  )}
                                </div>
                                {rev.prompt_text && (
                                  <button
                                    type="button"
                                    className="fd-filter-chip"
                                    disabled={savingPrompt}
                                    onClick={() => void handleRevertPrompt(rev.version)}
                                  >
                                    RESTORE v{rev.version}
                                  </button>
                                )}
                              </div>
                            ))}
                          </div>
                        )}
                      </div>
                    </div>
                  )}

                  {/* TAB 4: HYBRID INTER-AGENT ROUTER SWITCHBOARD */}
                  {activeTab === "comms" && (
                    <div className="fd-tab-stack">
                      <form className="fd-plate fd-comms-composer" onSubmit={handleSendRouteMessage}>
                        <div className="fd-plate-head">
                          <div>
                            <div className="fd-plate-kicker">
                              CENTRAL HYBRID INTER-AGENT ROUTER // SWITCHBOARD
                            </div>
                            <p className="fd-prose-sm">
                              Transmit directly (0-LLM) to any named unit, OR let the hybrid
                              Switchboard auto-route by capability (System One Decisions API +
                              deterministic directory fallback).
                            </p>
                          </div>
                          <div className="fd-mode-toggle">
                            <button
                              type="button"
                              className={`fd-filter-chip ${routeMode === "direct" ? "active" : ""}`}
                              onClick={() => setRouteMode("direct")}
                            >
                              DIRECT (0-LLM)
                            </button>
                            <button
                              type="button"
                              className={`fd-filter-chip ${routeMode === "auto" ? "active" : ""}`}
                              onClick={() => setRouteMode("auto")}
                            >
                              SMART AUTO-ROUTE
                            </button>
                          </div>
                        </div>

                        <div className="fd-grid-2">
                          {routeMode === "direct" ? (
                            <label className="fd-field">
                              <span className="fd-field-label">TARGET UNIT</span>
                              <select
                                className="fd-input fd-mono"
                                value={routeTargetId}
                                onChange={(ev) => setRouteTargetId(ev.target.value)}
                              >
                                {(directory?.entities ?? [])
                                  .filter((e) => e.category !== "builder")
                                  .map((e) => (
                                    <option key={e.entity_id} value={e.entity_id}>
                                      [{e.icon_glyph}] {e.display_name} ({e.entity_id})
                                    </option>
                                  ))}
                              </select>
                            </label>
                          ) : (
                            <label className="fd-field">
                              <span className="fd-field-label">
                                CAPABILITY / PROBLEM QUERY
                              </span>
                              <input
                                className="fd-input"
                                value={routeCapabilityQuery}
                                onChange={(ev) => setRouteCapabilityQuery(ev.target.value)}
                                placeholder="e.g. token cache regression, mesh peer crash, quota pacing…"
                              />
                            </label>
                          )}
                          <label className="fd-field">
                            <span className="fd-field-label">SUBJECT</span>
                            <input
                              className="fd-input"
                              value={routeSubject}
                              onChange={(ev) => setRouteSubject(ev.target.value)}
                              placeholder="Short subject line…"
                            />
                          </label>
                        </div>

                        <label className="fd-field">
                          <span className="fd-field-label">MESSAGE / DIAGNOSTIC BRIEF *</span>
                          <textarea
                            className="fd-textarea"
                            rows={3}
                            required
                            value={routeMessage}
                            onChange={(ev) => setRouteMessage(ev.target.value)}
                            placeholder="Write the message or cross-agent consult to transmit through the Switchboard…"
                          />
                        </label>

                        <div className="fd-action-row fd-between">
                          <label className="fd-pin-toggle">
                            <input
                              type="checkbox"
                              checked={routeWaitReply}
                              onChange={(ev) => setRouteWaitReply(ev.target.checked)}
                            />
                            <span>Wait for live reply (sync)</span>
                          </label>
                          <button
                            type="submit"
                            className="fd-skew-btn fd-skew-btn-emerald"
                            disabled={sendingRoute || !routeMessage.trim()}
                          >
                            <span>
                              {sendingRoute ? "ROUTING…" : "TRANSMIT VIA SWITCHBOARD"}
                            </span>
                          </button>
                        </div>
                      </form>

                      <div className="fd-plate">
                        <div className="fd-plate-head">
                          <div className="fd-plate-kicker">
                            SWITCHBOARD TRAFFIC ({commsMessages.length})
                          </div>
                          <div className="fd-mode-toggle">
                            <button
                              type="button"
                              className={`fd-filter-chip ${!commsAllFleet ? "active" : ""}`}
                              onClick={() => setCommsAllFleet(false)}
                            >
                              THIS UNIT
                            </button>
                            <button
                              type="button"
                              className={`fd-filter-chip ${commsAllFleet ? "active" : ""}`}
                              onClick={() => setCommsAllFleet(true)}
                            >
                              ALL FLEET
                            </button>
                            <button
                              type="button"
                              className="fd-filter-chip"
                              onClick={() => void loadComms()}
                            >
                              ↻ REFRESH
                            </button>
                          </div>
                        </div>

                        {loadingComms ? (
                          <div className="fd-empty-note">LOADING SWITCHBOARD LOG…</div>
                        ) : commsMessages.length === 0 ? (
                          <div className="fd-empty-note">
                            NO INTER-AGENT TRANSMISSIONS LOGGED YET.
                          </div>
                        ) : (
                          <div className="fd-comms-list">
                            {commsMessages.map((msg) => (
                              <div key={msg.msg_id} className="fd-comms-card">
                                <div className="fd-comms-head">
                                  <span className="fd-mono fd-comms-route">
                                    {msg.from_entity_id} → {msg.to_entity_id}
                                  </span>
                                  <div className="fd-unit-badges">
                                    <span className="fd-chip fd-chip-mono">
                                      {msg.routing_mode}
                                    </span>
                                    <span className="fd-chip fd-chip-mono">
                                      HOP {msg.hop_depth}
                                    </span>
                                    <span
                                      className={`fd-chip ${
                                        msg.status === "answered" || msg.status === "delivered"
                                          ? "fd-chip-mint"
                                          : msg.status.startsWith("blocked")
                                            ? "fd-chip-amber"
                                            : "fd-chip-red"
                                      }`}
                                    >
                                      {msg.status}
                                    </span>
                                    <span className="fd-mono fd-text-muted">
                                      {formatShortTime(msg.created_at)}
                                    </span>
                                  </div>
                                </div>
                                <div className="fd-comms-subject">{msg.subject}</div>
                                <div className="fd-comms-reason">{msg.routing_reason}</div>
                                <div className="fd-comms-body">{msg.payload}</div>
                                {msg.response_summary && (
                                  <pre className="fd-code-block fd-mono fd-comms-reply">
                                    {msg.response_summary}
                                  </pre>
                                )}
                              </div>
                            ))}
                          </div>
                        )}
                      </div>
                    </div>
                  )}

                  {/* TAB 5: TELEMETRY & EFFICIENCY ARCHITECT SUMMON */}
                  {activeTab === "telemetry" && (
                    <div className="fd-tab-stack">
                      <div className="fd-plate fd-eff-console">
                        <div className="fd-plate-head">
                          <div>
                            <div className="fd-plate-kicker">
                              ⚡ EFFICIENCY ARCHITECT CONSOLE // BACKED BY `anvil-agents`
                            </div>
                            <p className="fd-prose-sm">
                              Summon the dedicated Efficiency Architect to audit this unit live,
                              hot-patch misaligned prompts (under AutonomyEngine bounds), confer
                              with System Ops, or dock verified code fixes straight onto{" "}
                              <code>anvil-agents</code>.
                            </p>
                          </div>
                        </div>
                        <textarea
                          className="fd-textarea fd-mono"
                          rows={3}
                          value={effDirective}
                          onChange={(ev) => setEffDirective(ev.target.value)}
                        />
                        <div className="fd-action-row">
                          <button
                            type="button"
                            className="fd-skew-btn fd-skew-btn-emerald"
                            disabled={summoningEff || !effDirective.trim()}
                            onClick={() => void handleSummonEfficiency()}
                          >
                            <span>
                              {summoningEff
                                ? "RUNNING LIVE AUDIT…"
                                : "⚡ SUMMON EFFICIENCY ARCHITECT"}
                            </span>
                          </button>
                        </div>
                        {effResult && (
                          <div className="fd-eff-result">
                            <div className="fd-prompt-status-bar fd-mono">
                              <span>MODEL: {effResult.model}</span>
                              <span>TOOLS: {effResult.tool_calls_executed}</span>
                              <span>
                                IN: {formatCompactTokens(effResult.input_tokens)} (CACHED{" "}
                                {formatCompactTokens(effResult.cached_input_tokens)}) / OUT:{" "}
                                {formatCompactTokens(effResult.output_tokens)}
                              </span>
                            </div>
                            <pre className="fd-code-block fd-mono">{effResult.summary}</pre>
                          </div>
                        )}
                      </div>

                      {debugSnapshot?.active_span && (
                        <div className="fd-plate" data-testid="deck-active-span">
                          <div className="fd-plate-kicker">RUNNING NOW</div>
                          <div className="fd-ctx-title-wrap">
                            <span className="fd-chip fd-chip-amber">running</span>
                            <span className="fd-mono">{debugSnapshot.active_span.model || "—"}</span>
                            <span className="fd-text-muted fd-mono">
                              started {formatShortTime(debugSnapshot.active_span.started_at)}
                              {debugSnapshot.active_span.harness
                                ? ` · ${debugSnapshot.active_span.harness}`
                                : ""}
                            </span>
                          </div>
                        </div>
                      )}

                      <div className="fd-plate">
                        <div className="fd-plate-kicker">
                          RECENT EXECUTION SPANS ({selectedStats?.runs ?? 0})
                        </div>
                        {unitTelemetry?.error && (
                          <div className="fd-span-err fd-mono" role="alert">
                            {`Couldn't ${debugSnapshot ? "refresh" : "load"} execution telemetry: ${unitTelemetry.error}`}
                          </div>
                        )}
                        {!unitTelemetry ? (
                          <div className="fd-empty-note">LOADING EXECUTION TELEMETRY…</div>
                        ) : unitTelemetry.error && !debugSnapshot ? null : !debugSnapshot || debugSnapshot.recent_spans.length === 0 ? (
                          <div className="fd-empty-note">
                            NO RECENT SPANS RECORDED FOR `{selectedEntity.building_id}`.
                          </div>
                        ) : (
                          <div className="fd-span-list">
                            {debugSnapshot.recent_spans.map((span) => {
                              const openSpan = expandedSpanId === span.span_id;
                              const cachePct =
                                span.input_tokens > 0
                                  ? Math.round((span.cached_input_tokens / span.input_tokens) * 100)
                                  : 0;
                              return (
                                <div key={span.span_id} className="fd-ctx-card">
                                  <button
                                    type="button"
                                    className="fd-ctx-card-head"
                                    onClick={() =>
                                      setExpandedSpanId((cur) =>
                                        cur === span.span_id ? null : span.span_id
                                      )
                                    }
                                  >
                                    <div className="fd-ctx-title-wrap">
                                      <span
                                        className={`fd-chip ${
                                          span.status === "completed"
                                            ? "fd-chip-mint"
                                            : span.status === "running"
                                              ? "fd-chip-amber"
                                              : "fd-chip-red"
                                        }`}
                                      >
                                        {span.status}
                                      </span>
                                      <span className="fd-mono">{span.model || "—"}</span>
                                      <span className="fd-text-muted fd-mono">
                                        {(span.duration_ms / 1000).toFixed(1)}s ·{" "}
                                        {span.tool_calls.length} tools
                                      </span>
                                    </div>
                                    <span className="fd-mono fd-ctx-tok">
                                      {formatCompactTokens(span.input_tokens)} in ({cachePct}% cache)
                                      / {formatCompactTokens(span.output_tokens)} out{" "}
                                      {openSpan ? "▴" : "▾"}
                                    </span>
                                  </button>
                                  {span.failure_detail && (
                                    <div className="fd-span-err fd-mono">{span.failure_detail}</div>
                                  )}
                                  {openSpan && (
                                    <pre className="fd-code-block fd-mono">
                                      {`[INPUT]\n${span.input_text || "(empty)"}\n\n[OUTPUT]\n${
                                        span.output_text || "(empty)"
                                      }`}
                                    </pre>
                                  )}
                                </div>
                              );
                            })}
                          </div>
                        )}
                      </div>
                    </div>
                  )}
                </div>
              </>
            )}
          </div>
        </div>

        <datalist id="fd-catalog-models">
          {catalogModels.map((m) => (
            <option key={m.model_id} value={m.model_id}>
              {m.model_id} ({m.provider_pool} · {m.intelligence_tier})
            </option>
          ))}
        </datalist>
      </div>
    </div>
  );
};
