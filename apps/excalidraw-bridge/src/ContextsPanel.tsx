import React, { useCallback, useEffect, useMemo, useState } from "react";
import { bridgeApi } from "./client";
import type {
  AgentProfileSnapshot,
  AvailableSkillInfo,
  BuiltinProcessContextSpec,
  ComposableContext,
  ComposedContextsPreviewResponse,
  ContextKind,
  ContextPolicy,
  ContextResponsibility,
  ContextScope,
  ContextTarget,
  ProjectAgentTuning,
  ProjectProductSpecDto,
  ProjectSnapshot,
} from "./types";

interface ContextsPanelProps {
  connected: boolean;
  projects: ProjectSnapshot[];
  refreshVersion: number;
  highlightedContextId?: string | null;
  onFocusContextOnMap?: (contextId: string) => void;
  onToast: (message: string) => void;
  onProjectsUpdated?: () => void;
}

const TARGET_OPTIONS: { value: ContextTarget; label: string; hint: string }[] = [
  { value: "auto", label: "Auto (Responsible)", hint: "Route by domain responsibility" },
  { value: "project_manager", label: "Project Manager", hint: "Orchestrator, worktrees & escalations" },
  { value: "builders", label: "All Builders", hint: "Codex, Claude, Pi, Agy & Master via stack-contract.md" },
  { value: "codex", label: "Codex", hint: "Codex builder only" },
  { value: "claude", label: "Claude", hint: "Claude Code builder only" },
  { value: "pi", label: "Pi", hint: "Pi builder only" },
  { value: "agy", label: "Agy", hint: "Antigravity CLI builder only" },
  {
    value: "master_driver",
    label: "Master Driver",
    hint: "Master harness driving a subordinate harness (model playbooks)",
  },
  { value: "specialists", label: "Specialists", hint: "Read-only auditor/verifier agents" },
  {
    value: "human_trier",
    label: "Human Trier",
    hint: "Black-box exploratory QA tester (per-project QA guides)",
  },
  {
    value: "artifact_producer",
    label: "Artifact Producer",
    hint: "Repo-backed Videographer & media producers (per-project recording/brand guides)",
  },
  { value: "system_ops", label: "System Ops", hint: "Cluster & host ops agent" },
  {
    value: "inbox_steward",
    label: "Inbox Steward",
    hint: "Event-driven Execution Inbox curator (Inbox Laws)",
  },
];

const RESPONSIBILITY_OPTIONS: { value: ContextResponsibility; label: string }[] = [
  { value: "general", label: "General (Auto-Infer)" },
  { value: "delivery_and_git", label: "Delivery & Git (PM + Builders)" },
  { value: "safety_and_uncertainty", label: "Safety & Uncertainty (PM + Builders + Hall)" },
  { value: "architecture_and_code", label: "Architecture & Code (Builders + Specialists)" },
  { value: "verification_and_review", label: "Verification & Review (PM + Builders + Trier)" },
  { value: "artifact_production", label: "Artifact Production / Recording (Videographer)" },
  { value: "ops_and_cluster", label: "Ops & Cluster (System Ops + PM)" },
  { value: "harness_driving", label: "Harness Driving (Master → Subordinate)" },
  { value: "inbox_triage", label: "Inbox Triage (Inbox Steward)" },
];

const BLANK_DRAFT: ComposableContext = {
  id: "",
  name: "",
  short_label: "",
  description: "",
  kind: "law",
  responsibility: "delivery_and_git",
  scope: "global",
  targets: ["auto"],
  target_models: [],
  target_profiles: [],
  priority: 65,
  directive: "",
  skills: [],
  bound_projects: [],
  excluded_projects: [],
  enabled: true,
};

function kindBadgeClass(kind: ContextKind): string {
  if (kind === "guardrail") return "ctx-kind-badge guardrail";
  if (kind === "guidance") return "ctx-kind-badge guidance";
  if (kind === "capability") return "ctx-kind-badge capability";
  return "ctx-kind-badge law";
}

function kindLabel(kind: ContextKind): string {
  if (kind === "guardrail") return "GUARDRAIL";
  if (kind === "guidance") return "GUIDANCE";
  if (kind === "capability") return "CAPABILITY";
  return "LAW";
}

export const ContextsPanel: React.FC<ContextsPanelProps> = ({
  connected,
  projects,
  refreshVersion,
  highlightedContextId = null,
  onFocusContextOnMap,
  onToast,
  onProjectsUpdated,
}) => {
  const [contexts, setContexts] = useState<ComposableContext[]>([]);
  const [builtins, setBuiltins] = useState<BuiltinProcessContextSpec[]>([]);
  const [templates, setTemplates] = useState<ComposableContext[]>([]);
  const [drivingPlaybooks, setDrivingPlaybooks] = useState<ComposableContext[]>([]);
  const [availableSkills, setAvailableSkills] = useState<AvailableSkillInfo[]>([]);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Composer editor state
  const [editorOpen, setEditorOpen] = useState(false);
  const [editingExistingId, setEditingExistingId] = useState<string | null>(null);
  const [draft, setDraft] = useState<ComposableContext>(BLANK_DRAFT);
  const [customSkillInput, setCustomSkillInput] = useState("");
  const [customModelPattern, setCustomModelPattern] = useState("");

  // Per-project context, runtime launch defaults & strictly isolated Hall agent tuning state
  const [selectedProjectId, setSelectedProjectId] = useState<string>("");
  const [projPolicy, setProjPolicy] = useState<ContextPolicy>("strict");
  const [projAttached, setProjAttached] = useState<string[]>([]);
  const [projDisabled, setProjDisabled] = useState<string[]>([]);
  const [projSkills, setProjSkills] = useState<string[]>([]);
  const [projCustomSkill, setProjCustomSkill] = useState("");
  const [projPreviewUrl, setProjPreviewUrl] = useState("");
  const [projLaunchHint, setProjLaunchHint] = useState("");
  const [projAgentTunings, setProjAgentTunings] = useState<Record<string, ProjectAgentTuning>>({});
  const [selectedTuningProfileId, setSelectedTuningProfileId] = useState<string>("human-trier");
  const [hallProfiles, setHallProfiles] = useState<AgentProfileSnapshot[]>([]);
  const [savingProjCfg, setSavingProjCfg] = useState(false);

  // Per-project filesystem-first Product Spec (`docs/PRODUCT_SPEC.md`) state
  const [productSpec, setProductSpec] = useState<ProjectProductSpecDto | null>(null);
  const [productSpecDraft, setProductSpecDraft] = useState<string>("");
  const [productSpecStarter, setProductSpecStarter] = useState<string>("");
  const [loadingProductSpec, setLoadingProductSpec] = useState(false);
  const [savingProductSpec, setSavingProductSpec] = useState(false);

  // Effective prompt preview state
  const [previewProjectId, setPreviewProjectId] = useState<string>("");
  const [previewTarget, setPreviewTarget] = useState<string>("builders");
  const [previewHarness, setPreviewHarness] = useState<string>("codex");
  const [previewModel, setPreviewModel] = useState<string>("gpt-6.3-astra");
  const [previewProfileId, setPreviewProfileId] = useState<string>("");
  const [preview, setPreview] = useState<ComposedContextsPreviewResponse | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);

  // Keep selected project synced when projects arrive
  useEffect(() => {
    if (!selectedProjectId && projects.length > 0) {
      const firstId = projects[0].project.id;
      setSelectedProjectId(firstId);
      setPreviewProjectId((prev) => prev || firstId);
    }
  }, [projects, selectedProjectId]);

  const selectedProjectSnap = useMemo(
    () => projects.find((p) => p.project.id === selectedProjectId) ?? null,
    [projects, selectedProjectId]
  );

  const loadProductSpec = useCallback(
    async (pid: string) => {
      if (!connected || !pid) return;
      setLoadingProductSpec(true);
      try {
        const res = await bridgeApi.getProjectProductSpec(pid);
        setProductSpec(res.spec);
        setProductSpecDraft(res.spec.exists ? res.spec.content : "");
        setProductSpecStarter(res.starter_template ?? "");
      } catch (err) {
        onToast(
          `Failed to load Product Spec: ${err instanceof Error ? err.message : String(err)}`
        );
      } finally {
        setLoadingProductSpec(false);
      }
    },
    [connected, onToast]
  );

  useEffect(() => {
    if (selectedProjectId && connected) {
      void loadProductSpec(selectedProjectId);
    }
  }, [selectedProjectId, connected, refreshVersion, loadProductSpec]);

  const handleSaveProductSpec = async () => {
    if (!selectedProjectId || !productSpecDraft.trim()) return;
    setSavingProductSpec(true);
    try {
      const res = await bridgeApi.updateProjectProductSpec(
        selectedProjectId,
        productSpecDraft
      );
      setProductSpec(res.spec);
      setProductSpecDraft(res.spec.content);
      const loc =
        res.spec.source_kind === "repo_file"
          ? res.spec.relative_path ?? "docs/PRODUCT_SPEC.md"
          : "KB:product-spec";
      onToast(`Saved Product Spec for ${selectedProjectId} (${loc}) and synced active builders.`);
      onProjectsUpdated?.();
    } catch (err) {
      onToast(
        `Failed to save Product Spec: ${err instanceof Error ? err.message : String(err)}`
      );
    } finally {
      setSavingProductSpec(false);
    }
  };

  // Hydrate per-project editor fields from selected project snapshot
  useEffect(() => {
    if (!selectedProjectSnap) return;
    const props = selectedProjectSnap.project.properties;
    const rawPolicy = String(props?.default_context_policy ?? "strict");
    setProjPolicy(
      rawPolicy === "project_only" || rawPolicy === "host_default" ? rawPolicy : "strict"
    );
    setProjAttached([...(props?.attached_contexts ?? [])]);
    setProjDisabled([...(props?.disabled_contexts ?? [])]);
    setProjSkills([...(props?.default_skills ?? [])]);
    setProjPreviewUrl(props?.preview_url ?? "");
    setProjLaunchHint(props?.launch_hint ?? "");
    setProjAgentTunings({ ...(props?.agent_tunings ?? {}) });
  }, [selectedProjectSnap]);

  const loadAll = useCallback(async () => {
    if (!connected) return;
    setLoading(true);
    setError(null);
    try {
      const [ctxRes, skillsRes, agentsRes] = await Promise.all([
        bridgeApi.listProcessContexts(),
        bridgeApi.listAvailableSkills(selectedProjectId || null).catch(() => ({
          ok: true,
          skills: [] as AvailableSkillInfo[],
        })),
        bridgeApi.listProjectAgents("*").catch(() => ({
          ok: true,
          profiles: [] as AgentProfileSnapshot[],
        })),
      ]);
      setContexts(ctxRes.contexts ?? []);
      setBuiltins(ctxRes.process_contexts ?? []);
      setTemplates(ctxRes.templates ?? []);
      setDrivingPlaybooks(ctxRes.driving_playbooks ?? []);
      setAvailableSkills(skillsRes.skills ?? []);
      const fetchedProfiles = agentsRes.profiles ?? [];
      setHallProfiles(fetchedProfiles);
      if (
        fetchedProfiles.length > 0 &&
        !fetchedProfiles.some((p) => p.id === selectedTuningProfileId)
      ) {
        setSelectedTuningProfileId(fetchedProfiles[0].id);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [connected, selectedProjectId, selectedTuningProfileId]);

  useEffect(() => {
    void loadAll();
  }, [loadAll, refreshVersion]);

  const previewRoleProfiles = useMemo(() => {
    const wantKind =
      previewTarget === "human_trier"
        ? "human_trier"
        : previewTarget === "artifact_producer"
          ? "artifact_producer"
          : previewTarget === "specialists"
            ? "specialist"
            : null;
    if (!wantKind) return [];
    return hallProfiles.filter((p) => (p.agent_kind || "specialist") === wantKind);
  }, [hallProfiles, previewTarget]);

  const handlePreviewTargetChange = (nextTarget: string) => {
    setPreviewTarget(nextTarget);
    const wantKind =
      nextTarget === "human_trier"
        ? "human_trier"
        : nextTarget === "artifact_producer"
          ? "artifact_producer"
          : nextTarget === "specialists"
            ? "specialist"
            : null;
    if (!wantKind) {
      setPreviewProfileId("");
      return;
    }
    const matching = hallProfiles.filter((p) => (p.agent_kind || "specialist") === wantKind);
    if (matching.length === 1) {
      setPreviewProfileId(matching[0].id);
    } else if (!matching.some((p) => p.id === previewProfileId)) {
      setPreviewProfileId("");
    }
  };

  const loadPreview = useCallback(async () => {
    if (!connected) return;
    setPreviewLoading(true);
    try {
      const isHallRole =
        previewTarget === "human_trier" ||
        previewTarget === "artifact_producer" ||
        previewTarget === "specialists";
      const res = await bridgeApi.previewComposedContexts({
        project_id: previewProjectId || null,
        target: previewTarget,
        harness:
          previewTarget === "builders" || previewTarget === "master_driver"
            ? previewHarness
            : null,
        model: previewTarget === "master_driver" ? previewModel.trim() || null : null,
        profile_id: isHallRole && previewProfileId.trim() ? previewProfileId.trim() : null,
      });
      setPreview(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setPreviewLoading(false);
    }
  }, [connected, previewProjectId, previewTarget, previewHarness, previewModel, previewProfileId]);

  useEffect(() => {
    void loadPreview();
  }, [loadPreview, contexts, refreshVersion]);

  const existingIds = useMemo(() => new Set(contexts.map((c) => c.id)), [contexts]);

  const openNewEditor = () => {
    setEditingExistingId(null);
    setDraft({ ...BLANK_DRAFT, target_models: [] });
    setCustomSkillInput("");
    setCustomModelPattern("");
    setEditorOpen(true);
  };

  const openNewPlaybookEditor = () => {
    setEditingExistingId(null);
    setDraft({
      ...BLANK_DRAFT,
      kind: "guidance",
      responsibility: "harness_driving",
      scope: "global",
      targets: ["master_driver"],
      target_models: [],
      priority: 75,
    });
    setCustomSkillInput("");
    setCustomModelPattern("");
    setEditorOpen(true);
  };

  const openEditEditor = (ctx: ComposableContext) => {
    setEditingExistingId(ctx.id);
    setDraft({
      ...ctx,
      targets: ctx.targets.length > 0 ? [...ctx.targets] : ["auto"],
      target_models: [...(ctx.target_models ?? [])],
      target_profiles: [...(ctx.target_profiles ?? [])],
      skills: [...(ctx.skills ?? [])],
      bound_projects: [...(ctx.bound_projects ?? [])],
      excluded_projects: [...(ctx.excluded_projects ?? [])],
    });
    setCustomSkillInput("");
    setCustomModelPattern("");
    setEditorOpen(true);
  };

  const openTemplateInEditor = (tpl: ComposableContext) => {
    setEditingExistingId(existingIds.has(tpl.id) ? tpl.id : null);
    setDraft({
      ...tpl,
      targets: tpl.targets.length > 0 ? [...tpl.targets] : ["auto"],
      target_models: [...(tpl.target_models ?? [])],
      target_profiles: [...(tpl.target_profiles ?? [])],
      skills: [...(tpl.skills ?? [])],
      bound_projects: [...(tpl.bound_projects ?? [])],
      excluded_projects: [...(tpl.excluded_projects ?? [])],
    });
    setCustomSkillInput("");
    setCustomModelPattern("");
    setEditorOpen(true);
  };

  const openPlaybookInEditor = (pb: ComposableContext) => {
    const override = contexts.find((c) => c.id === pb.id) ?? null;
    const effective = override ?? pb;
    setEditingExistingId(pb.id);
    setDraft({
      ...effective,
      builtin: false,
      targets: effective.targets.length > 0 ? [...effective.targets] : ["master_driver"],
      target_models: [...(effective.target_models ?? [])],
      skills: [...(effective.skills ?? [])],
      bound_projects: [...(effective.bound_projects ?? [])],
      excluded_projects: [...(effective.excluded_projects ?? [])],
    });
    setCustomSkillInput("");
    setCustomModelPattern("");
    setEditorOpen(true);
  };

  const handleToggleBuiltinPlaybook = async (pb: ComposableContext) => {
    if (!connected) return;
    const override = contexts.find((c) => c.id === pb.id) ?? null;
    const effective = override ?? pb;
    const nextEnabled = !effective.enabled;
    setSaving(true);
    setError(null);
    try {
      await bridgeApi.upsertComposableContext({
        ...effective,
        builtin: false,
        enabled: nextEnabled,
      });
      onToast(`${pb.name}: ${nextEnabled ? "enabled" : "disabled"}`);
      await loadAll();
      await loadPreview();
      onProjectsUpdated?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleResetBuiltinPlaybook = async (pb: ComposableContext) => {
    if (!connected) return;
    setSaving(true);
    setError(null);
    try {
      await bridgeApi.deleteComposableContext(pb.id);
      onToast(`Reset "${pb.name}" to built-in default`);
      await loadAll();
      await loadPreview();
      onProjectsUpdated?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleQuickAddTemplate = async (tpl: ComposableContext) => {
    if (!connected) return;
    setSaving(true);
    setError(null);
    try {
      await bridgeApi.upsertComposableContext(tpl);
      onToast(`Added context "${tpl.name}"`);
      await loadAll();
      await loadPreview();
      onProjectsUpdated?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleSaveDraft = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!connected) return;
    if (!draft.name.trim() || !draft.directive.trim()) {
      setError("Name and system prompt directive are both required.");
      return;
    }
    setSaving(true);
    setError(null);
    try {
      const saved = await bridgeApi.upsertComposableContext({
        ...draft,
        id: draft.id.trim(),
        name: draft.name.trim(),
        description: draft.description.trim(),
        directive: draft.directive.trim(),
      });
      onToast(`Saved context "${saved.context.name}" (${saved.context.id})`);
      setEditorOpen(false);
      setEditingExistingId(null);
      await loadAll();
      await loadPreview();
      onProjectsUpdated?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggleContext = async (ctx: ComposableContext) => {
    if (!connected) return;
    setSaving(true);
    setError(null);
    try {
      await bridgeApi.upsertComposableContext({
        ...ctx,
        enabled: !ctx.enabled,
      });
      onToast(`${ctx.name}: ${!ctx.enabled ? "enabled" : "paused"}`);
      await loadAll();
      await loadPreview();
      onProjectsUpdated?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleDeleteContext = async (ctx: ComposableContext) => {
    if (!connected) return;
    setSaving(true);
    setError(null);
    try {
      await bridgeApi.deleteComposableContext(ctx.id);
      onToast(`Deleted context "${ctx.name}"`);
      if (editingExistingId === ctx.id) {
        setEditorOpen(false);
        setEditingExistingId(null);
      }
      await loadAll();
      await loadPreview();
      onProjectsUpdated?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const toggleDraftTarget = (target: ContextTarget) => {
    setDraft((prev) => {
      const has = prev.targets.includes(target);
      let next: ContextTarget[];
      if (target === "auto") {
        next = has ? ["project_manager", "builders"] : ["auto"];
      } else {
        const withoutAuto = prev.targets.filter((t) => t !== "auto");
        next = has
          ? withoutAuto.filter((t) => t !== target)
          : [...withoutAuto, target];
        if (next.length === 0) next = ["auto"];
      }
      return { ...prev, targets: next };
    });
  };

  const addDraftSkill = (skillName: string) => {
    const clean = skillName.trim();
    if (!clean) return;
    setDraft((prev) =>
      prev.skills.some((s) => s.toLowerCase() === clean.toLowerCase())
        ? prev
        : { ...prev, skills: [...prev.skills, clean] }
    );
  };

  const removeDraftSkill = (skillName: string) => {
    setDraft((prev) => ({
      ...prev,
      skills: prev.skills.filter((s) => s !== skillName),
    }));
  };

  const addDraftModelPattern = (pattern: string) => {
    const clean = pattern.trim();
    if (!clean) return;
    setDraft((prev) => {
      const curr = prev.target_models ?? [];
      if (curr.some((m) => m.toLowerCase() === clean.toLowerCase())) return prev;
      return { ...prev, target_models: [...curr, clean] };
    });
  };

  const removeDraftModelPattern = (pattern: string) => {
    setDraft((prev) => ({
      ...prev,
      target_models: (prev.target_models ?? []).filter((m) => m !== pattern),
    }));
  };

  const toggleDraftProject = (field: "bound_projects" | "excluded_projects", pid: string) => {
    setDraft((prev) => {
      const list = prev[field];
      const next = list.includes(pid) ? list.filter((p) => p !== pid) : [...list, pid];
      return { ...prev, [field]: next };
    });
  };

  const toggleDraftTargetProfile = (profileId: string) => {
    setDraft((prev) => {
      const curr = prev.target_profiles ?? [];
      const next = curr.includes(profileId)
        ? curr.filter((p) => p !== profileId)
        : [...curr, profileId];
      return { ...prev, target_profiles: next };
    });
  };

  const activeTuning: ProjectAgentTuning = projAgentTunings[selectedTuningProfileId] ?? {};

  const updateActiveTuning = (patch: Partial<ProjectAgentTuning>) => {
    if (!selectedTuningProfileId) return;
    setProjAgentTunings((prev) => {
      const merged: ProjectAgentTuning = { ...(prev[selectedTuningProfileId] ?? {}), ...patch };
      return { ...prev, [selectedTuningProfileId]: merged };
    });
  };

  const handleSaveProjectConfig = async () => {
    if (!connected || !selectedProjectId) return;
    setSavingProjCfg(true);
    setError(null);
    try {
      await bridgeApi.updateProjectContextConfig({
        project_id: selectedProjectId,
        default_context_policy: projPolicy,
        attached_contexts: projAttached,
        disabled_contexts: projDisabled,
        default_skills: projSkills,
        preview_url: projPreviewUrl.trim(),
        launch_hint: projLaunchHint.trim(),
        agent_tunings: projAgentTunings,
      });
      onToast(`Saved isolated context & agent tuning for ${selectedProjectId}`);
      onProjectsUpdated?.();
      await loadPreview();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingProjCfg(false);
    }
  };

  const addProjectSkill = (skillName: string) => {
    const clean = skillName.trim();
    if (!clean) return;
    setProjSkills((prev) =>
      prev.some((s) => s.toLowerCase() === clean.toLowerCase()) ? prev : [...prev, clean]
    );
  };

  return (
    <div className="contexts-panel">
      {/* 1. Clean Harness Isolation Banner */}
      <div className="card ctx-isolation-card">
        <div className="card-title">
          <span>Anvil-Controlled Prompts &amp; Skills</span>
          <span className="badge ctx-badge-clean">CLEAN HARNESS DEFAULT</span>
        </div>
        <p className="ctx-subtle">
          Builder harnesses (<code>codex</code>, <code>claude</code>, <code>pi</code>,{" "}
          <code>agy</code>, and paired <code>master</code>) launch <strong>clean</strong> by
          default (<code>strict</code>): ambient host <code>AGENTS.md</code>/
          <code>CLAUDE.md</code>, global skills, plugins, hooks &amp; MCPs are suppressed so Anvil
          composes your standing <strong>Laws</strong>, <strong>Guardrails</strong>,{" "}
          <strong>Model Driving Playbooks</strong>, and <strong>Skills</strong> explicitly.
        </p>
        {error && <div className="error-banner">{error}</div>}
      </div>

      {/* 1b. Built-in Model Driving Playbooks (Master -> Subordinate) */}
      <div className="card">
        <div className="card-title">
          <span>Model Driving Playbooks (Master → Subordinate)</span>
          <div className="row" style={{ gap: 6 }}>
            <span className="badge">{drivingPlaybooks.length} built-in defaults</span>
            <button
              type="button"
              className="mini-btn green"
              disabled={!connected}
              onClick={openNewPlaybookEditor}
              title="Author a custom model-driving playbook matched by subordinate model wildcard"
            >
              + New Playbook
            </button>
          </div>
        </div>
        <p className="ctx-subtle">
          When a project runs the native <code>master</code> paired harness (default:{" "}
          <code>agy:gemini-4-neon-high -&gt; codex:gpt-6.3-astra</code>), Anvil automatically
          injects the matching Master protocol and subordinate-model playbooks into the Master
          harness&apos;s <code>stack-contract.md</code>. Customize, disable, or reset any default
          live without restarting.
        </p>
        <div className="ctx-template-grid">
          {drivingPlaybooks.map((pb) => {
            const override = contexts.find((c) => c.id === pb.id) ?? null;
            const effective = override ?? pb;
            const statusLabel = !override
              ? "BUILT-IN DEFAULT"
              : effective.enabled
                ? "CUSTOMIZED"
                : "DISABLED";
            return (
              <div
                key={pb.id}
                className={`ctx-template-item ${effective.enabled ? "" : "ctx-item-disabled"}`}
              >
                <div className="ctx-template-head">
                  <span className={kindBadgeClass(effective.kind)}>
                    {kindLabel(effective.kind)}
                  </span>
                  <strong>{effective.name}</strong>
                  <span className="ctx-prio">p={effective.priority}</span>
                </div>
                <div className="ctx-meta-row" style={{ marginTop: 4 }}>
                  <span
                    className={`ctx-pill ${
                      !override
                        ? "ctx-pill-balanced"
                        : effective.enabled
                          ? "ctx-pill-skill"
                          : ""
                    }`}
                  >
                    {statusLabel}
                  </span>
                  {(effective.target_models ?? []).length > 0 ? (
                    (effective.target_models ?? []).map((pat) => (
                      <span key={pat} className="ctx-pill">
                        model:{pat}
                      </span>
                    ))
                  ) : (
                    <span className="ctx-pill">all subordinate models</span>
                  )}
                </div>
                <div className="ctx-template-desc">{effective.description}</div>
                <div className="ctx-template-actions">
                  <button
                    type="button"
                    className="mini-btn"
                    disabled={!connected}
                    onClick={() => openPlaybookInEditor(pb)}
                  >
                    {override ? "Edit Override" : "Customize…"}
                  </button>
                  <button
                    type="button"
                    className={`mini-btn ${effective.enabled ? "green" : ""}`}
                    disabled={!connected || saving}
                    onClick={() => void handleToggleBuiltinPlaybook(pb)}
                  >
                    {effective.enabled ? "ON" : "OFF"}
                  </button>
                  {override && (
                    <button
                      type="button"
                      className="mini-btn"
                      disabled={!connected || saving}
                      onClick={() => void handleResetBuiltinPlaybook(pb)}
                      title="Delete your override and restore Anvil's built-in playbook"
                    >
                      Reset Default
                    </button>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      </div>

      {/* 2. Starter Templates Strip */}
      <div className="card">
        <div className="card-title">
          <span>Starter Templates (One-Click Editable)</span>
          <span className="badge">{templates.length} templates</span>
        </div>
        <p className="ctx-subtle">
          Clean by default — nothing is silently enabled until you add it. Pair a{" "}
          <strong>Law</strong> (e.g. <code>direct-to-master</code>) with a{" "}
          <strong>Guardrail</strong> (<code>pause-when-unsure</code>) to balance decisive shipping
          with safety stops.
        </p>
        <div className="ctx-template-grid">
          {templates.map((tpl) => {
            const added = existingIds.has(tpl.id);
            return (
              <div key={tpl.id} className="ctx-template-item">
                <div className="ctx-template-head">
                  <span className={kindBadgeClass(tpl.kind)}>{kindLabel(tpl.kind)}</span>
                  <strong>{tpl.name}</strong>
                  <span className="ctx-prio">p={tpl.priority}</span>
                </div>
                <div className="ctx-template-desc">{tpl.description}</div>
                <div className="ctx-template-actions">
                  <button
                    type="button"
                    className={`mini-btn ${added ? "" : "green"}`}
                    disabled={!connected || saving}
                    onClick={() => void handleQuickAddTemplate(tpl)}
                    title={added ? "Reset/overwrite with template defaults" : "Add this template to your library now"}
                  >
                    {added ? "Re-apply" : "+ Add Now"}
                  </button>
                  <button
                    type="button"
                    className="mini-btn"
                    disabled={!connected}
                    onClick={() => openTemplateInEditor(tpl)}
                  >
                    Customize…
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      </div>

      {/* 3. Composable Contexts Library */}
      <div className="card">
        <div className="card-title">
          <span>Your Composable Contexts ({contexts.length})</span>
          <div className="row" style={{ gap: 6 }}>
            <button
              type="button"
              className="mini-btn"
              disabled={!connected || loading}
              onClick={() => void loadAll()}
            >
              {loading ? "…" : "↻"}
            </button>
            <button
              type="button"
              className="pill-btn"
              disabled={!connected}
              onClick={openNewEditor}
            >
              + New Context
            </button>
          </div>
        </div>

        {contexts.length === 0 ? (
          <div className="ctx-empty">
            No named contexts defined yet. Click <strong>+ Add Now</strong> on a starter template
            above or click <strong>+ New Context</strong> to author your own standing Law,
            Guardrail, or Skill bundle.
          </div>
        ) : (
          <div className="ctx-list">
            {contexts.map((ctx) => (
              <div
                key={ctx.id}
                className={`ctx-item ${ctx.enabled ? "" : "ctx-item-disabled"}`}
              >
                <div className="ctx-item-head">
                  <span className={kindBadgeClass(ctx.kind)}>{kindLabel(ctx.kind)}</span>
                  <strong className="ctx-item-title">{ctx.name}</strong>
                  <code className="ctx-id-code">{ctx.id}</code>
                  <span className="ctx-prio">p={ctx.priority}</span>
                </div>
                <div className="ctx-meta-row">
                  <span className="ctx-pill">scope: {ctx.scope}</span>
                  <span className="ctx-pill">
                    targets: {(ctx.targets ?? ["auto"]).join(", ")}
                  </span>
                  {ctx.responsibility !== "general" && (
                    <span className="ctx-pill">{ctx.responsibility.replace(/_/g, " ")}</span>
                  )}
                  {(ctx.target_models ?? []).map((pat) => (
                    <span key={pat} className="ctx-pill">
                      model:{pat}
                    </span>
                  ))}
                  {(ctx.skills ?? []).map((sk) => (
                    <span key={sk} className="ctx-pill ctx-pill-skill">
                      skill:{sk}
                    </span>
                  ))}
                </div>
                <div className="ctx-directive-snippet">{ctx.directive}</div>
                <div className="ctx-item-actions">
                  <button
                    type="button"
                    className={`mini-btn ${ctx.enabled ? "green" : ""}`}
                    disabled={!connected || saving}
                    onClick={() => void handleToggleContext(ctx)}
                  >
                    {ctx.enabled ? "ON" : "OFF"}
                  </button>
                  {onFocusContextOnMap && (
                    <button
                      type="button"
                      className={`mini-btn ${highlightedContextId === ctx.id ? "active" : ""}`}
                      onClick={() => onFocusContextOnMap(ctx.id)}
                      title="Focus the Laws & Contexts Deck and spotlight every harness line for this context"
                    >
                      {highlightedContextId === ctx.id ? "Lines Highlighted" : "Show Lines"}
                    </button>
                  )}
                  <button
                    type="button"
                    className="mini-btn"
                    disabled={!connected}
                    onClick={() => openEditEditor(ctx)}
                  >
                    Edit
                  </button>
                  <button
                    type="button"
                    className="mini-btn"
                    style={{ color: "#b91c1c" }}
                    disabled={!connected || saving}
                    onClick={() => void handleDeleteContext(ctx)}
                  >
                    Delete
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>

      {/* 4. Context Editor Modal / Inline Card */}
      {editorOpen && (
        <form className="card ctx-editor-card" onSubmit={(e) => void handleSaveDraft(e)}>
          <div className="card-title">
            <span>
              {editingExistingId
                ? `Edit Context: ${editingExistingId}`
                : "Compose New Named Context"}
            </span>
            <button
              type="button"
              className="mini-btn"
              onClick={() => {
                setEditorOpen(false);
                setEditingExistingId(null);
              }}
            >
              Close
            </button>
          </div>

          <div className="ctx-form-grid">
            <label className="ctx-field">
              <span>Name</span>
              <input
                type="text"
                value={draft.name}
                onChange={(e) => setDraft((p) => ({ ...p, name: e.target.value }))}
                placeholder="e.g. Direct-to-Master Delivery"
                required
              />
            </label>
            <label className="ctx-field">
              <span>Slug ID (optional)</span>
              <input
                type="text"
                value={draft.id}
                disabled={editingExistingId !== null}
                onChange={(e) => setDraft((p) => ({ ...p, id: e.target.value }))}
                placeholder="auto-generated from name"
              />
            </label>
          </div>

          <div className="ctx-form-grid-3">
            <label className="ctx-field">
              <span>Kind (Balancing Role)</span>
              <select
                value={draft.kind}
                onChange={(e) => {
                  const nextKind = e.target.value as ContextKind;
                  setDraft((p) => ({
                    ...p,
                    kind: nextKind,
                    priority:
                      editingExistingId === null
                        ? nextKind === "guardrail"
                          ? 95
                          : nextKind === "guidance"
                            ? 35
                            : 65
                        : p.priority,
                  }));
                }}
              >
                <option value="law">Law / Process</option>
                <option value="guardrail">Guardrail / Caution</option>
                <option value="guidance">Guidance / Convention</option>
              </select>
            </label>
            <label className="ctx-field">
              <span>Scope</span>
              <select
                value={draft.scope}
                onChange={(e) =>
                  setDraft((p) => ({ ...p, scope: e.target.value as ContextScope }))
                }
              >
                <option value="global">Global (All Projects)</option>
                <option value="projects">Specific Projects</option>
                <option value="attached_only">Attached Only</option>
              </select>
            </label>
            <label className="ctx-field">
              <span>Priority (0–100)</span>
              <input
                type="number"
                min={0}
                max={100}
                value={draft.priority}
                onChange={(e) =>
                  setDraft((p) => ({
                    ...p,
                    priority: Math.max(0, Math.min(100, Number(e.target.value) || 0)),
                  }))
                }
              />
            </label>
          </div>

          <label className="ctx-field">
            <span>Responsibility Domain (used when Targets = Auto)</span>
            <select
              value={draft.responsibility}
              onChange={(e) =>
                setDraft((p) => ({
                  ...p,
                  responsibility: e.target.value as ContextResponsibility,
                }))
              }
            >
              {RESPONSIBILITY_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
          </label>

          <label className="ctx-field">
            <span>Short Description</span>
            <input
              type="text"
              value={draft.description}
              onChange={(e) => setDraft((p) => ({ ...p, description: e.target.value }))}
              placeholder="1-line summary of when/why this rule applies"
            />
          </label>

          <div className="ctx-field">
            <span>Target Harnesses</span>
            <div className="ctx-chip-wrap">
              {TARGET_OPTIONS.map((opt) => {
                const active = draft.targets.includes(opt.value);
                return (
                  <button
                    key={opt.value}
                    type="button"
                    className={`ctx-chip-btn ${active ? "active" : ""}`}
                    title={opt.hint}
                    onClick={() => toggleDraftTarget(opt.value)}
                  >
                    {opt.label}
                  </button>
                );
              })}
            </div>
          </div>

          {draft.scope === "projects" && projects.length > 0 && (
            <div className="ctx-field">
              <span>Bound Projects</span>
              <div className="ctx-chip-wrap">
                {projects.map(({ project }) => {
                  const active = draft.bound_projects.includes(project.id);
                  return (
                    <button
                      key={project.id}
                      type="button"
                      className={`ctx-chip-btn ${active ? "active" : ""}`}
                      onClick={() => toggleDraftProject("bound_projects", project.id)}
                    >
                      {project.name} ({project.id})
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          {draft.scope === "global" && projects.length > 0 && (
            <div className="ctx-field">
              <span>Exclude Specific Projects (optional)</span>
              <div className="ctx-chip-wrap">
                {projects.map(({ project }) => {
                  const excluded = draft.excluded_projects.includes(project.id);
                  return (
                    <button
                      key={project.id}
                      type="button"
                      className={`ctx-chip-btn ${excluded ? "muted-active" : ""}`}
                      onClick={() => toggleDraftProject("excluded_projects", project.id)}
                    >
                      {excluded ? "✕ " : ""}
                      {project.id}
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          <div className="ctx-field">
            <span>
              Target Model Wildcards (optional — matches subordinate model for Master Driver
              playbooks)
            </span>
            <div className="ctx-chip-wrap">
              {(draft.target_models ?? []).map((pat) => (
                <span key={pat} className="ctx-pill">
                  {pat}
                  <button
                    type="button"
                    className="ctx-chip-x"
                    onClick={() => removeDraftModelPattern(pat)}
                  >
                    ×
                  </button>
                </span>
              ))}
              {(draft.target_models ?? []).length === 0 && (
                <span className="ctx-subtle" style={{ margin: 0 }}>
                  All models (leave empty for universal rules, or add wildcards like{" "}
                  <code>gpt-6.3-astra*</code>).
                </span>
              )}
            </div>
            <div className="ctx-skill-adder">
              <input
                type="text"
                value={customModelPattern}
                onChange={(e) => setCustomModelPattern(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    addDraftModelPattern(customModelPattern);
                    setCustomModelPattern("");
                  }
                }}
                placeholder="e.g. gpt-6.3-astra*, *astra*, claude-opus*"
              />
              <button
                type="button"
                className="mini-btn"
                onClick={() => {
                  addDraftModelPattern(customModelPattern);
                  setCustomModelPattern("");
                }}
              >
                + Pattern
              </button>
              {["gpt-6.3-astra*", "claude-opus*", "gemini-4-neon*"].map((ex) => (
                <button
                  key={ex}
                  type="button"
                  className="mini-btn"
                  onClick={() => addDraftModelPattern(ex)}
                >
                  + {ex}
                </button>
              ))}
            </div>
          </div>

          {hallProfiles.length > 0 && (
            <div className="ctx-field">
              <span>
                Target Shared Agent Hall Profiles (optional — pin strictly to named Hall agents so
                sibling profiles never bleed)
              </span>
              <div className="ctx-chip-wrap">
                {hallProfiles.map((prof) => {
                  const active = (draft.target_profiles ?? []).includes(prof.id);
                  return (
                    <button
                      key={prof.id}
                      type="button"
                      className={`ctx-chip-btn ${active ? "active" : ""}`}
                      onClick={() => toggleDraftTargetProfile(prof.id)}
                    >
                      {active ? "✓ " : ""}
                      {prof.id}
                    </button>
                  );
                })}
                {(draft.target_profiles ?? []).length === 0 && (
                  <span className="ctx-subtle" style={{ margin: 0 }}>
                    All Hall profiles matching selected role targets.
                  </span>
                )}
              </div>
            </div>
          )}

          <div className="ctx-field">
            <span>Bundled Skills (Anvil-Controlled — Never Auto-Loaded Unless Composed)</span>
            <div className="ctx-chip-wrap">
              {draft.skills.map((sk) => (
                <span key={sk} className="ctx-pill ctx-pill-skill">
                  {sk}
                  <button
                    type="button"
                    className="ctx-chip-x"
                    onClick={() => removeDraftSkill(sk)}
                  >
                    ×
                  </button>
                </span>
              ))}
              {draft.skills.length === 0 && (
                <span className="ctx-subtle" style={{ margin: 0 }}>
                  No skills bundled yet.
                </span>
              )}
            </div>
            <div className="ctx-skill-adder">
              {availableSkills.length > 0 && (
                <select
                  value=""
                  onChange={(e) => {
                    if (e.target.value) addDraftSkill(e.target.value);
                  }}
                >
                  <option value="">Pick discovered local skill…</option>
                  {availableSkills.map((sk) => (
                    <option key={sk.path} value={sk.name}>
                      {sk.name} [{sk.source}]
                    </option>
                  ))}
                </select>
              )}
              <input
                type="text"
                value={customSkillInput}
                onChange={(e) => setCustomSkillInput(e.target.value)}
                placeholder="skill slug or path"
              />
              <button
                type="button"
                className="mini-btn"
                onClick={() => {
                  addDraftSkill(customSkillInput);
                  setCustomSkillInput("");
                }}
              >
                + Skill
              </button>
            </div>
          </div>

          <label className="ctx-field">
            <span>Composable System Prompt Directive (Markdown)</span>
            <textarea
              rows={5}
              value={draft.directive}
              onChange={(e) => setDraft((p) => ({ ...p, directive: e.target.value }))}
              placeholder="Write the exact standing law, guardrail, or guidance text to compose into the responsible harness…"
              required
            />
          </label>

          <div className="ctx-form-footer">
            <label style={{ display: "flex", alignItems: "center", gap: 6, fontSize: 11.5 }}>
              <input
                type="checkbox"
                checked={draft.enabled}
                onChange={(e) => setDraft((p) => ({ ...p, enabled: e.target.checked }))}
              />
              Enabled immediately
            </label>
            <div className="row" style={{ gap: 6 }}>
              <button
                type="button"
                className="mini-btn"
                onClick={() => {
                  setEditorOpen(false);
                  setEditingExistingId(null);
                }}
              >
                Cancel
              </button>
              <button type="submit" className="pill-btn" disabled={!connected || saving}>
                {saving ? "Saving…" : "Save Context"}
              </button>
            </div>
          </div>
        </form>
      )}

      {/* 5. Per-Project Isolation Policy, Overrides & Default Skills */}
      {projects.length > 0 && (
        <div className="card">
          <div className="card-title">
            <span>Per-Project Isolation, Overrides &amp; Skills</span>
            <select
              className="ctx-compact-select"
              value={selectedProjectId}
              onChange={(e) => {
                setSelectedProjectId(e.target.value);
                setPreviewProjectId(e.target.value);
              }}
            >
              {projects.map(({ project }) => (
                <option key={project.id} value={project.id}>
                  {project.name} ({project.id})
                </option>
              ))}
            </select>
          </div>

          <label className="ctx-field">
            <span>Builder Harness Prompt/Skill Isolation Policy</span>
            <select
              value={projPolicy}
              onChange={(e) => setProjPolicy(e.target.value as ContextPolicy)}
            >
              <option value="strict">
                strict — Clean Anvil-Managed (blocks host &amp; repo auto-discovery; Anvil owns prompts + skills)
              </option>
              <option value="project_only">
                project_only — Clean CLI + Anvil injects ONLY bound repo root AGENTS.md/CLAUDE.md below Guardrails
              </option>
              <option value="host_default">
                host_default — Inherit raw host CLI configs/skills (escape hatch)
              </option>
            </select>
          </label>

          {contexts.length > 0 && (
            <div className="ctx-field">
              <span>Per-Project Context Overrides</span>
              <div className="ctx-chip-wrap">
                {contexts.map((ctx) => {
                  if (ctx.scope === "global") {
                    const muted = projDisabled.includes(ctx.id);
                    return (
                      <button
                        key={ctx.id}
                        type="button"
                        className={`ctx-chip-btn ${muted ? "muted-active" : "active"}`}
                        title="Click to mute or unmute this global context on this project"
                        onClick={() =>
                          setProjDisabled((prev) =>
                            prev.includes(ctx.id)
                              ? prev.filter((id) => id !== ctx.id)
                              : [...prev, ctx.id]
                          )
                        }
                      >
                        {muted ? `✕ Muted: ${ctx.id}` : `✓ Global: ${ctx.id}`}
                      </button>
                    );
                  }
                  const attached = projAttached.includes(ctx.id);
                  return (
                    <button
                      key={ctx.id}
                      type="button"
                      className={`ctx-chip-btn ${attached ? "active" : ""}`}
                      title="Click to attach or detach this opt-in context on this project"
                      onClick={() =>
                        setProjAttached((prev) =>
                          prev.includes(ctx.id)
                            ? prev.filter((id) => id !== ctx.id)
                            : [...prev, ctx.id]
                        )
                      }
                    >
                      {attached ? `✓ Attached: ${ctx.id}` : `+ Attach: ${ctx.id}`}
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          <div className="ctx-field">
            <span>Project Default Skills (Always Composed Onto Builders)</span>
            <div className="ctx-chip-wrap">
              {projSkills.map((sk) => (
                <span key={sk} className="ctx-pill ctx-pill-skill">
                  {sk}
                  <button
                    type="button"
                    className="ctx-chip-x"
                    onClick={() => setProjSkills((prev) => prev.filter((s) => s !== sk))}
                  >
                    ×
                  </button>
                </span>
              ))}
              {projSkills.length === 0 && (
                <span className="ctx-subtle" style={{ margin: 0 }}>
                  None (only context-bundled or task-specific skills).
                </span>
              )}
            </div>
            <div className="ctx-skill-adder">
              {availableSkills.length > 0 && (
                <select
                  value=""
                  onChange={(e) => {
                    if (e.target.value) addProjectSkill(e.target.value);
                  }}
                >
                  <option value="">Pick discovered skill…</option>
                  {availableSkills.map((sk) => (
                    <option key={sk.path} value={sk.name}>
                      {sk.name} [{sk.source}]
                    </option>
                  ))}
                </select>
              )}
              <input
                type="text"
                value={projCustomSkill}
                onChange={(e) => setProjCustomSkill(e.target.value)}
                placeholder="skill slug or path"
              />
              <button
                type="button"
                className="mini-btn"
                onClick={() => {
                  addProjectSkill(projCustomSkill);
                  setProjCustomSkill("");
                }}
              >
                + Skill
              </button>
            </div>
          </div>

          <div className="ctx-form-grid">
            <label className="ctx-field">
              <span>Project Default Preview URL (shared by Human Trier &amp; Videographer)</span>
              <input
                type="text"
                value={projPreviewUrl}
                onChange={(e) => setProjPreviewUrl(e.target.value)}
                placeholder="e.g. http://127.0.0.1:5173"
              />
            </label>
            <label className="ctx-field">
              <span>Project Default Launch Hint (how to start this app)</span>
              <input
                type="text"
                value={projLaunchHint}
                onChange={(e) => setProjLaunchHint(e.target.value)}
                placeholder="e.g. npm run dev -- --port 5173"
              />
            </label>
          </div>

          <div
            className="ctx-field"
            style={{
              padding: 10,
              borderRadius: 8,
              border: "1px solid rgba(148, 163, 184, 0.25)",
              background: "rgba(15, 23, 42, 0.22)",
            }}
          >
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                gap: 8,
                flexWrap: "wrap",
                marginBottom: 8,
              }}
            >
              <span>
                <strong>Per-Project Shared Agent Hall Tuning</strong>{" "}
                <span className="ctx-subtle" style={{ margin: 0 }}>
                  (Strictly isolated to <code>{selectedProjectId}</code> — never shared with other
                  projects)
                </span>
              </span>
              <select
                value={selectedTuningProfileId}
                onChange={(e) => setSelectedTuningProfileId(e.target.value)}
                style={{ minWidth: 190 }}
              >
                {hallProfiles.length > 0 ? (
                  hallProfiles.map((prof) => {
                    const tuned = projAgentTunings[prof.id];
                    const badge = tuned?.disabled
                      ? " [DISABLED]"
                      : tuned?.instructions || tuned?.target_url || tuned?.model_override
                        ? " [TUNED]"
                        : "";
                    return (
                      <option key={prof.id} value={prof.id}>
                        {prof.name} ({prof.id}){badge}
                      </option>
                    );
                  })
                ) : (
                  <>
                    <option value="human-trier">Human Trier (human-trier)</option>
                    <option value="videographer">Videographer (videographer)</option>
                  </>
                )}
              </select>
            </div>

            <div className="ctx-form-grid">
              <label className="ctx-field">
                <span>Override URL for {selectedTuningProfileId} (optional)</span>
                <input
                  type="text"
                  value={activeTuning.target_url ?? ""}
                  onChange={(e) => updateActiveTuning({ target_url: e.target.value })}
                  placeholder={projPreviewUrl || "inherits project preview URL"}
                />
              </label>
              <label className="ctx-field">
                <span>Override Launch Hint (optional)</span>
                <input
                  type="text"
                  value={activeTuning.launch_hint ?? ""}
                  onChange={(e) => updateActiveTuning({ launch_hint: e.target.value })}
                  placeholder={projLaunchHint || "inherits project launch hint"}
                />
              </label>
            </div>

            <div className="ctx-form-grid">
              <label className="ctx-field">
                <span>Override Model for {selectedTuningProfileId} (optional)</span>
                <input
                  type="text"
                  value={activeTuning.model_override ?? ""}
                  onChange={(e) => updateActiveTuning({ model_override: e.target.value })}
                  placeholder="inherits Hall profile default model"
                />
              </label>
              <label className="ctx-field">
                <span>Override Execution Node (optional)</span>
                <input
                  type="text"
                  value={activeTuning.target_node ?? ""}
                  onChange={(e) => updateActiveTuning({ target_node: e.target.value })}
                  placeholder="e.g. ubuntu-wsl or archlinux"
                />
              </label>
            </div>

            <label className="ctx-field">
              <span>
                Project-Specific Instructions for <code>{selectedTuningProfileId}</code> on{" "}
                <code>{selectedProjectId}</code>
              </span>
              <textarea
                rows={3}
                value={activeTuning.instructions ?? ""}
                onChange={(e) => updateActiveTuning({ instructions: e.target.value })}
                placeholder={
                  selectedTuningProfileId.includes("video")
                    ? "e.g. Capture in 16:9 dark mode, hide debug overlay, focus on globe zoom + search bar (layered on top of hazy-media-suite unified house style)."
                    : "e.g. Sign in with demo@example.com, test desktop + 390px mobile drawer, verify zero console errors."
                }
              />
            </label>

            <label
              style={{
                display: "flex",
                alignItems: "center",
                gap: 6,
                fontSize: 12,
                marginTop: 4,
                cursor: "pointer",
              }}
            >
              <input
                type="checkbox"
                checked={Boolean(activeTuning.disabled)}
                onChange={(e) => updateActiveTuning({ disabled: e.target.checked })}
              />
              Disable <code>{selectedTuningProfileId}</code> on <code>{selectedProjectId}</code>{" "}
              (hides it from this project&apos;s PM without pausing it globally)
            </label>
          </div>

          <div className="ctx-form-footer">
            <span className="ctx-subtle" style={{ margin: 0 }}>
              Saving re-syncs active builder <code>stack-contract.md</code> and project Hall tuning
              immediately.
            </span>
            <button
              type="button"
              className="pill-btn"
              disabled={!connected || savingProjCfg}
              onClick={() => void handleSaveProjectConfig()}
            >
              {savingProjCfg ? "Saving…" : "Save Project Settings"}
            </button>
          </div>

          {/* 5b. Canonical Filesystem-First Product Spec (`docs/PRODUCT_SPEC.md`) */}
          <div
            style={{
              marginTop: "14px",
              paddingTop: "12px",
              borderTop: "1px solid rgba(255,255,255,0.1)",
              display: "flex",
              flexDirection: "column",
              gap: "8px",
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
              <div>
                <strong style={{ fontSize: "13px" }}>
                  Product Spec Anchor (<code>{productSpec?.relative_path ?? "docs/PRODUCT_SPEC.md"}</code>)
                </strong>
                <div className="ctx-subtle" style={{ margin: "2px 0 0" }}>
                  {loadingProductSpec
                    ? "Loading repo Product Spec…"
                    : productSpec?.exists
                      ? `Live source: ${
                          productSpec.source_kind === "repo_file"
                            ? `repo file (${productSpec.absolute_path ?? productSpec.relative_path})`
                            : "KB fallback (will write to docs/PRODUCT_SPEC.md when saved on a local repo)"
                        } · ${productSpec.total_chars.toLocaleString()} chars · auto-injected into PM, Builders, Human Trier & Specialists.`
                      : "No docs/PRODUCT_SPEC.md found yet for this project. Load the starter template or paste your Product Spec to anchor autonomous decisions."}
                </div>
              </div>
              <div style={{ display: "flex", gap: "6px", flexWrap: "wrap" }}>
                {!productSpecDraft.trim() && productSpecStarter && (
                  <button
                    type="button"
                    className="mini-btn"
                    onClick={() => setProductSpecDraft(productSpecStarter)}
                  >
                    Load Starter Template
                  </button>
                )}
                <button
                  type="button"
                  className="mini-btn"
                  disabled={!connected || loadingProductSpec}
                  onClick={() => void loadProductSpec(selectedProjectId)}
                >
                  Reload from Disk
                </button>
              </div>
            </div>

            <textarea
              rows={10}
              value={productSpecDraft}
              onChange={(e) => setProductSpecDraft(e.target.value)}
              placeholder="# Product Spec — Vision, Core Workflows, Invariants, Non-Goals, Agent Autonomy Boundaries, Settled Decisions..."
              style={{
                width: "100%",
                fontFamily: "var(--font-mono, monospace)",
                fontSize: "12px",
                lineHeight: 1.45,
                padding: "10px",
                borderRadius: "8px",
                border: "1px solid rgba(255,255,255,0.14)",
                background: "rgba(15,23,42,0.55)",
                color: "inherit",
              }}
            />

            <div className="ctx-form-footer">
              <span className="ctx-subtle" style={{ margin: 0 }}>
                Writes straight to <code>docs/PRODUCT_SPEC.md</code> in the bound repo (plus KB
                mirror) and immediately refreshes active builders.
              </span>
              <button
                type="button"
                className="pill-btn"
                disabled={!connected || savingProductSpec || !productSpecDraft.trim()}
                onClick={() => void handleSaveProductSpec()}
              >
                {savingProductSpec ? "Saving…" : "Save to docs/PRODUCT_SPEC.md"}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 6. Live Effective Composed Prompt Preview */}
      <div className="card">
        <div className="card-title">
          <span>Effective Composed Prompt Preview</span>
          <button
            type="button"
            className="mini-btn"
            disabled={!connected || previewLoading}
            onClick={() => void loadPreview()}
          >
            {previewLoading ? "…" : "Refresh"}
          </button>
        </div>

        <div className="ctx-preview-controls">
          <select
            value={previewProjectId}
            onChange={(e) => setPreviewProjectId(e.target.value)}
          >
            <option value="">(Global / No Project)</option>
            {projects.map(({ project }) => (
              <option key={project.id} value={project.id}>
                {project.name} ({project.id})
              </option>
            ))}
          </select>
          <select
            value={previewTarget}
            onChange={(e) => handlePreviewTargetChange(e.target.value)}
          >
            <option value="builders">Coding Builders</option>
            <option value="master_driver">Master Driver (Master → Subordinate)</option>
            <option value="project_manager">Project Manager</option>
            <option value="human_trier">Human Trier (Shared Agent Hall)</option>
            <option value="artifact_producer">Artifact Producer / Videographer</option>
            <option value="specialists">Specialists (Shared Agent Hall)</option>
            <option value="system_ops">System Ops</option>
            <option value="inbox_steward">Inbox Steward (Inbox Laws)</option>
          </select>
          {(previewTarget === "human_trier" ||
            previewTarget === "artifact_producer" ||
            previewTarget === "specialists") && (
            <select
              value={previewProfileId}
              onChange={(e) => setPreviewProfileId(e.target.value)}
              title="Filter composed contexts & inspect per-project tuning for one specific Hall profile"
            >
              <option value="">All profiles for role</option>
              {(previewRoleProfiles.length > 0 ? previewRoleProfiles : hallProfiles).map((prof) => (
                <option key={prof.id} value={prof.id}>
                  Profile: {prof.id}
                </option>
              ))}
            </select>
          )}
          {(previewTarget === "builders" || previewTarget === "master_driver") && (
            <select
              value={previewHarness}
              onChange={(e) => setPreviewHarness(e.target.value)}
              title={
                previewTarget === "master_driver"
                  ? "Subordinate harness being driven by Master"
                  : "Builder harness"
              }
            >
              <option value="codex">codex</option>
              <option value="claude">claude</option>
              <option value="pi">pi</option>
              <option value="agy">agy</option>
            </select>
          )}
          {previewTarget === "master_driver" && (
            <>
              <input
                type="text"
                className="ctx-compact-select"
                style={{ minWidth: 165 }}
                value={previewModel}
                onChange={(e) => setPreviewModel(e.target.value)}
                placeholder="Subordinate model (e.g. gpt-6.3-astra)"
                title="Subordinate model used to match Model Driving Playbooks"
              />
              {[
                { label: "GPT-6.3 Astra", harness: "codex", model: "gpt-6.3-astra" },
                { label: "Claude Opus", harness: "claude", model: "claude-opus-5-5" },
                { label: "Gemini 4 Neon", harness: "agy", model: "gemini-4-neon-high" },
              ].map((preset) => (
                <button
                  key={preset.model}
                  type="button"
                  className={`mini-btn ${previewModel === preset.model ? "green" : ""}`}
                  onClick={() => {
                    setPreviewHarness(preset.harness);
                    setPreviewModel(preset.model);
                  }}
                >
                  {preset.label}
                </button>
              ))}
            </>
          )}
        </div>

        {preview && (
          <div className="ctx-preview-body">
            {preview.isolation_summary && (
              <div className="ctx-isolation-line">
                <strong>Isolation ({preview.context_policy}):</strong> {preview.isolation_summary}
              </div>
            )}
            {(preview.project_preview_url || preview.project_launch_hint || preview.agent_tuning) && (
              <div className="ctx-isolation-line">
                <strong>Project Runtime &amp; Hall Tuning:</strong>{" "}
                {preview.agent_tuning?.disabled ? (
                  <span style={{ color: "#f87171" }}>DISABLED on this project</span>
                ) : (
                  <>
                    url=<code>{preview.agent_tuning?.target_url || preview.project_preview_url || "(unset)"}</code>{" "}
                    · launch=
                    <code>{preview.agent_tuning?.launch_hint || preview.project_launch_hint || "(unset)"}</code>
                    {preview.agent_tuning?.instructions && (
                      <div style={{ marginTop: 4, whiteSpace: "pre-wrap" }}>
                        <strong>Scoped Instructions:</strong> {preview.agent_tuning.instructions}
                      </div>
                    )}
                  </>
                )}
              </div>
            )}

            <div className="ctx-meta-row">
              <span className="ctx-pill">
                active: {preview.bundle.active.length}
              </span>
              {preview.bundle.target_model && (
                <span className="ctx-pill">subordinate model: {preview.bundle.target_model}</span>
              )}
              {preview.bundle.has_guardrails && preview.bundle.has_laws && (
                <span className="ctx-pill ctx-pill-balanced">Guardrail ↔ Law Balanced</span>
              )}
              {preview.repo_root_instructions_present && (
                <span className="ctx-pill">+ Repo Root AGENTS.md</span>
              )}
              {preview.bundle.composed_skills.map((sk) => (
                <span
                  key={sk.skill}
                  className="ctx-pill ctx-pill-skill"
                  title={`Sources: ${sk.sources.join(", ")}`}
                >
                  skill:{sk.skill}
                </span>
              ))}
            </div>

            {preview.bundle.active.length > 0 && (
              <div className="ctx-order-list">
                {preview.bundle.active.map((item, idx) => (
                  <div key={item.id} className="ctx-order-row">
                    <span className="ctx-order-num">{idx + 1}.</span>
                    <span className={kindBadgeClass(item.kind)}>{kindLabel(item.kind)}</span>
                    <strong>{item.name}</strong>
                    <span className="ctx-prio">
                      p={item.priority} · {item.activation_source}
                    </span>
                  </div>
                ))}
              </div>
            )}

            {preview.bundle.prompt_markdown ? (
              <pre className="code-block ctx-preview-pre">{preview.bundle.prompt_markdown}</pre>
            ) : (
              <div className="ctx-empty">
                No custom contexts apply to{" "}
                <code>
                  {previewTarget}
                  {previewTarget === "builders"
                    ? `:${previewHarness}`
                    : previewTarget === "master_driver"
                      ? `:${previewHarness}/${previewModel || "*"}`
                      : ""}
                </code>{" "}
                yet — this harness receives only Anvil&apos;s base prompt and active brokered lease.
              </div>
            )}

            {preview.bundle.skipped.length > 0 && (
              <details className="ctx-details">
                <summary>Skipped contexts ({preview.bundle.skipped.length})</summary>
                <div className="ctx-skipped-list">
                  {preview.bundle.skipped.map((sk) => (
                    <div key={sk.id} className="ctx-skipped-row">
                      <code>{sk.id}</code> — <span>{sk.reason}</span>
                    </div>
                  ))}
                </div>
              </details>
            )}
          </div>
        )}
      </div>

      {/* 7. Built-in Runtime Process Contexts (Capabilities) */}
      <details className="card ctx-details-card">
        <summary className="card-title" style={{ cursor: "pointer", marginBottom: 0 }}>
          <span>Built-in Runtime Process Contexts ({builtins.length})</span>
          <span className="badge">specialist capabilities</span>
        </summary>
        <div className="ctx-list" style={{ marginTop: 8 }}>
          {builtins.map((spec) => (
            <div key={spec.id} className="ctx-item">
              <div className="ctx-item-head">
                <span className="ctx-kind-badge capability">{spec.short_label}</span>
                <strong className="ctx-item-title">{spec.name}</strong>
                <code className="ctx-id-code">{spec.id}</code>
              </div>
              <div className="ctx-template-desc">{spec.description}</div>
              <div className="ctx-meta-row">
                <span className="ctx-pill">
                  auto-tools: {spec.auto_tools.length > 0 ? spec.auto_tools.join(", ") : "none"}
                </span>
                {spec.injects_live_context && (
                  <span className="ctx-pill">injects live state</span>
                )}
              </div>
            </div>
          ))}
        </div>
      </details>
    </div>
  );
};
