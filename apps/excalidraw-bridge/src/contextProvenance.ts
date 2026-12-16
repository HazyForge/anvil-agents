import type {
  ContextCompositionReportDto,
  ContextSelectionItemDto,
  RenderScene,
} from "./types";

export interface OriginStyle {
  label: string;
  shortTag: string;
  color: string;
  bg: string;
  border: string;
}

export function getContextOriginStyle(item: ContextSelectionItemDto): OriginStyle {
  const kind = (item.origin_kind ?? "").toLowerCase();
  const cat = (item.category ?? "").toLowerCase();
  if (kind === "built_in_prompt") {
    return {
      label: item.origin_label || "Built-in Crate Prompt",
      shortTag: "SYS",
      color: "#4338ca",
      bg: "#eef2ff",
      border: "#c7d2fe",
    };
  }
  if (kind === "sub_agent_prompt") {
    return {
      label: item.origin_label || "Built-in Sub-Agent Prompt",
      shortTag: "SUB",
      color: "#6d28d9",
      bg: "#f5f3ff",
      border: "#ddd6fe",
    };
  }
  if (kind === "harness_contract") {
    return {
      label: item.origin_label || "Harness Contract",
      shortTag: "CTR",
      color: "#7c3aed",
      bg: "#ede9fe",
      border: "#c4b5fd",
    };
  }
  if (kind === "composable_context") {
    return {
      label: item.origin_label || "Laws & Contexts Hub",
      shortTag: "LAW",
      color: "#b45309",
      bg: "#fffbeb",
      border: "#fde68a",
    };
  }
  if (kind === "process_context") {
    return {
      label: item.origin_label || "Process Context",
      shortTag: "PRC",
      color: "#0f766e",
      bg: "#f0fdfa",
      border: "#99f6e4",
    };
  }
  if (kind === "agent_profile") {
    return {
      label: item.origin_label || "Agent Hall Profile",
      shortTag: "AGT",
      color: "#be185d",
      bg: "#fdf2f8",
      border: "#fbcfe8",
    };
  }
  if (kind === "repo_file") {
    return {
      label: item.origin_label || "Repository Root",
      shortTag: "REPO",
      color: "#c2410c",
      bg: "#fff7ed",
      border: "#fed7aa",
    };
  }
  if (kind === "project_kb" || cat === "kb") {
    return {
      label: item.origin_label || "Project KB",
      shortTag: "KB",
      color: "#0369a1",
      bg: "#f0f9ff",
      border: "#bae6fd",
    };
  }
  if (kind === "skill" || cat === "skills") {
    return {
      label: item.origin_label || "Composed Skill",
      shortTag: "SKL",
      color: "#047857",
      bg: "#ecfdf5",
      border: "#a7f3d0",
    };
  }
  if (kind === "conversation_tail" || cat === "conversations") {
    return {
      label: item.origin_label || "Chat History Tail",
      shortTag: "CHAT",
      color: "#9d174d",
      bg: "#fdf2f8",
      border: "#fbcfe8",
    };
  }
  if (kind === "cluster_state") {
    return {
      label: item.origin_label || "Live Cluster / Quotas",
      shortTag: "LIVE",
      color: "#0e7490",
      bg: "#ecfeff",
      border: "#a5f3fc",
    };
  }
  if (kind === "tool_schema") {
    return {
      label: item.origin_label || "Tool Schemas",
      shortTag: "TOOL",
      color: "#334155",
      bg: "#f1f5f9",
      border: "#cbd5e1",
    };
  }
  if (kind === "stack_state" || cat === "project_history") {
    return {
      label: item.origin_label || "Project Stack DB",
      shortTag: "STK",
      color: "#5b21b6",
      bg: "#f5f3ff",
      border: "#ddd6fe",
    };
  }
  return {
    label: item.origin_label || item.source || "Context",
    shortTag: "CTX",
    color: "#475569",
    bg: "#f8fafc",
    border: "#e2e8f0",
  };
}

export function isSystemPromptPiece(item: ContextSelectionItemDto): boolean {
  const k = (item.origin_kind ?? "").toLowerCase();
  return (
    k === "built_in_prompt" ||
    k === "sub_agent_prompt" ||
    k === "harness_contract" ||
    item.id.startsWith("sys:") ||
    item.id.startsWith("builtin:") ||
    item.id === "pm:system_prompt"
  );
}

export function flattenContextPieces(
  report: ContextCompositionReportDto
): ContextSelectionItemDto[] {
  const sysPrompts = (report.active_instructions ?? []).filter(isSystemPromptPiece);
  const otherInst = (report.active_instructions ?? []).filter((i) => !isSystemPromptPiece(i));
  return [
    ...sysPrompts,
    ...otherInst,
    ...(report.included_kb_docs ?? []),
    ...(report.selected_skills ?? []),
    ...(report.project_history ?? []),
    ...(report.relevant_conversations ?? []),
  ];
}

export interface BuildingContextQuery {
  project_id: string | null;
  target_role: string;
  harness: string | null;
  label: string;
}

/**
 * Resolve any 3D Iso building node/primitive ID to its authoritative
 * `InspectContextComposition` parameters. Returns `null` for non-LLM utility stations.
 */
export function resolveIsoBuildingContextQuery(
  nodeId: string | null,
  primId: string | null,
  scene: RenderScene | null
): BuildingContextQuery | null {
  if (!nodeId) return null;
  const allProjs = scene?.all_projects ?? [];

  if (nodeId === "belt" || nodeId === "categorizer") {
    return { project_id: null, target_role: "categorizer", harness: null, label: "Categorizer (Belt)" };
  }
  if (nodeId === "lane_q" || nodeId === "general_q") {
    return { project_id: null, target_role: "general_q", harness: null, label: "General Q AI" };
  }
  if (nodeId === "lane_unsure" || nodeId === "lookback") {
    return { project_id: null, target_role: "lookback", harness: null, label: "Lookback ? Clarify" };
  }
  if (nodeId === "lane_ops" || nodeId === "system_ops") {
    return { project_id: null, target_role: "system_ops", harness: null, label: "System Ops & Cluster Gate" };
  }
  if (nodeId === "outbound_bus" || nodeId === "outbound_composer") {
    return { project_id: null, target_role: "outbound_composer", harness: null, label: "Outbound Bus Composer" };
  }
  if (nodeId === "goal_director") {
    return { project_id: null, target_role: "goal_director", harness: null, label: "Goal Director AI" };
  }
  if (nodeId === "quota_strategist") {
    return { project_id: null, target_role: "quota_strategist", harness: null, label: "Quota Strategist AI" };
  }
  if (nodeId === "inbox_steward") {
    return { project_id: null, target_role: "inbox_steward", harness: null, label: "Inbox Steward AI" };
  }
  if (nodeId === "human_trier") {
    return { project_id: null, target_role: "human_trier", harness: null, label: "Human Trier QA" };
  }
  if (nodeId === "agent_hall") {
    const pidLower = (primId ?? "").toLowerCase();
    if (pidLower.includes("human-trier") || pidLower.includes("trier")) {
      return { project_id: null, target_role: "human_trier", harness: null, label: "Human Trier (Agent Hall)" };
    }
    if (pidLower.includes("artifact") || pidLower.includes("video")) {
      return { project_id: null, target_role: "artifact_producer", harness: null, label: "Artifact Producer (Agent Hall)" };
    }
    return { project_id: null, target_role: "specialist", harness: null, label: "Shared Agent Hall" };
  }

  // Coding Builder bay (`builder:<pid>:<harness>` or `fs:<pid>@worker:<harness>`)
  if (nodeId.startsWith("builder:")) {
    const rest = nodeId.slice("builder:".length);
    const [pid, harness] = rest.split(":");
    return {
      project_id: pid || null,
      target_role: harness === "master" ? "builder_master" : "builder",
      harness: harness || null,
      label: `Builder (${harness || "default"}) · ${pid}`,
    };
  }
  if (nodeId.startsWith("fs:")) {
    const rest = nodeId.slice("fs:".length);
    const [pid, workerPart] = rest.split("@");
    const explicitHarness = workerPart?.includes(":") ? workerPart.split(":")[1] : null;
    return {
      project_id: pid || null,
      target_role: explicitHarness === "master" ? "builder_master" : "builder",
      harness: explicitHarness || null,
      label: `Builder · ${pid}`,
    };
  }

  // Project compound (`project:0`, `project:<pid>`, `proj:<pid>`)
  if (nodeId.startsWith("project:") || nodeId.startsWith("proj:")) {
    const matched = allProjs.find(
      (p) => p.node_id === nodeId || nodeId === `project:${p.id}` || nodeId === `proj:${p.id}`
    );
    const pid = matched?.id ?? nodeId.replace(/^(project|proj):/, "");
    // Check if the user clicked directly on a builder bay primitive inside the project compound.
    const prim = primId ?? "";
    const bayMatch = prim.match(/builder_bay_[^_]+_([a-z0-9_-]+)/i);
    if (bayMatch) {
      const h = bayMatch[1].toLowerCase();
      return {
        project_id: pid,
        target_role: h === "master" ? "builder_master" : "builder",
        harness: h,
        label: `Builder (${h}) · ${matched?.name ?? pid}`,
      };
    }
    return {
      project_id: pid,
      target_role: "project_manager",
      harness: null,
      label: `Project Manager · ${matched?.name ?? pid}`,
    };
  }

  return null;
}

/**
 * Resolve a canonical `source_node_id` from a `ContextSelectionItemDto` (like `"project:world-economy"`,
 * `"fs:world-economy"`, `"contexts_hub"`, `"history"`, `"global"`, `"cluster_mesh"`, `"agent_hall"`)
 * to the actual rendered 3D Iso node ID present in `scene.nodes`.
 */
export function resolveSourceIsoNodeId(
  sourceNodeId: string | null | undefined,
  scene: RenderScene | null
): string | null {
  if (!sourceNodeId || !scene) return null;
  if (scene.nodes.some((n) => n.node_id === sourceNodeId)) {
    return sourceNodeId;
  }
  if (sourceNodeId.startsWith("project:")) {
    const pid = sourceNodeId.slice("project:".length);
    const matched = (scene.all_projects ?? []).find((p) => p.id === pid);
    if (matched && scene.nodes.some((n) => n.node_id === matched.node_id)) {
      return matched.node_id;
    }
  }
  if (sourceNodeId.startsWith("fs:")) {
    const pid = sourceNodeId.slice("fs:".length).split("@")[0];
    const fsNode = scene.nodes.find((n) => n.node_id === sourceNodeId || n.node_id.startsWith(`fs:${pid}@`));
    if (fsNode) return fsNode.node_id;
    const matched = (scene.all_projects ?? []).find((p) => p.id === pid);
    if (matched && scene.nodes.some((n) => n.node_id === matched.node_id)) {
      return matched.node_id;
    }
  }
  return null;
}
