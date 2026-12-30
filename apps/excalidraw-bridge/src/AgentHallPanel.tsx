import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { bridgeApi } from "./client";
import { InlineCodeText } from "./InlineCodeText";
import { resolveFocusRestoreTarget } from "./studioA11y";
import { humanTrierEngine, isProtectedBuiltinAgent } from "./studioPolish";
import type { AgentProfileSnapshot, ProjectSnapshot } from "./types";

interface AgentHallPanelProps {
  connected: boolean;
  projects: ProjectSnapshot[];
  refreshVersion?: number;
  onToast: (msg: string) => void;
  onFocusAgentHallOnMap?: () => void;
  onOpenForgeDeck?: () => void;
}

interface ModelPresetOption {
  id: string;
  label: string;
  tier: "small" | "medium" | "big";
  harness: string;
  model: string;
}

const MODEL_PRESETS: ModelPresetOption[] = [
  {
    id: "profile_default",
    label: "Use profile default model",
    tier: "medium",
    harness: "",
    model: "",
  },
  {
    id: "small_luna",
    label: "Small / Fast · GPT-6 Luna (native)",
    tier: "small",
    harness: "native",
    model: "gpt-6-luna",
  },
  {
    id: "small_flash_lite",
    label: "Small / Fast · Gemini 3.5 Flash Lite (Pi Ultra External)",
    tier: "small",
    harness: "pi",
    model: "google-ai-ultra/gemini-3.5-flash-lite",
  },
  {
    id: "small_haiku",
    label: "Small / Fast · Claude Haiku 5.5 (Claude)",
    tier: "small",
    harness: "claude",
    model: "claude-haiku-5-5",
  },
  {
    id: "small_sonnet_low",
    label: "Small / Fast · Claude Sonnet 5.5 Low (Antigravity 3P)",
    tier: "small",
    harness: "agy",
    model: "claude-sonnet-5-5-low",
  },
  {
    id: "med_hydrogen",
    label: "Medium · Gemini 4 Hydrogen (Pi Ultra External)",
    tier: "medium",
    harness: "pi",
    model: "google-ai-ultra/gemini-4-hydrogen",
  },
  {
    id: "big_astra",
    label: "Big / Smart · GPT-6.3 Astra (native)",
    tier: "big",
    harness: "native",
    model: "gpt-6.3-astra",
  },
  {
    id: "big_neon",
    label: "Big / Smart · Gemini 4 Neon High (Antigravity)",
    tier: "big",
    harness: "agy",
    model: "gemini-4-neon-high",
  },
  {
    id: "big_opus",
    label: "Big / Smart · Claude Opus 5.6 (Claude)",
    tier: "big",
    harness: "claude",
    model: "claude-opus-5-6",
  },
];

interface AgentDraft {
  id: string;
  name: string;
  description: string;
  pm_context: string;
  agent_kind: "human_trier" | "specialist" | "artifact_producer";
  bound_project: string;
  backing_project_id: string;
  auto_debrief_backing_project: boolean;
  harness: string;
  model: string;
  target_url: string;
  launch_hint: string;
  job_instructions: string;
  allowed_tools: string[];
  enabled: boolean;
}

const emptyDraft = (defaultProject: string): AgentDraft => ({
  id: "",
  name: "",
  description: "",
  pm_context: "",
  agent_kind: "human_trier",
  bound_project: defaultProject,
  backing_project_id: "",
  auto_debrief_backing_project: true,
  harness: "native",
  model: "gpt-6-luna",
  target_url: "",
  launch_hint: "",
  job_instructions: "",
  allowed_tools: [],
  enabled: true,
});

const SPECIALIST_TOOLS = [
  "read_file",
  "list_files",
  "grep",
  "git_diff",
  "run_check_command",
  "web_search",
  "web_fetch",
  "browseros",
];

function slugify(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
}

export const AgentHallPanel: React.FC<AgentHallPanelProps> = ({
  connected,
  projects,
  refreshVersion = 0,
  onToast,
  onFocusAgentHallOnMap,
  onOpenForgeDeck,
}) => {
  const [profiles, setProfiles] = useState<AgentProfileSnapshot[]>([]);
  const [loaded, setLoaded] = useState(false);
  /** Model of the engine that runs Human Triers without a model of their own. */
  const [trierDefaultModel, setTrierDefaultModel] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showCreateForm, setShowCreateForm] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editorFocusNonce, setEditorFocusNonce] = useState(0);
  const [saving, setSaving] = useState(false);
  const newAgentBtnRef = useRef<HTMLButtonElement | null>(null);
  const editorTriggerRef = useRef<HTMLElement | null>(null);
  const editorFormRef = useRef<HTMLFormElement | null>(null);
  const editorNameInputRef = useRef<HTMLInputElement | null>(null);

  const captureEditorTrigger = () => {
    const active = document.activeElement;
    editorTriggerRef.current = active instanceof HTMLElement ? active : null;
  };

  const closeEditor = useCallback((restoreFocus = true) => {
    setShowCreateForm(false);
    setEditingId(null);
    if (restoreFocus) {
      const target = resolveFocusRestoreTarget(
        editorTriggerRef.current,
        newAgentBtnRef.current
      );
      target?.focus();
    }
  }, []);

  useEffect(() => {
    if (!showCreateForm) return;
    editorFormRef.current?.scrollIntoView({ block: "nearest" });
    editorNameInputRef.current?.focus();
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      const form = editorFormRef.current;
      if (form && form.contains(document.activeElement)) {
        e.preventDefault();
        e.stopPropagation();
        closeEditor(true);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [showCreateForm, editorFocusNonce, closeEditor]);

  const defaultProj = projects[0]?.project.id ?? "";
  const [draft, setDraft] = useState<AgentDraft>(() => emptyDraft(defaultProj));

  // Per-card inline Run Now state (project + model preset or custom model string + directive)
  const [runProjectByCard, setRunProjectByCard] = useState<Record<string, string>>({});
  const [runPresetByCard, setRunPresetByCard] = useState<Record<string, string>>({});
  const [runCustomModelByCard, setRunCustomModelByCard] = useState<Record<string, string>>({});
  const [runDirectiveByCard, setRunDirectiveByCard] = useState<Record<string, string>>({});
  const [runningId, setRunningId] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    if (!connected) return;
    setLoading(true);
    setError(null);
    try {
      const res = await bridgeApi.listProjectAgents("*");
      setProfiles(Array.isArray(res.profiles) ? res.profiles : []);
      setLoaded(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [connected]);

  useEffect(() => {
    void refresh();
  }, [refresh, refreshVersion]);

  useEffect(() => {
    if (!connected) return;
    let cancelled = false;
    // Optional detail: without it the card still says the default model is used.
    bridgeApi
      .getAgentDirectory()
      .then((res) => {
        if (cancelled) return;
        setTrierDefaultModel(humanTrierEngine(res?.directory?.entities ?? [])?.effective_model ?? null);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [connected, refreshVersion]);

  const builtinProfiles = useMemo(
    () => profiles.filter((p) => p.origin === "builtin"),
    [profiles],
  );
  const operatorProfiles = useMemo(
    () => profiles.filter((p) => !p.origin || p.origin === "operator"),
    [profiles],
  );
  const pmProfiles = useMemo(
    () => profiles.filter((p) => p.origin === "project_manager"),
    [profiles],
  );

  const applyTemplate = (
    kind: "novice_trier" | "analyst_trier" | "web_researcher" | "videographer",
  ) => {
    const firstProj = defaultProj;
    const mediaProj =
      projects.find((p) => p.project.id.toLowerCase().includes("media"))?.project.id ?? "";
    if (kind === "videographer") {
      setDraft({
        id: "videographer",
        name: "Videographer",
        description:
          "Produces polished app walkthroughs, product demos, and motion videos for any project using a backing media studio project and accumulated user taste feedback.",
        pm_context:
          "Use via `invoke_agent(profile_id=\"videographer\", task=..., work_id=..., target_url=..., launch_hint=..., requested_by_user=true)` whenever the user asks for a video, walkthrough, demo, or crafted media artifact. Never delegate creative recording to System Ops.",
        agent_kind: "artifact_producer",
        bound_project: "",
        backing_project_id: mediaProj,
        auto_debrief_backing_project: true,
        harness: "native",
        model: "gpt-6.3-astra",
        target_url: "",
        launch_hint: "",
        job_instructions:
          "Produce the best-looking video deliverable for the client project while strictly keeping the client repo read-only. Read `taste-and-feedback.md` and `golden-paths.md` from the backing media project first when configured, rehearse interactions before capture, visually inspect key frames with `inspect_media_frame`, commit verified H.264 MP4 deliverables directly to the client project's Artifact Store, and debrief the backing project with what worked well and what can improve.",
        allowed_tools: [],
        enabled: true,
      });
    } else if (kind === "novice_trier") {
      setDraft({
        id: firstProj ? `${firstProj}-curious-user` : "curious-first-time-user",
        name: "Curious First-Time User (Human Trier)",
        description:
          "Tries the live app like a brand-new non-technical user to surface confusing UX, broken controls, or unclear labels — runnable on small or big models.",
        pm_context:
          "Invoke when evaluating first-impression onboarding, label clarity, or beginner UX flows on the live app without peeking at source code.",
        agent_kind: "human_trier",
        bound_project: firstProj,
        backing_project_id: "",
        auto_debrief_backing_project: true,
        harness: "native",
        model: "gpt-6-luna",
        target_url: "",
        launch_hint: "",
        job_instructions:
          "Act as a curious first-time user who has never seen this codebase. Open the live app, explore the main features without guessing hidden shortcuts, click real controls, try searching/filtering/zooming, resize to mobile and desktop, and report anything confusing, slow, visually clipped, broken, or missing in plain English.",
        allowed_tools: [],
        enabled: true,
      });
    } else if (kind === "analyst_trier") {
      setDraft({
        id: firstProj ? `${firstProj}-power-analyst` : "power-analyst-trier",
        name: "Power Analyst QA (Human Trier)",
        description:
          "Exercises deep data accuracy, edge-case filtering, simulations, console/network errors, and end-to-end workflows as an expert user.",
        pm_context:
          "Invoke for thorough expert QA passes checking edge cases, data integrity, state persistence, and console/network errors on the live app.",
        agent_kind: "human_trier",
        bound_project: firstProj,
        backing_project_id: "",
        auto_debrief_backing_project: true,
        harness: "agy",
        model: "gemini-4-neon-high",
        target_url: "",
        launch_hint: "",
        job_instructions:
          "Act as a meticulous power analyst evaluating data integrity, edge cases, multi-hop workflows, state persistence, browser console errors, and layout polish. Verify concrete numbers and interactive states against what the UI claims, logging reproducible bug/visual/UX observations with exact steps and evidence.",
        allowed_tools: [],
        enabled: true,
      });
    } else {
      setDraft({
        id: firstProj ? `${firstProj}-web-scout` : "public-web-scout",
        name: "Public Web Researcher",
        description:
          "Read-only research specialist using public web search, web fetch, and BrowserOS neo MCP to feed verified findings to the Project Manager.",
        pm_context:
          "Invoke or schedule (`run_agent`) for ongoing public web research, dataset scouting, and license verification without tying up coding builders.",
        agent_kind: "specialist",
        bound_project: firstProj,
        backing_project_id: "",
        auto_debrief_backing_project: true,
        harness: "pi",
        model: "google-ai-ultra/gemini-3.5-flash-lite",
        target_url: "",
        launch_hint: "",
        job_instructions:
          "Research authoritative public data sources, verify exact licensing and reuse terms, avoid repeating already-integrated sources, and submit concise structured findings and concrete work proposals back to the Project Manager.",
        allowed_tools: ["read_file", "web_search", "web_fetch", "browseros"],
        enabled: true,
      });
    }
    captureEditorTrigger();
    setEditingId(null);
    setShowCreateForm(true);
    setEditorFocusNonce((n) => n + 1);
  };

  const startCloneForProject = (p: AgentProfileSnapshot, targetProjectId: string) => {
    captureEditorTrigger();
    const cleanProj = targetProjectId.trim();
    const projSlug = slugify(cleanProj);
    const clonedId = projSlug ? `${projSlug}-${p.id}` : `${p.id}-clone`;
    const projLabel =
      projects.find((pr) => pr.project.id === cleanProj)?.project.name || cleanProj || "Project";
    setEditingId(null);
    setDraft({
      id: clonedId,
      name: `${projLabel} ${p.name}`,
      description: p.description
        ? `${p.description} (tailored for ${projLabel})`
        : `Tailored ${p.name} clone for ${projLabel}`,
      pm_context: p.pm_context ?? "",
      agent_kind:
        p.agent_kind === "human_trier"
          ? "human_trier"
          : p.agent_kind === "artifact_producer"
            ? "artifact_producer"
            : "specialist",
      bound_project: cleanProj,
      backing_project_id: p.backing_project_id || "",
      auto_debrief_backing_project: p.auto_debrief_backing_project ?? true,
      harness: p.harness || "native",
      model: p.model || "",
      target_url: p.target_url || "",
      launch_hint: p.launch_hint || "",
      job_instructions: p.job_instructions,
      allowed_tools: p.allowed_tools ?? [],
      enabled: true,
    });
    setShowCreateForm(true);
    setEditorFocusNonce((n) => n + 1);
    onToast(
      `Pre-filled project clone "${clonedId}" for ${projLabel} — review & save to pin it.`
    );
  };

  const startEdit = (p: AgentProfileSnapshot) => {
    captureEditorTrigger();
    setEditingId(p.id);
    setDraft({
      id: p.id,
      name: p.name,
      description: p.description ?? "",
      pm_context: p.pm_context ?? "",
      agent_kind:
        p.agent_kind === "human_trier"
          ? "human_trier"
          : p.agent_kind === "artifact_producer"
            ? "artifact_producer"
            : "specialist",
      bound_project: p.bound_projects && p.bound_projects.length > 0 ? p.bound_projects[0] : "",
      backing_project_id: p.backing_project_id || "",
      auto_debrief_backing_project: p.auto_debrief_backing_project ?? true,
      harness: p.harness || "native",
      model: p.model || "",
      target_url: p.target_url || "",
      launch_hint: p.launch_hint || "",
      job_instructions: p.job_instructions,
      allowed_tools: p.allowed_tools ?? [],
      enabled: p.enabled,
    });
    setShowCreateForm(true);
    setEditorFocusNonce((n) => n + 1);
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!connected) return;
    const id = slugify(draft.id || draft.name);
    if (!id || !draft.name.trim() || !draft.job_instructions.trim()) {
      onToast("Name and persona/job instructions are required.");
      return;
    }
    setSaving(true);
    try {
      const existing = editingId ? profiles.find((p) => p.id === editingId) : undefined;
      await bridgeApi.upsertProjectAgent({
        id,
        project_id: "*",
        bound_projects: draft.bound_project ? [draft.bound_project] : [],
        origin: existing?.origin ?? "operator",
        created_by_project: existing?.created_by_project ?? null,
        agent_kind: draft.agent_kind,
        name: draft.name.trim(),
        description: draft.description.trim() || draft.name.trim(),
        pm_context: draft.pm_context.trim() || null,
        job_instructions: draft.job_instructions.trim(),
        target_url: draft.target_url.trim() || null,
        launch_hint: draft.launch_hint.trim() || null,
        backing_project_id: draft.backing_project_id.trim() || null,
        auto_debrief_backing_project: draft.auto_debrief_backing_project,
        harness: draft.harness && draft.harness !== "native" ? draft.harness : null,
        model: draft.model.trim() || null,
        allowed_tools: draft.agent_kind === "specialist" ? draft.allowed_tools : [],
        enabled: draft.enabled,
      });
      onToast(
        editingId
          ? `Updated agent "${draft.name.trim()}"`
          : `Saved hand-tailored agent "${draft.name.trim()}"`,
      );
      closeEditor(true);
      setDraft(emptyDraft(defaultProj));
      await refresh();
    } catch (err) {
      onToast(`Failed saving agent: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async (p: AgentProfileSnapshot) => {
    if (!connected) return;
    try {
      await bridgeApi.deleteProjectAgent("*", p.id);
      onToast(`Deleted agent "${p.name}"`);
      await refresh();
    } catch (err) {
      onToast(`Delete failed: ${err instanceof Error ? err.message : String(err)}`);
    }
  };

  const handleToggleEnabled = async (p: AgentProfileSnapshot) => {
    if (!connected) return;
    try {
      await bridgeApi.upsertProjectAgent({
        ...p,
        project_id: "*",
        enabled: !p.enabled,
      });
      onToast(`${!p.enabled ? "Enabled" : "Paused"} "${p.name}"`);
      await refresh();
    } catch (err) {
      onToast(`Update failed: ${err instanceof Error ? err.message : String(err)}`);
    }
  };

  const handleRunNow = async (p: AgentProfileSnapshot, targetPidOverride?: string) => {
    if (!connected) return;
    const backingLower =
      p.agent_kind === "artifact_producer" && p.backing_project_id
        ? p.backing_project_id.trim().toLowerCase()
        : "";
    const rawTargetPid =
      targetPidOverride ||
      runProjectByCard[p.id] ||
      (p.bound_projects && p.bound_projects[0]) ||
      defaultProj;
    const targetPid =
      backingLower && rawTargetPid.toLowerCase() === backingLower
        ? projects.find((proj) => proj.project.id.toLowerCase() !== backingLower)?.project.id ?? ""
        : rawTargetPid;
    if (!targetPid) {
      onToast("Select a target project to run this agent against.");
      return;
    }
    const presetId = runPresetByCard[p.id] ?? "profile_default";
    const customModel = (runCustomModelByCard[p.id] ?? "").trim();
    const preset = MODEL_PRESETS.find((m) => m.id === presetId);
    let harness_override: string | null = null;
    let model_override: string | null = null;
    if (presetId === "custom" && customModel) {
      model_override = customModel;
    } else if (preset && preset.id !== "profile_default") {
      harness_override = preset.harness || null;
      model_override = preset.model || null;
    }

    setRunningId(p.id);
    try {
      // Leave `target_url` and `launch_hint` null so backend precedence applies cleanly:
      // per-project agent tuning -> project preview_url/launch_hint -> Hall profile default.
      const res = await bridgeApi.runProjectAgent({
        project_id: targetPid,
        profile_id: p.id,
        directive: (runDirectiveByCard[p.id] ?? "").trim() || null,
        harness_override,
        model_override,
        target_url: null,
        launch_hint: null,
      });
      const r = res.result;
      const modelLabel = r.model ? `${r.harness}:${r.model}` : r.harness;
      onToast(
        `Dispatched ${p.name} (${r.agent_kind}) on ${targetPid} [${modelLabel}] — Feedback Packet will dock at ${targetPid}'s PM.`,
      );
    } catch (err) {
      onToast(`Run failed: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setRunningId(null);
    }
  };

  const renderAgentCard = (p: AgentProfileSnapshot) => {
    const isBuiltin = isProtectedBuiltinAgent(p);
    const isOperator = !p.origin || p.origin === "operator";
    const isTrier = p.agent_kind === "human_trier";
    const isProducer = p.agent_kind === "artifact_producer";
    const backingLower = p.backing_project_id?.trim().toLowerCase() || "";
    const eligibleProjects =
      isProducer && backingLower
        ? projects.filter((proj) => proj.project.id.toLowerCase() !== backingLower)
        : projects;
    const firstEligibleProj = eligibleProjects[0]?.project.id ?? defaultProj;
    const rawSelected =
      runProjectByCard[p.id] ??
      (p.bound_projects && p.bound_projects[0]) ??
      firstEligibleProj;
    const selectedProj =
      isProducer && backingLower && rawSelected.toLowerCase() === backingLower
        ? firstEligibleProj
        : rawSelected;
    const selectedPreset = runPresetByCard[p.id] ?? "profile_default";
    const modelLabel = p.model
      ? `${p.harness || "native"}:${p.model}`
      : p.harness
        ? `${p.harness}:default`
        : "default";
    const defaultModel =
      isTrier && !p.model && (!p.harness || p.harness === "native") ? trierDefaultModel : null;

    const originKind = isBuiltin ? "builtin" : isOperator ? "operator" : "pm";
    const roleKind = isProducer ? "producer" : isTrier ? "trier" : "specialist";

    return (
      <article
        key={p.id}
        className={`ctx-card agent-hall-card origin-${originKind}${p.enabled ? "" : " is-paused"}`}
        data-agent-id={p.id}
      >
        <div className="agent-hall-card-head">
          <div className="agent-hall-card-main">
            <div className="agent-hall-title-row">
              <h4 className="agent-hall-name">{p.name}</h4>
              <code className="agent-hall-slug">{p.id}</code>
              {!p.enabled && (
                <span className="agent-hall-pill paused">PAUSED</span>
              )}
              <span
                className={`agent-hall-pill origin-${originKind}`}
                title={
                  isBuiltin
                    ? "Seeded built-in Agent Hall default (editable/pausable by you, protected from silent PM edits/deletions)"
                    : isOperator
                      ? "Hand-tailored by you (protected from silent Project Manager edits/deletions)"
                      : `Created dynamically by Project Manager${p.created_by_project ? ` (${p.created_by_project})` : ""} from project context`
                }
              >
                {isBuiltin
                  ? "BUILT-IN · PROTECTED"
                  : isOperator
                    ? "BY YOU · PROTECTED"
                    : `PM · ${p.created_by_project || "AUTO"}`}
              </span>
              <span className={`agent-hall-pill role-${roleKind}`}>
                {isProducer
                  ? p.backing_project_id
                    ? `ARTIFACT PRODUCER · BACKED BY ${p.backing_project_id}`
                    : "ARTIFACT PRODUCER"
                  : isTrier
                    ? "HUMAN TRIER · RUNS APP AS USER"
                    : "READ-ONLY SPECIALIST"}
              </span>
              <span
                className="agent-hall-pill model-pill"
                title={defaultModel ? "No model set on this persona, so it runs on the Human Trier default" : undefined}
              >
                {defaultModel ? `default: ${defaultModel}` : modelLabel}
              </span>
            </div>
            <p className="agent-hall-desc">
              <InlineCodeText text={p.description} codeClassName="agent-hall-inline-code" />
            </p>
            {p.pm_context && (
              <p className="agent-hall-pm-context">
                <strong>PM Context:</strong>{" "}
                <InlineCodeText text={p.pm_context} codeClassName="agent-hall-inline-code" />
              </p>
            )}
            <div className="agent-hall-meta-row">
              <span>
                Scope:{" "}
                <strong>
                  {p.bound_projects && p.bound_projects.length > 0
                    ? p.bound_projects.join(", ")
                    : "All projects (*)"}
                </strong>
              </span>
              {p.backing_project_id && (
                <span>
                  Backing repo: <code className="agent-hall-inline-code">{p.backing_project_id}</code>
                  {p.auto_debrief_backing_project !== false ? " (auto-debrief on)" : ""}
                </span>
              )}
              {p.target_url && (
                <span>
                  URL: <code className="agent-hall-inline-code">{p.target_url}</code>
                </span>
              )}
              {p.launch_hint && (
                <span>
                  Launch: <code className="agent-hall-inline-code">{p.launch_hint}</code>
                </span>
              )}
              {!isTrier && p.allowed_tools && p.allowed_tools.length > 0 && (
                <span>Tools: {p.allowed_tools.join(", ")}</span>
              )}
            </div>
          </div>

          <div className="agent-hall-card-actions">
            <button type="button" className="btn" onClick={() => startEdit(p)}>
              Edit
            </button>
            {selectedProj && (!p.bound_projects || p.bound_projects.length === 0) && (
              <button
                type="button"
                className="btn agent-hall-clone-btn"
                title={`Clone "${p.name}" specifically for ${selectedProj} (keeps backing repo & debrief link)`}
                onClick={() => startCloneForProject(p, selectedProj)}
              >
                Clone for {selectedProj}
              </button>
            )}
            <button type="button" className="btn" onClick={() => void handleToggleEnabled(p)}>
              {p.enabled ? "Pause" : "Resume"}
            </button>
            {!isBuiltin && (
              <button
                type="button"
                className="btn red agent-hall-delete-btn"
                onClick={() => void handleDelete(p)}
              >
                Delete
              </button>
            )}
          </div>
        </div>

        {/* Inline One-Click Run Bar — swap ANY model big or small, smart or dumb per test pass! */}
        <div className="agent-hall-run-bar">
          <select
            aria-label="Target project"
            className="agent-hall-project-select"
            value={selectedProj}
            onChange={(e) =>
              setRunProjectByCard((prev) => ({ ...prev, [p.id]: e.target.value }))
            }
          >
            {eligibleProjects.map((proj) => (
              <option key={proj.project.id} value={proj.project.id}>
                {proj.project.id}
              </option>
            ))}
          </select>

          <select
            aria-label="Run model override"
            title={
              selectedPreset === "profile_default" && defaultModel
                ? `Uses the profile default model: ${defaultModel}`
                : undefined
            }
            className="agent-hall-model-select"
            value={selectedPreset}
            onChange={(e) =>
              setRunPresetByCard((prev) => ({ ...prev, [p.id]: e.target.value }))
            }
          >
            {MODEL_PRESETS.map((m) => (
              <option key={m.id} value={m.id}>
                {m.id === "profile_default" && defaultModel
                  ? `Profile default (${defaultModel})`
                  : m.label}
              </option>
            ))}
            <option value="custom">Custom / Local Ollama model…</option>
          </select>

          {selectedPreset === "custom" && (
            <input
              type="text"
              className="agent-hall-custom-model"
              placeholder="e.g. local/qwen2.5:3b or claude-haiku-5-5"
              value={runCustomModelByCard[p.id] ?? ""}
              onChange={(e) =>
                setRunCustomModelByCard((prev) => ({ ...prev, [p.id]: e.target.value }))
              }
            />
          )}

          <input
            type="text"
            className="agent-hall-directive-input"
            placeholder={
              isTrier
                ? "Optional focus for this user test pass…"
                : "Optional task prompt for this run…"
            }
            value={runDirectiveByCard[p.id] ?? ""}
            onChange={(e) =>
              setRunDirectiveByCard((prev) => ({ ...prev, [p.id]: e.target.value }))
            }
          />

          <button
            type="button"
            className="btn primary"
            disabled={!connected || !p.enabled || !selectedProj || runningId === p.id}
            onClick={() => void handleRunNow(p, selectedProj)}
          >
            {runningId === p.id
              ? "Dispatching…"
              : isTrier
                ? "Run as User"
                : "Run Now"}
          </button>
        </div>
      </article>
    );
  };

  const pendingText = error ? "Agent Hall could not be loaded." : "Loading agents…";

  return (
    <div className="ctx-panel agent-hall-panel">
      <div
        style={{
          display: "flex",
          justifyContent: "space-between",
          alignItems: "center",
          flexWrap: "wrap",
          gap: 10,
        }}
      >
        <div>
          <h3 style={{ margin: 0 }}>Shared Agent Hall · Built-In, Hand-Tailored &amp; PM-Created</h3>
          <p className="wb-muted" style={{ margin: "4px 0 0", fontSize: 12.5 }}>
            One unified roster for all reusable cross-project agents (<strong>Human Triers</strong>,{" "}
            <strong>Artifact Producers</strong> like Videographer, and{" "}
            <strong>Read-Only Specialists</strong>). Prefer keeping one shared agent here and setting
            strictly isolated per-project instructions, preview URLs, and contexts in{" "}
            <strong>Contexts Hub → Per-Project Agent Tuning</strong>; use{" "}
            <strong>Clone for &lt;project&gt;</strong> when a project wants its own dedicated persona
            still feeding back to a shared backing suite (e.g. <code>hazy-media-suite</code>).
          </p>
        </div>
        <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
          {onOpenForgeDeck && (
            <button
              type="button"
              className="btn"
              onClick={onOpenForgeDeck}
              title="Inspect Agent Hall personas, prompts, and privileges in Forge Deck"
            >
              Open in Forge Deck
            </button>
          )}
          {onFocusAgentHallOnMap && (
            <button type="button" className="btn" onClick={onFocusAgentHallOnMap}>
              Focus on Map
            </button>
          )}
          <button type="button" className="btn" onClick={() => void refresh()} disabled={loading}>
            {loading ? "Refreshing…" : "Refresh"}
          </button>
          <button
            ref={newAgentBtnRef}
            type="button"
            className="btn primary"
            aria-expanded={showCreateForm}
            aria-controls="agent-hall-editor-form"
            onClick={() => {
              if (showCreateForm) {
                closeEditor(true);
                return;
              }
              captureEditorTrigger();
              setEditingId(null);
              setDraft(emptyDraft(defaultProj));
              setShowCreateForm(true);
              setEditorFocusNonce((n) => n + 1);
            }}
          >
            {showCreateForm ? "Close Form" : "+ New Hand-Tailored Agent"}
          </button>
        </div>
      </div>

      {error && (
        <div className="doctor-error-banner" role="alert">
          Failed loading Agent Hall: {error}
        </div>
      )}

      {/* Quick Starter Presets */}
      <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
        <span className="wb-muted" style={{ fontSize: 12 }}>
          Quick hand-tailored templates:
        </span>
        <button type="button" className="btn" onClick={() => applyTemplate("videographer")}>
          + Videographer (Backed by Hazy Media Suite)
        </button>
        <button type="button" className="btn" onClick={() => applyTemplate("novice_trier")}>
          + Novice User Trier (Small/Fast Model)
        </button>
        <button type="button" className="btn" onClick={() => applyTemplate("analyst_trier")}>
          + Power Analyst Trier (Big/Smart Model)
        </button>
        <button type="button" className="btn" onClick={() => applyTemplate("web_researcher")}>
          + Public Web Researcher
        </button>
      </div>

      {showCreateForm && (
        <form
          ref={editorFormRef}
          id="agent-hall-editor-form"
          role="region"
          aria-label={editingId ? `Edit Agent (${editingId})` : "Create Hand-Tailored Agent"}
          className="ctx-card"
          onSubmit={(e) => void handleSave(e)}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.preventDefault();
              e.stopPropagation();
              closeEditor(true);
            }
          }}
        >
          <h4 style={{ margin: "0 0 10px" }}>
            {editingId ? `Edit Agent (${editingId})` : "Create Hand-Tailored Agent (By You)"}
          </h4>
          <div className="ctx-form-grid">
            <label className="ctx-field">
              <span>Agent Type</span>
              <select
                value={draft.agent_kind}
                onChange={(e) =>
                  setDraft((d) => ({
                    ...d,
                    agent_kind:
                      e.target.value === "human_trier"
                        ? "human_trier"
                        : e.target.value === "artifact_producer"
                          ? "artifact_producer"
                          : "specialist",
                  }))
                }
              >
                <option value="artifact_producer">
                  Artifact Producer (repo-backed creator like Videographer → client Artifact Store + debrief loop)
                </option>
                <option value="human_trier">
                  Human Trier Persona (runs live app as a real human user → PM Feedback Packet)
                </option>
                <option value="specialist">
                  Read-Only Specialist (code / web / BrowserOS research → PM proposals)
                </option>
              </select>
            </label>

            <label className="ctx-field">
              <span>Project Scope</span>
              <select
                value={draft.bound_project}
                onChange={(e) => setDraft((d) => ({ ...d, bound_project: e.target.value }))}
              >
                <option value="">★ Reusable across ALL projects (*)</option>
                {projects.map((p) => (
                  <option key={p.project.id} value={p.project.id}>
                    {p.project.id} ({p.project.name})
                  </option>
                ))}
              </select>
            </label>
          </div>

          <div className="ctx-form-grid">
            <label className="ctx-field">
              <span>Display Name</span>
              <input
                ref={editorNameInputRef}
                type="text"
                value={draft.name}
                onChange={(e) => setDraft((d) => ({ ...d, name: e.target.value }))}
                placeholder="e.g. World Economy Curious User"
                required
              />
            </label>
            <label className="ctx-field">
              <span>Profile Slug ID (optional — auto-generated from name)</span>
              <input
                type="text"
                value={draft.id}
                disabled={Boolean(editingId)}
                onChange={(e) => setDraft((d) => ({ ...d, id: e.target.value }))}
                placeholder="e.g. world-economy-user-trier"
              />
            </label>
          </div>

          <div className="ctx-form-grid">
            <label className="ctx-field">
              <span>Default Harness (any model family)</span>
              <select
                value={draft.harness}
                onChange={(e) => setDraft((d) => ({ ...d, harness: e.target.value }))}
              >
                <option value="native">native (OpenAI/Codex gpt-* or local/Ollama)</option>
                <option value="pi">pi (Google AI Ultra External — Flash Lite / Hydrogen / Neon)</option>
                <option value="claude">claude (Anthropic — Haiku 5.5 / Sonnet / Opus)</option>
                <option value="agy">agy (Antigravity — Gemini Neon / Claude 3P)</option>
                <option value="codex">codex (OpenAI Codex CLI)</option>
              </select>
            </label>

            <label className="ctx-field">
              <span>Default Model (big or small, smart or dumb — overridable per run)</span>
              <input
                type="text"
                value={draft.model}
                onChange={(e) => setDraft((d) => ({ ...d, model: e.target.value }))}
                placeholder="e.g. gpt-6-luna, claude-haiku-5-5, google-ai-ultra/gemini-3.5-flash-lite, gemini-4-neon-high, local/qwen2.5:3b"
              />
            </label>
          </div>

          {draft.agent_kind === "artifact_producer" && (
            <div className="ctx-form-grid">
              <label className="ctx-field">
                <span>Backing Capability Project (draws recipes/KB &amp; receives debriefs)</span>
                <select
                  value={draft.backing_project_id}
                  onChange={(e) =>
                    setDraft((d) => ({ ...d, backing_project_id: e.target.value }))
                  }
                >
                  <option value="">(None — standalone producer)</option>
                  {projects.map((p) => (
                    <option key={p.project.id} value={p.project.id}>
                      {p.project.id} ({p.project.name})
                    </option>
                  ))}
                </select>
              </label>
              <label
                className="ctx-field"
                style={{ justifyContent: "center", flexDirection: "row", alignItems: "center", gap: 8 }}
              >
                <input
                  type="checkbox"
                  checked={draft.auto_debrief_backing_project}
                  onChange={(e) =>
                    setDraft((d) => ({
                      ...d,
                      auto_debrief_backing_project: e.target.checked,
                    }))
                  }
                />
                <span>Auto-dock production debriefs &amp; improvements to backing project PM</span>
              </label>
            </div>
          )}

          {(draft.agent_kind === "human_trier" || draft.agent_kind === "artifact_producer") && (
            <div className="ctx-form-grid">
              <label className="ctx-field">
                <span>Starting App URL (optional)</span>
                <input
                  type="text"
                  value={draft.target_url}
                  onChange={(e) => setDraft((d) => ({ ...d, target_url: e.target.value }))}
                  placeholder="http://127.0.0.1:8080/"
                />
              </label>
              <label className="ctx-field">
                <span>App Launch Command (auto-started if localhost isn't up yet)</span>
                <input
                  type="text"
                  value={draft.launch_hint}
                  onChange={(e) => setDraft((d) => ({ ...d, launch_hint: e.target.value }))}
                  placeholder="./scripts/serve-dist.py --host 127.0.0.1 --port 8080"
                />
              </label>
            </div>
          )}

          {draft.agent_kind === "specialist" && (
            <div className="ctx-field" style={{ marginBottom: 8 }}>
              <span>Allowed Read-Only Tools</span>
              <div className="ctx-chip-wrap">
                {SPECIALIST_TOOLS.map((tool) => {
                  const active = draft.allowed_tools.includes(tool);
                  return (
                    <button
                      key={tool}
                      type="button"
                      className={`ctx-chip-btn ${active ? "active" : ""}`}
                      onClick={() =>
                        setDraft((d) => ({
                          ...d,
                          allowed_tools: active
                            ? d.allowed_tools.filter((t) => t !== tool)
                            : [...d.allowed_tools, tool],
                        }))
                      }
                    >
                      {tool}
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          <label className="ctx-field">
            <span>Short Description</span>
            <input
              type="text"
              value={draft.description}
              onChange={(e) => setDraft((d) => ({ ...d, description: e.target.value }))}
              placeholder="One-line summary shown to you and to Project Managers"
            />
          </label>

          <label className="ctx-field">
            <span>PM Context (optional — dynamically injected into Project Managers so they know when &amp; how to use this agent)</span>
            <textarea
              rows={2}
              value={draft.pm_context}
              onChange={(e) => setDraft((d) => ({ ...d, pm_context: e.target.value }))}
              placeholder="e.g. Use via invoke_agent when the user asks for a demo video or live UI QA; pass target_url and work_id; never delegate creative recording to System Ops."
            />
          </label>

          <label className="ctx-field">
            <span>
              {draft.agent_kind === "human_trier"
                ? "User Persona & Testing Mindset Instructions"
                : draft.agent_kind === "artifact_producer"
                  ? "Artifact Producer Direction & Quality Standards"
                  : "Specialist Job Instructions"}
            </span>
            <textarea
              rows={4}
              value={draft.job_instructions}
              onChange={(e) => setDraft((d) => ({ ...d, job_instructions: e.target.value }))}
              placeholder={
                draft.agent_kind === "human_trier"
                  ? "Describe how this user uses the app, what confuses or delights them, and what issues to look for…"
                  : "Describe this specialist's focused read-only job and reporting rules…"
              }
              required
            />
          </label>

          <div style={{ display: "flex", gap: 8, marginTop: 10 }}>
            <button type="submit" className="btn primary" disabled={saving}>
              {saving ? "Saving…" : editingId ? "Save Changes" : "Save Hand-Tailored Agent"}
            </button>
            <button
              type="button"
              className="btn"
              onClick={() => closeEditor(true)}
            >
              Cancel
            </button>
          </div>
        </form>
      )}

      {/* Section 0: Built-In Shared Agent Hall Defaults */}
      {builtinProfiles.length > 0 && (
        <section className="agent-hall-section">
          <div className="agent-hall-section-head">
            <h4 className="agent-hall-section-title builtin">
              Built-In Defaults ({builtinProfiles.length})
            </h4>
            <span className="agent-hall-section-sub">
              Seeded automatically for all projects — edit or pause anytime; protected from silent PM overwrites.
            </span>
          </div>
          {builtinProfiles.map(renderAgentCard)}
        </section>
      )}

      {/* Section 1: Hand-Tailored by You (Operator-authored) */}
      <section className="agent-hall-section">
        <div className="agent-hall-section-head">
          <h4 className="agent-hall-section-title operator">
            Hand-Tailored by You ({loaded ? operatorProfiles.length : "–"})
          </h4>
          <span className="agent-hall-section-sub">
            Protected from silent PM overwrites — PMs can invoke or schedule them read-only.
          </span>
        </div>
        {operatorProfiles.length === 0 ? (
          <div className="ctx-card wb-muted" style={{ fontSize: 12.5 }}>
            {loaded ? (
              <>
                No hand-tailored agents yet. Use a quick template above or click{" "}
                <strong>+ New Hand-Tailored Agent</strong> to create a Human Trier user persona or
                custom specialist.
              </>
            ) : (
              pendingText
            )}
          </div>
        ) : (
          operatorProfiles.map(renderAgentCard)
        )}
      </section>

      {/* Section 2: PM-Created from Context */}
      <section className="agent-hall-section">
        <div className="agent-hall-section-head">
          <h4 className="agent-hall-section-title pm">
            PM-Created from Project Context ({loaded ? pmProfiles.length : "–"})
          </h4>
          <span className="agent-hall-section-sub">
            Dynamically authored by Project Manager LLMs via <code className="agent-hall-inline-code">manage_agent_profile</code>.
          </span>
        </div>
        {pmProfiles.length === 0 ? (
          <div className="ctx-card wb-muted" style={{ fontSize: 12.5 }}>
            {loaded
              ? "No PM-created agents yet. Project Managers automatically create scoped specialists here when ongoing web research, monitoring, or QA passes are needed."
              : pendingText}
          </div>
        ) : (
          pmProfiles.map(renderAgentCard)
        )}
      </section>
    </div>
  );
};
