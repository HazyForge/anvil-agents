import React, { useCallback, useEffect, useMemo, useState } from "react";
import { bridgeApi } from "./client";
import type {
  AgentProfileSnapshot,
  ProjectSnapshot,
  ScheduledTaskSnapshot,
} from "./types";

interface SchedulerPanelProps {
  connected: boolean;
  projects: ProjectSnapshot[];
  initialTasks?: ScheduledTaskSnapshot[];
  refreshVersion: number;
  onFocusSchedulerOnMap?: () => void;
  onToast: (message: string) => void;
  onTasksChanged?: (tasks: ScheduledTaskSnapshot[]) => void;
}

type CadenceUnit = "seconds" | "minutes" | "hours" | "days";

const SYSTEM_OPS_SCOPE = "__system_ops__";

interface ScheduleDraft {
  id: string;
  project_id: string; // "*" for all tracked projects, "__system_ops__" for host/cluster System Ops, or concrete project slug
  excluded_projects: string[];
  title: string;
  prompt: string;
  schedule_kind: "interval" | "one_shot";
  duration_value: number;
  duration_unit: CadenceUnit;
  target_kind:
    | "ping_project"
    | "run_agent"
    | "ask_project_question"
    | "run_system_ops";
  target_agent_id: string;
  target_url: string;
  launch_hint: string;
  target_node: string;
  skip_if_unchanged: boolean;
  enabled: boolean;
  required_harness: string;
  required_model: string;
}

interface SchedulePreset {
  id: string;
  label: string;
  badge: string;
  description: string;
  draft: Omit<ScheduleDraft, "id">;
}

const UNIT_MULTIPLIER: Record<CadenceUnit, number> = {
  seconds: 1,
  minutes: 60,
  hours: 3600,
  days: 86400,
};

const QUICK_INTERVALS: { label: string; value: number; unit: CadenceUnit }[] = [
  { label: "15m", value: 15, unit: "minutes" },
  { label: "1h", value: 1, unit: "hours" },
  { label: "6h", value: 6, unit: "hours" },
  { label: "12h", value: 12, unit: "hours" },
  { label: "24h", value: 24, unit: "hours" },
  { label: "7d", value: 7, unit: "days" },
];

const SCHEDULE_PRESETS: SchedulePreset[] = [
  {
    id: "wsl-host-disk-hygiene",
    label: "WSL / Host Disk Hygiene (Ops Agent)",
    badge: "OPS · 12h",
    description:
      "Runs System Ops every 12h to prune safe regenerable caches & untouched Rust target/ dirs, and asks before touching state snapshots or archives.",
    draft: {
      project_id: SYSTEM_OPS_SCOPE,
      excluded_projects: [],
      title: "WSL safe disk hygiene & cache cleanup",
      prompt:
        "Run a safe host disk-hygiene pass on ubuntu-wsl: record `df -h /` before, prune regenerable caches (`uv cache prune`, `pnpm store prune`, `npm cache clean --force`, `pip cache purge`, stale `/tmp` files older than 24h not held open), and clean stale Rust `target/` directories under `~/CodingFiles/HAZYFORGE` whose `target/` has not been modified in > 24h and has no active `cargo`/`rustc` process targeting that repo (ignore unrelated IDE/agent processes in other repos; never touch `anvil-agents/target` if modified recently or persisted Anvil data). Record `df -h /` after and report exact GiB freed, remaining free space, and the largest non-regenerable directories (`~/.local/state/*`, `_checkout-archive`, `_worktrees`) for operator approval before deleting them.",
      schedule_kind: "interval",
      duration_value: 12,
      duration_unit: "hours",
      target_kind: "run_system_ops",
      target_agent_id: "",
      target_url: "",
      launch_hint: "",
      target_node: "ubuntu-wsl",
      skip_if_unchanged: false,
      enabled: true,
      required_harness: "",
      required_model: "",
    },
  },
  {
    id: "proactive-old-file-cleanup",
    label: "Proactive Old-File Cleanup",
    badge: "ALL * · 24h",
    description:
      "Pings every project daily when idle to remove stale scratch files, orphaned artifacts, and merged worktrees.",
    draft: {
      project_id: "*",
      excluded_projects: [],
      title: "Proactive old-file & repo cleanup",
      prompt:
        "When no builder is busy, inspect the repository for stale scratch/temporary files, orphaned build artifacts, dead debug files, and merged linked worktrees or branches. Clean up obvious low-risk clutter safely, and ask in chat before deleting anything uncertain.",
      schedule_kind: "interval",
      duration_value: 24,
      duration_unit: "hours",
      target_kind: "ping_project",
      target_agent_id: "",
      target_url: "",
      launch_hint: "",
      target_node: "",
      skip_if_unchanged: false,
      enabled: true,
      required_harness: "",
      required_model: "",
    },
  },
  {
    id: "worktree-branch-hygiene",
    label: "Worktree & Branch Hygiene",
    badge: "ALL * · 12h",
    description:
      "Checks active projects every 12h (skipping unchanged projects with 0 LLM calls) to consolidate stale worktrees.",
    draft: {
      project_id: "*",
      excluded_projects: [],
      title: "Worktree & branch consolidation check",
      prompt:
        "Check git status, linked worktrees, and local branches. If no builder is actively working on them, consolidate any finished linked worktrees back onto the primary branch and clean up stale temporary branches.",
      schedule_kind: "interval",
      duration_value: 12,
      duration_unit: "hours",
      target_kind: "ping_project",
      target_agent_id: "",
      target_url: "",
      launch_hint: "",
      target_node: "",
      skip_if_unchanged: true,
      enabled: true,
      required_harness: "",
      required_model: "",
    },
  },
  {
    id: "weekly-repo-health",
    label: "Weekly Hygiene & Debt Sweep",
    badge: "ALL * · 7d",
    description:
      "Weekly fleet-wide check for dead code, outdated docs/notes, and leftover generated assets.",
    draft: {
      project_id: "*",
      excluded_projects: [],
      title: "Weekly repo hygiene & dead-file sweep",
      prompt:
        "Review the repo for obsolete scratch docs, unused helper scripts, stale test fixtures, and dead code accumulated over the past week. Safely tidy clear leftovers and post a short summary in chat.",
      schedule_kind: "interval",
      duration_value: 7,
      duration_unit: "days",
      target_kind: "ping_project",
      target_agent_id: "",
      target_url: "",
      launch_hint: "",
      target_node: "",
      skip_if_unchanged: false,
      enabled: true,
      required_harness: "",
      required_model: "",
    },
  },
];

const BLANK_DRAFT: ScheduleDraft = {
  id: "",
  project_id: "*",
  excluded_projects: [],
  title: "",
  prompt: "",
  schedule_kind: "interval",
  duration_value: 24,
  duration_unit: "hours",
  target_kind: "ping_project",
  target_agent_id: "",
  target_url: "",
  launch_hint: "",
  target_node: "",
  skip_if_unchanged: false,
  enabled: true,
  required_harness: "",
  required_model: "",
};

function decomposeSeconds(totalSecs: number): { value: number; unit: CadenceUnit } {
  const safe = Math.max(1, Math.round(totalSecs));
  if (safe >= 86400 && safe % 86400 === 0) return { value: safe / 86400, unit: "days" };
  if (safe >= 3600 && safe % 3600 === 0) return { value: safe / 3600, unit: "hours" };
  if (safe >= 60 && safe % 60 === 0) return { value: safe / 60, unit: "minutes" };
  return { value: safe, unit: "seconds" };
}

function formatCadenceShort(task: ScheduledTaskSnapshot): string {
  if (task.schedule.kind === "one_shot") {
    return "1× one-shot";
  }
  const { value, unit } = decomposeSeconds(task.schedule.interval_secs);
  const suffix = unit === "days" ? "d" : unit === "hours" ? "h" : unit === "minutes" ? "m" : "s";
  return `↻ every ${value}${suffix}`;
}

function formatNextRun(iso?: string | null): string {
  if (!iso) return "—";
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return iso;
  const diffSec = Math.round((ts - Date.now()) / 1000);
  const localStr = new Date(ts).toLocaleString([], {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
  if (diffSec <= 0) return `due now (${localStr})`;
  if (diffSec < 60) return `in ${diffSec}s (${localStr})`;
  if (diffSec < 3600) return `in ${Math.round(diffSec / 60)}m (${localStr})`;
  if (diffSec < 86400) return `in ${(diffSec / 3600).toFixed(1)}h (${localStr})`;
  return `in ${(diffSec / 86400).toFixed(1)}d (${localStr})`;
}

function draftToTaskPayload(
  draft: ScheduleDraft,
  existing?: ScheduledTaskSnapshot | null
): ScheduledTaskSnapshot {
  const rawSecs = Math.max(
    draft.schedule_kind === "interval" ? 5 : 1,
    Math.round(draft.duration_value * UNIT_MULTIPLIER[draft.duration_unit])
  );
  const now = new Date();
  const nextIso = new Date(now.getTime() + rawSecs * 1000).toISOString();
  const isSystemOps =
    draft.target_kind === "run_system_ops" || draft.project_id === SYSTEM_OPS_SCOPE;
  const effectiveProjectId = isSystemOps ? SYSTEM_OPS_SCOPE : draft.project_id;
  const isGlobal = !isSystemOps && effectiveProjectId === "*";

  return {
    id: draft.id.trim(),
    project_id: effectiveProjectId,
    excluded_projects: isGlobal ? draft.excluded_projects : [],
    title: draft.title.trim(),
    prompt: draft.prompt.trim(),
    schedule:
      draft.schedule_kind === "interval"
        ? {
            kind: "interval",
            interval_secs: rawSecs,
            next_run_at: nextIso,
          }
        : {
            kind: "one_shot",
            run_at: nextIso,
          },
    target:
      isSystemOps
        ? {
            kind: "run_system_ops",
            target_node: draft.target_node.trim() || null,
          }
        : draft.target_kind === "run_agent" && draft.target_agent_id.trim()
        ? {
            kind: "run_agent",
            profile_id: draft.target_agent_id.trim(),
            target_url: draft.target_url.trim() || null,
            launch_hint: draft.launch_hint.trim() || null,
            target_node: draft.target_node.trim() || null,
          }
        : draft.target_kind === "ask_project_question"
        ? { kind: "ask_project_question", question: draft.prompt.trim() || draft.title.trim() }
        : { kind: "ping_project" },
    required_harness: isSystemOps ? null : draft.required_harness.trim() || null,
    required_model: isSystemOps ? null : draft.required_model.trim() || null,
    skills: existing?.skills ?? [],
    access: existing?.access ?? null,
    enabled: draft.enabled,
    skip_if_unchanged:
      !isSystemOps && draft.schedule_kind === "interval" ? draft.skip_if_unchanged : false,
    last_state_fingerprint: existing?.last_state_fingerprint ?? null,
    project_state_fingerprints: existing?.project_state_fingerprints ?? {},
    consecutive_noops: existing?.consecutive_noops ?? 0,
    last_tuned_reason: existing?.last_tuned_reason ?? null,
    last_fired_at: existing?.last_fired_at ?? null,
    fire_count: existing?.fire_count ?? 0,
    created_at: existing?.created_at ?? now.toISOString(),
    updated_at: now.toISOString(),
  };
}

export const SchedulerPanel: React.FC<SchedulerPanelProps> = ({
  connected,
  projects,
  initialTasks,
  refreshVersion,
  onFocusSchedulerOnMap,
  onToast,
  onTasksChanged,
}) => {
  const [tasks, setTasks] = useState<ScheduledTaskSnapshot[]>(initialTasks ?? []);
  const [globalAgents, setGlobalAgents] = useState<AgentProfileSnapshot[]>([]);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [firingId, setFiringId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [editorOpen, setEditorOpen] = useState(false);
  const [editingTask, setEditingTask] = useState<ScheduledTaskSnapshot | null>(null);
  const [draft, setDraft] = useState<ScheduleDraft>(BLANK_DRAFT);

  useEffect(() => {
    if (Array.isArray(initialTasks)) {
      setTasks(initialTasks);
    }
  }, [initialTasks]);

  const loadAll = useCallback(async () => {
    if (!connected) return;
    setLoading(true);
    setError(null);
    try {
      const [schedRes, agentsRes] = await Promise.all([
        bridgeApi.listSchedules(),
        bridgeApi.listProjectAgents("*").catch(() => ({
          ok: true,
          profiles: [] as AgentProfileSnapshot[],
        })),
      ]);
      const nextTasks = schedRes.tasks ?? [];
      setTasks(nextTasks);
      setGlobalAgents(agentsRes.profiles ?? []);
      onTasksChanged?.(nextTasks);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [connected, onTasksChanged]);

  useEffect(() => {
    void loadAll();
  }, [loadAll, refreshVersion]);

  const armedCount = useMemo(() => tasks.filter((t) => t.enabled).length, [tasks]);
  const globalCount = useMemo(() => tasks.filter((t) => t.project_id === "*").length, [tasks]);

  const openNewEditor = (preset?: SchedulePreset) => {
    setEditingTask(null);
    if (preset) {
      setDraft({
        id: "",
        ...preset.draft,
        excluded_projects: [...preset.draft.excluded_projects],
      });
    } else {
      setDraft({ ...BLANK_DRAFT });
    }
    setEditorOpen(true);
  };

  const openEditEditor = (task: ScheduledTaskSnapshot) => {
    const secs =
      task.schedule.kind === "interval"
        ? task.schedule.interval_secs
        : Math.max(
            60,
            Math.round((Date.parse(task.schedule.run_at) - Date.now()) / 1000) || 300
          );
    const { value, unit } = decomposeSeconds(secs);
    setEditingTask(task);
    setDraft({
      id: task.id,
      project_id: task.project_id,
      excluded_projects: [...(task.excluded_projects ?? [])],
      title: task.title,
      prompt: task.prompt,
      schedule_kind: task.schedule.kind,
      duration_value: value,
      duration_unit: unit,
      target_kind: task.target.kind,
      target_agent_id: task.target.kind === "run_agent" ? task.target.profile_id : "",
      target_url: task.target.kind === "run_agent" ? (task.target.target_url ?? "") : "",
      launch_hint: task.target.kind === "run_agent" ? (task.target.launch_hint ?? "") : "",
      target_node:
        task.target.kind === "run_system_ops" || task.target.kind === "run_agent"
          ? (task.target.target_node ?? "")
          : "",
      skip_if_unchanged: Boolean(task.skip_if_unchanged),
      enabled: task.enabled,
      required_harness: task.required_harness ?? "",
      required_model: task.required_model ?? "",
    });
    setEditorOpen(true);
  };

  const handleQuickArmPreset = async (preset: SchedulePreset) => {
    if (!connected) return;
    setSaving(true);
    setError(null);
    try {
      const payload = draftToTaskPayload({ id: "", ...preset.draft });
      const res = await bridgeApi.upsertSchedule(payload);
      const scopeLabel =
        res.task.project_id === SYSTEM_OPS_SCOPE
          ? "System Ops"
          : res.task.project_id === "*"
          ? "All Projects *"
          : res.task.project_id;
      onToast(`Armed "${res.task.title}" (${scopeLabel})`);
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleSaveDraft = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!connected) return;
    if (!draft.title.trim() || !draft.prompt.trim()) {
      setError("Title and prompt are both required.");
      return;
    }
    if (draft.target_kind === "run_agent" && !draft.target_agent_id.trim()) {
      setError("Pick a Shared Read-Only Agent profile or switch target to Ping Project Manager.");
      return;
    }
    setSaving(true);
    setError(null);
    try {
      const payload = draftToTaskPayload(draft, editingTask);
      const res = await bridgeApi.upsertSchedule(payload);
      const scopeLabel =
        res.task.project_id === SYSTEM_OPS_SCOPE
          ? "System Ops"
          : res.task.project_id === "*"
          ? "All Projects *"
          : res.task.project_id;
      onToast(`Saved schedule "${res.task.title}" (${scopeLabel})`);
      setEditorOpen(false);
      setEditingTask(null);
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggleTask = async (task: ScheduledTaskSnapshot) => {
    if (!connected) return;
    setSaving(true);
    setError(null);
    try {
      await bridgeApi.upsertSchedule({
        ...task,
        enabled: !task.enabled,
        updated_at: new Date().toISOString(),
      });
      onToast(`${task.title}: ${!task.enabled ? "armed" : "paused"}`);
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleFireNow = async (task: ScheduledTaskSnapshot) => {
    if (!connected) return;
    setFiringId(task.id);
    setError(null);
    try {
      const res = await bridgeApi.fireSchedule(task.id);
      const targets = res.result?.dispatched_projects?.length
        ? res.result.dispatched_projects.join(", ")
        : task.project_id;
      onToast(`Fired "${task.title}" → ${targets}`);
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setFiringId(null);
    }
  };

  const handleDeleteTask = async (task: ScheduledTaskSnapshot) => {
    if (!connected) return;
    setSaving(true);
    setError(null);
    try {
      await bridgeApi.deleteSchedule(task.id);
      onToast(`Deleted schedule "${task.title}"`);
      if (editingTask?.id === task.id) {
        setEditorOpen(false);
        setEditingTask(null);
      }
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const toggleExcludedProject = (pid: string) => {
    setDraft((prev) => {
      const exists = prev.excluded_projects.includes(pid);
      return {
        ...prev,
        excluded_projects: exists
          ? prev.excluded_projects.filter((p) => p !== pid)
          : [...prev.excluded_projects, pid],
      };
    });
  };

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
      <div className="card">
        <div className="card-title">
          <span>Global Scheduler · Fleet &amp; Project Timers</span>
          <div style={{ display: "flex", gap: 6 }}>
            {onFocusSchedulerOnMap && (
              <button
                type="button"
                className="pill-btn"
                onClick={onFocusSchedulerOnMap}
                title="Pan isometric map to the Global Scheduler station"
              >
                Focus Map
              </button>
            )}
            <button
              type="button"
              className="btn primary"
              disabled={!connected || saving}
              onClick={() => openNewEditor()}
              style={{ padding: "4px 9px", fontSize: 11 }}
            >
              + New Timer
            </button>
          </div>
        </div>
        <div className="ctx-meta-row" style={{ marginBottom: 6 }}>
          <span className="ctx-pill">{armedCount} armed</span>
          <span className="ctx-pill">{globalCount} fleet-wide (*)</span>
          <span className="ctx-pill">{projects.length} tracked projects</span>
        </div>
        <p className="ctx-subtle" style={{ margin: 0 }}>
          Durable SQLite timers that survive restarts. Scope a timer to{" "}
          <strong>All Projects (*)</strong> to ping every active project automatically (including
          future projects and remote peers like <code>archlinux</code>), or target a single project.
          You can also ask in Chat (e.g.{" "}
          <em>&ldquo;ping all my projects every 24h to clean up old files&rdquo;</em>).
        </p>
        {error && (
          <div
            style={{
              marginTop: 8,
              padding: "6px 8px",
              borderRadius: 6,
              background: "#fef2f2",
              border: "1px solid #fecaca",
              color: "#991b1b",
              fontSize: 11,
            }}
          >
            {error}
          </div>
        )}
      </div>

      {/* Create / Edit Composer */}
      {editorOpen && (
        <form className="card ctx-editor-card" onSubmit={handleSaveDraft}>
          <div className="card-title">
            <span>{editingTask ? `Edit Schedule · ${editingTask.id}` : "New Global Scheduler Timer"}</span>
            <button
              type="button"
              className="pill-btn"
              onClick={() => {
                setEditorOpen(false);
                setEditingTask(null);
              }}
            >
              Close
            </button>
          </div>

          <div className="ctx-form-grid">
            <label className="ctx-field">
              <span>Scope (Target Projects)</span>
              <select
                value={draft.project_id}
                disabled={draft.target_kind === "run_system_ops"}
                onChange={(e) => {
                  const next = e.target.value;
                  setDraft((d) => ({
                    ...d,
                    project_id: next,
                    target_kind: next === SYSTEM_OPS_SCOPE ? "run_system_ops" : d.target_kind,
                  }));
                }}
              >
                <option value="*">★ All Tracked Projects (*)</option>
                <option value={SYSTEM_OPS_SCOPE}>⚙ System Ops (Host / Cluster)</option>
                {projects.map((p) => (
                  <option key={p.project.id} value={p.project.id}>
                    {p.project.id} ({p.project.name})
                  </option>
                ))}
              </select>
            </label>

            <label className="ctx-field">
              <span>Wake Target</span>
              <select
                value={draft.target_kind}
                onChange={(e) => {
                  const nextKind = e.target.value as ScheduleDraft["target_kind"];
                  setDraft((d) => ({
                    ...d,
                    target_kind: nextKind,
                    project_id:
                      nextKind === "run_system_ops"
                        ? SYSTEM_OPS_SCOPE
                        : d.project_id === SYSTEM_OPS_SCOPE
                        ? "*"
                        : d.project_id,
                    skip_if_unchanged: nextKind === "run_system_ops" ? false : d.skip_if_unchanged,
                    target_agent_id:
                      nextKind === "run_agent" && !d.target_agent_id && globalAgents[0]
                        ? globalAgents[0].id
                        : d.target_agent_id,
                  }));
                }}
              >
                <option value="ping_project">Ping Project Manager (local &amp; remote builders)</option>
                <option value="run_system_ops">System Ops Agent (host / cluster maintenance)</option>
                <option value="ask_project_question">PM Asking Question (user reply → deterministic PM)</option>
                <option value="run_agent" disabled={globalAgents.length === 0}>
                  Shared Agent Hall (Specialist / Human Trier / Producer){globalAgents.length === 0 ? " (none configured)" : ""}
                </option>
              </select>
            </label>
          </div>

          {draft.target_kind === "run_system_ops" && (
            <label className="ctx-field">
              <span>Target Node (optional: ubuntu-wsl, archlinux, local, all)</span>
              <input
                type="text"
                value={draft.target_node}
                onChange={(e) => setDraft((d) => ({ ...d, target_node: e.target.value }))}
                placeholder="ubuntu-wsl (leave blank for leader/local)"
              />
            </label>
          )}

          {draft.target_kind === "run_agent" && (
            <>
              <label className="ctx-field">
                <span>Shared Agent Hall Profile</span>
                <select
                  value={draft.target_agent_id}
                  onChange={(e) => setDraft((d) => ({ ...d, target_agent_id: e.target.value }))}
                >
                  <option value="">Select an Agent Hall profile…</option>
                  {globalAgents.map((a) => {
                    const originTag =
                      a.origin === "project_manager"
                        ? `PM${a.created_by_project ? `·${a.created_by_project}` : ""}`
                        : a.origin === "builtin"
                          ? "BUILT-IN"
                          : "YOU";
                    const kindTag =
                      a.agent_kind === "human_trier"
                        ? "Trier"
                        : a.agent_kind === "artifact_producer"
                          ? "Producer"
                          : "Specialist";
                    return (
                      <option key={a.id} value={a.id}>
                        [{originTag} · {kindTag}] {a.name} ({a.id})
                      </option>
                    );
                  })}
                </select>
              </label>
              {(() => {
                const chosen = globalAgents.find((a) => a.id === draft.target_agent_id);
                if (chosen?.agent_kind !== "human_trier" && chosen?.agent_kind !== "artifact_producer") {
                  return null;
                }
                return (
                  <div className="ctx-form-grid">
                    <label className="ctx-field">
                      <span>Target URL Override (optional)</span>
                      <input
                        type="text"
                        value={draft.target_url}
                        onChange={(e) => setDraft((d) => ({ ...d, target_url: e.target.value }))}
                        placeholder="http://127.0.0.1:8080/ (blank = profile default)"
                      />
                    </label>
                    <label className="ctx-field">
                      <span>Launch Hint Override (optional)</span>
                      <input
                        type="text"
                        value={draft.launch_hint}
                        onChange={(e) => setDraft((d) => ({ ...d, launch_hint: e.target.value }))}
                        placeholder="./scripts/serve-dist.py --host 127.0.0.1 --port 8080"
                      />
                    </label>
                  </div>
                );
              })()}
            </>
          )}

          {draft.project_id === "*" && projects.length > 0 && (
            <div className="ctx-field">
              <span>Exclude Projects (optional opt-out)</span>
              <div className="ctx-chip-wrap">
                {projects.map((p) => {
                  const excluded = draft.excluded_projects.includes(p.project.id);
                  return (
                    <button
                      key={p.project.id}
                      type="button"
                      className={`ctx-chip-btn ${excluded ? "muted-active" : ""}`}
                      onClick={() => toggleExcludedProject(p.project.id)}
                      title={excluded ? "Excluded from this global timer" : "Click to exclude"}
                    >
                      {excluded ? `✕ ${p.project.id}` : p.project.id}
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          <label className="ctx-field">
            <span>Title</span>
            <input
              type="text"
              value={draft.title}
              onChange={(e) => setDraft((d) => ({ ...d, title: e.target.value }))}
              placeholder="e.g. Proactive old-file & repo cleanup"
              required
            />
          </label>

          <label className="ctx-field">
            <span>Prompt Delivered On Each Ping</span>
            <textarea
              rows={3}
              value={draft.prompt}
              onChange={(e) => setDraft((d) => ({ ...d, prompt: e.target.value }))}
              placeholder="Tell each Project Manager what to inspect or clean up when idle…"
              required
            />
          </label>

          <div className="ctx-form-grid ctx-form-grid-3">
            <label className="ctx-field">
              <span>Cadence Kind</span>
              <select
                value={draft.schedule_kind}
                onChange={(e) =>
                  setDraft((d) => ({
                    ...d,
                    schedule_kind: e.target.value as "interval" | "one_shot",
                  }))
                }
              >
                <option value="interval">↻ Recurring Interval</option>
                <option value="one_shot">1× One-Shot Delay</option>
              </select>
            </label>

            <label className="ctx-field">
              <span>Every / After</span>
              <input
                type="number"
                min={1}
                value={draft.duration_value}
                onChange={(e) =>
                  setDraft((d) => ({ ...d, duration_value: Math.max(1, Number(e.target.value) || 1) }))
                }
              />
            </label>

            <label className="ctx-field">
              <span>Unit</span>
              <select
                value={draft.duration_unit}
                onChange={(e) =>
                  setDraft((d) => ({ ...d, duration_unit: e.target.value as CadenceUnit }))
                }
              >
                <option value="seconds">seconds</option>
                <option value="minutes">minutes</option>
                <option value="hours">hours</option>
                <option value="days">days</option>
              </select>
            </label>
          </div>

          <div className="ctx-chip-wrap" style={{ marginTop: -2 }}>
            {QUICK_INTERVALS.map((q) => (
              <button
                key={q.label}
                type="button"
                className={`ctx-chip-btn ${
                  draft.duration_value === q.value && draft.duration_unit === q.unit ? "active" : ""
                }`}
                onClick={() =>
                  setDraft((d) => ({ ...d, duration_value: q.value, duration_unit: q.unit }))
                }
              >
                {q.label}
              </button>
            ))}
          </div>

          {draft.schedule_kind === "interval" && draft.target_kind !== "run_system_ops" && (
            <label
              style={{
                display: "flex",
                alignItems: "flex-start",
                gap: 7,
                fontSize: 11,
                color: "#334155",
                cursor: "pointer",
              }}
            >
              <input
                type="checkbox"
                checked={draft.skip_if_unchanged}
                onChange={(e) =>
                  setDraft((d) => ({ ...d, skip_if_unchanged: e.target.checked }))
                }
                style={{ marginTop: 2 }}
              />
              <span>
                <strong>Skip when unchanged (0-LLM gate)</strong> — skips ticks if local git/stack
                fingerprint hasn&rsquo;t moved. Leave <em>unchecked</em> for wall-clock cleanup
                sweeps or remote-only workspaces.
              </span>
            </label>
          )}

          {draft.target_kind !== "run_system_ops" && (
            <div className="ctx-form-grid">
              <label className="ctx-field">
                <span>Optional Builder Harness</span>
                <select
                  value={draft.required_harness}
                  onChange={(e) => setDraft((d) => ({ ...d, required_harness: e.target.value }))}
                >
                  <option value="">Any (project default)</option>
                  <option value="codex">codex</option>
                  <option value="claude">claude</option>
                  <option value="pi">pi</option>
                  <option value="agy">agy</option>
                  <option value="master">master (paired driver)</option>
                </select>
              </label>

              <label className="ctx-field">
                <span>Optional Model Override</span>
                <input
                  type="text"
                  value={draft.required_model}
                  onChange={(e) => setDraft((d) => ({ ...d, required_model: e.target.value }))}
                  placeholder="leave blank for default"
                />
              </label>
            </div>
          )}

          <div className="ctx-item-actions" style={{ justifyContent: "flex-end" }}>
            <button
              type="button"
              className="btn"
              onClick={() => {
                setEditorOpen(false);
                setEditingTask(null);
              }}
            >
              Cancel
            </button>
            <button type="submit" className="btn primary" disabled={!connected || saving}>
              {saving ? "Saving…" : editingTask ? "Update Timer" : "Save & Arm Timer"}
            </button>
          </div>
        </form>
      )}

      {/* Registered Global Scheduler Tasks */}
      <div className="card">
        <div className="card-title">
          <span>Scheduled Timers ({tasks.length})</span>
          <button
            type="button"
            className="pill-btn"
            disabled={!connected || loading}
            onClick={() => void loadAll()}
          >
            {loading ? "Loading…" : "Refresh"}
          </button>
        </div>

        {tasks.length === 0 ? (
          <div className="ctx-empty">
            No scheduled timers armed yet. Click <strong>+ New Timer</strong> above or arm one of
            the fleet-wide presets below.
          </div>
        ) : (
          <div className="ctx-list">
            {tasks.map((t) => {
              const isSystemOps =
                t.target.kind === "run_system_ops" || t.project_id === SYSTEM_OPS_SCOPE;
              const isGlobal = !isSystemOps && t.project_id === "*";
              const nextIso =
                t.schedule.kind === "interval" ? t.schedule.next_run_at : t.schedule.run_at;
              return (
                <div
                  key={t.id}
                  className={`ctx-item ${!t.enabled ? "ctx-item-disabled" : ""}`}
                >
                  <div className="ctx-item-head">
                    <div className="ctx-item-title">
                      <span
                        className={`ctx-kind-badge ${isSystemOps ? "caution" : isGlobal ? "law" : "guidance"}`}
                        title={
                          isSystemOps
                            ? "Host / cluster System Ops maintenance schedule"
                            : isGlobal
                            ? "Fans out to all non-paused tracked projects"
                            : `Scoped to project ${t.project_id}`
                        }
                      >
                        {isSystemOps ? "SYSTEM OPS" : isGlobal ? "ALL PROJECTS *" : t.project_id}
                      </span>
                      <strong>{t.title}</strong>
                    </div>
                    <code className="ctx-id-code">{t.id}</code>
                  </div>

                  <div className="ctx-meta-row">
                    <span className="ctx-pill">{formatCadenceShort(t)}</span>
                    <span className="ctx-pill">
                      {t.target.kind === "run_system_ops"
                        ? `System Ops${t.target.target_node ? `: ${t.target.target_node}` : ""}`
                        : t.target.kind === "run_agent"
                        ? `Agent Hall: ${t.target.profile_id}`
                        : t.target.kind === "ask_project_question"
                        ? "PM Asking Question"
                        : "Ping PM"}
                    </span>
                    <span className="ctx-pill">
                      {t.enabled ? "ARMED" : "PAUSED"}
                    </span>
                    {t.schedule.kind === "interval" && (
                      <span className="ctx-pill">
                        {t.skip_if_unchanged ? "0-LLM skip unchanged" : "Wall-clock always"}
                      </span>
                    )}
                    <span className="ctx-pill">fires: {t.fire_count}</span>
                    {t.required_harness && (
                      <span className="ctx-pill ctx-pill-skill">
                        harness: {t.required_harness}
                      </span>
                    )}
                    {isGlobal && (t.excluded_projects?.length ?? 0) > 0 && (
                      <span className="ctx-pill">
                        excl: {t.excluded_projects!.join(", ")}
                      </span>
                    )}
                  </div>

                  <div className="ctx-subtle" style={{ fontSize: 10.5 }}>
                    Next: <strong>{t.enabled ? formatNextRun(nextIso) : "paused"}</strong>
                    {t.last_fired_at && (
                      <> · Last fired: {new Date(t.last_fired_at).toLocaleString()}</>
                    )}
                    {t.last_tuned_reason && <> · Self-tuned: {t.last_tuned_reason}</>}
                  </div>

                  <div className="ctx-directive-snippet">{t.prompt}</div>

                  <div className="ctx-item-actions">
                    <button
                      type="button"
                      className="mini-btn green"
                      disabled={!connected || firingId === t.id}
                      onClick={() => void handleFireNow(t)}
                      title="Fire this schedule immediately without waiting for next_run_at"
                    >
                      {firingId === t.id ? "Firing…" : "Fire Now"}
                    </button>
                    <button
                      type="button"
                      className="mini-btn"
                      disabled={!connected || saving}
                      onClick={() => void handleToggleTask(t)}
                    >
                      {t.enabled ? "Pause" : "Resume"}
                    </button>
                    <button
                      type="button"
                      className="mini-btn"
                      disabled={!connected || saving}
                      onClick={() => openEditEditor(t)}
                    >
                      Edit
                    </button>
                    <button
                      type="button"
                      className="mini-btn red"
                      disabled={!connected || saving}
                      onClick={() => void handleDeleteTask(t)}
                    >
                      Delete
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* One-Click Starter Presets */}
      <div className="card">
        <div className="card-title">
          <span>Quick Fleet-Wide Presets (`*` All Projects)</span>
        </div>
        <div className="ctx-template-grid">
          {SCHEDULE_PRESETS.map((preset) => (
            <div key={preset.id} className="ctx-template-item">
              <div className="ctx-template-head">
                <strong>{preset.label}</strong>
                <span className="ctx-kind-badge law">{preset.badge}</span>
              </div>
              <div className="ctx-template-desc">{preset.description}</div>
              <div className="ctx-template-actions">
                <button
                  type="button"
                  className="mini-btn green"
                  disabled={!connected || saving}
                  onClick={() => void handleQuickArmPreset(preset)}
                >
                  + Arm Now
                </button>
                <button
                  type="button"
                  className="mini-btn"
                  disabled={!connected || saving}
                  onClick={() => openNewEditor(preset)}
                >
                  Customize
                </button>
              </div>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
};
