import type {
  HarnessEventRecordSnapshot,
  StackLeaseSnapshot,
  WorkspaceEvidenceSnapshot,
} from "./types";

export interface BuilderLeaseState {
  stack_revision: number;
  active_lease: StackLeaseSnapshot | null;
  leases: StackLeaseSnapshot[];
}

export interface BuilderProtocolSnapshot {
  projectId: string | null;
  events: HarnessEventRecordSnapshot[];
  evidence: WorkspaceEvidenceSnapshot | null;
  leaseData: BuilderLeaseState | null;
}

export interface BuilderProtocolResponse {
  eventsRes: { events?: HarnessEventRecordSnapshot[] } | null;
  evidenceRes: { evidence?: WorkspaceEvidenceSnapshot | null } | null;
  leaseRes: {
    stack_revision: number;
    active_lease?: StackLeaseSnapshot | null;
    leases?: StackLeaseSnapshot[];
  } | null;
}

type BuilderProtocolPart = "events" | "evidence" | "lease";

export interface BuilderProtocolRequestGate {
  latestSeq: number;
  activeProjectId: string | null;
  /** Newest request already answered for each part; older answers are dropped. */
  settled: Record<BuilderProtocolPart, number>;
}

export interface WorkspaceEvidenceStatus {
  projectId: string;
  state: "loading" | "ready" | "error";
  error?: string;
}

export interface BuilderProtocolFetcher {
  getProjectHarnessEvents: (
    projectId: string,
    afterSeq: number,
    limit: number
  ) => Promise<{ events?: HarnessEventRecordSnapshot[] } | null>;
  getProjectEvidence: (
    projectId: string
  ) => Promise<{ evidence?: WorkspaceEvidenceSnapshot | null } | null>;
  getProjectLease: (
    projectId: string,
    limit: number
  ) => Promise<{
    stack_revision: number;
    active_lease?: StackLeaseSnapshot | null;
    leases?: StackLeaseSnapshot[];
  } | null>;
}

export function emptyBuilderProtocolSnapshot(
  projectId: string | null = null
): BuilderProtocolSnapshot {
  return {
    projectId,
    events: [],
    evidence: null,
    leaseData: null,
  };
}

export function createBuilderProtocolGate(
  initialProjectId: string | null = null
): BuilderProtocolRequestGate {
  return {
    latestSeq: 0,
    activeProjectId: initialProjectId,
    settled: { events: 0, evidence: 0, lease: 0 },
  };
}

/**
 * Render-time project scoping: guarantees that Builders never renders events,
 * workspace evidence, or lease state belonging to a different project, even on
 * the synchronous render frame before async effects fire or while disconnected.
 */
export function selectScopedBuilderProtocol(
  snapshot: BuilderProtocolSnapshot,
  activeProjectId: string | null
): BuilderProtocolSnapshot {
  if (!activeProjectId || snapshot.projectId !== activeProjectId) {
    return emptyBuilderProtocolSnapshot(activeProjectId);
  }
  return snapshot;
}

/**
 * Synchronizes the gate with the active project ID and invalidates any
 * in-flight requests whenever the project changes (even if no new fetch is
 * started, e.g. when disconnected or on another tab).
 */
export function syncBuilderProtocolProject(
  gate: BuilderProtocolRequestGate,
  activeProjectId: string | null
): boolean {
  if (gate.activeProjectId === activeProjectId) {
    return false;
  }
  gate.activeProjectId = activeProjectId;
  invalidateBuilderProtocolRequests(gate);
  return true;
}

export function invalidateBuilderProtocolRequests(
  gate: BuilderProtocolRequestGate
): number {
  gate.latestSeq += 1;
  gate.settled = { events: gate.latestSeq, evidence: gate.latestSeq, lease: gate.latestSeq };
  return gate.latestSeq;
}

export function beginBuilderProtocolRequest(
  gate: BuilderProtocolRequestGate,
  projectId: string | null
): { reqSeq: number; projectSwitched: boolean } {
  const projectSwitched = gate.activeProjectId !== projectId;
  if (projectSwitched) invalidateBuilderProtocolRequests(gate);
  gate.activeProjectId = projectId;
  gate.latestSeq += 1;
  return { reqSeq: gate.latestSeq, projectSwitched };
}

export function isCurrentBuilderProtocolRequest(
  gate: BuilderProtocolRequestGate,
  reqSeq: number,
  projectId: string | null
): boolean {
  return reqSeq === gate.latestSeq && gate.activeProjectId === projectId;
}

export function applyBuilderProtocolResponse(
  prev: BuilderProtocolSnapshot,
  projectId: string,
  response: BuilderProtocolResponse
): BuilderProtocolSnapshot {
  const sameProject = prev.projectId === projectId;
  const events = response.eventsRes?.events
    ? response.eventsRes.events
    : sameProject
      ? prev.events
      : [];
  const evidence = response.evidenceRes
    ? (response.evidenceRes.evidence ?? null)
    : sameProject
      ? prev.evidence
      : null;
  const leaseData = response.leaseRes
    ? {
        stack_revision: response.leaseRes.stack_revision,
        active_lease: response.leaseRes.active_lease ?? null,
        leases: response.leaseRes.leases ?? [],
      }
    : sameProject
      ? prev.leaseData
      : null;

  return {
    projectId,
    events,
    evidence,
    leaseData,
  };
}

export async function runBuilderProtocolRefresh(params: {
  gate: BuilderProtocolRequestGate;
  projectId: string | null;
  connected: boolean;
  fetcher: BuilderProtocolFetcher;
  setSnapshot: (
    updater:
      | BuilderProtocolSnapshot
      | ((prev: BuilderProtocolSnapshot) => BuilderProtocolSnapshot)
  ) => void;
  setLoading?: (loading: boolean) => void;
  setEvidenceStatus?: (
    updater: (prev: WorkspaceEvidenceStatus | null) => WorkspaceEvidenceStatus | null
  ) => void;
}): Promise<boolean> {
  const { gate, projectId, connected, fetcher, setSnapshot, setLoading, setEvidenceStatus } =
    params;
  const { reqSeq, projectSwitched } = beginBuilderProtocolRequest(gate, projectId);
  if (!projectId || !connected) {
    setSnapshot(emptyBuilderProtocolSnapshot(projectId));
    setEvidenceStatus?.(() => null);
    setLoading?.(false);
    return false;
  }
  if (projectSwitched) {
    setSnapshot(emptyBuilderProtocolSnapshot(projectId));
  }
  setEvidenceStatus?.((prev) =>
    prev?.projectId === projectId ? prev : { projectId, state: "loading" }
  );
  setLoading?.(true);

  // Each part lands as soon as it answers. Refreshes overlap while a builder streams, so waiting
  // for the newest request, or for the slowest part, could keep slow git evidence off screen.
  let applied = false;
  const settle = (part: BuilderProtocolPart, response: Partial<BuilderProtocolResponse>) => {
    if (gate.activeProjectId !== projectId || reqSeq <= gate.settled[part]) return false;
    gate.settled[part] = reqSeq;
    applied = true;
    setSnapshot((prev) =>
      applyBuilderProtocolResponse(prev, projectId, {
        eventsRes: null,
        evidenceRes: null,
        leaseRes: null,
        ...response,
      })
    );
    return true;
  };
  try {
    await Promise.all([
      fetcher
        .getProjectHarnessEvents(projectId, 0, 250)
        .catch(() => null)
        .then((eventsRes) => settle("events", { eventsRes })),
      fetcher.getProjectEvidence(projectId).then(
        (evidenceRes) => {
          if (settle("evidence", { evidenceRes })) {
            setEvidenceStatus?.(() => ({ projectId, state: "ready" }));
          }
        },
        (err: unknown) => {
          if (settle("evidence", {})) {
            const error = err instanceof Error ? err.message : String(err);
            setEvidenceStatus?.(() => ({ projectId, state: "error", error }));
          }
        }
      ),
      fetcher
        .getProjectLease(projectId, 12)
        .catch(() => null)
        .then((leaseRes) => settle("lease", { leaseRes })),
    ]);
    return applied;
  } finally {
    if (isCurrentBuilderProtocolRequest(gate, reqSeq, projectId)) {
      setLoading?.(false);
    }
  }
}

export function hasGitEvidence(evidence: WorkspaceEvidenceSnapshot): boolean {
  return evidence.exists !== false && evidence.is_git_repo !== false;
}

/**
 * What to say above (or instead of) the git evidence. An unbound project, a missing folder, a
 * folder without git, a failed request, and a request still running are all different situations.
 */
export function describeWorkspaceEvidence(input: {
  evidence: WorkspaceEvidenceSnapshot | null;
  status: WorkspaceEvidenceStatus | null;
  connected: boolean;
  bound: boolean;
}): { text: string; isError: boolean } | null {
  const { evidence, status, connected, bound } = input;
  const say = (text: string, isError = false) => ({ text, isError });
  if (!connected) return say("Connect to the server to load workspace evidence.");
  if (status?.state === "error") {
    const reason = status.error ? `: ${status.error}` : ".";
    return evidence
      ? say(`Couldn't refresh, showing the last evidence loaded${reason}`, true)
      : say(`Couldn't load workspace evidence${reason}`, true);
  }
  if (evidence) {
    if (hasGitEvidence(evidence)) return null;
    return evidence.exists === false
      ? say(`The bound folder ${evidence.workspace_path} was not found on its machine.`, true)
      : say(`The bound folder ${evidence.workspace_path} is not a git repository.`);
  }
  if (status?.state !== "ready") return say("Loading workspace evidence…");
  return bound
    ? say("This project has a bound repo, but no git evidence was returned. Try Refresh.")
    : say("No repo is bound to this project yet.");
}
