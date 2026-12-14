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

export interface BuilderProtocolRequestGate {
  latestSeq: number;
  activeProjectId: string | null;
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
  gate.latestSeq += 1;
  return true;
}

export function invalidateBuilderProtocolRequests(
  gate: BuilderProtocolRequestGate
): number {
  gate.latestSeq += 1;
  return gate.latestSeq;
}

export function beginBuilderProtocolRequest(
  gate: BuilderProtocolRequestGate,
  projectId: string | null
): { reqSeq: number; projectSwitched: boolean } {
  const projectSwitched = gate.activeProjectId !== projectId;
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
  setLoading: (loading: boolean) => void;
}): Promise<boolean> {
  const { gate, projectId, connected, fetcher, setSnapshot, setLoading } = params;
  const { reqSeq, projectSwitched } = beginBuilderProtocolRequest(gate, projectId);
  if (!projectId || !connected) {
    setSnapshot(emptyBuilderProtocolSnapshot(projectId));
    setLoading(false);
    return false;
  }
  if (projectSwitched) {
    setSnapshot(emptyBuilderProtocolSnapshot(projectId));
  }
  setLoading(true);
  try {
    const [eventsRes, evidenceRes, leaseRes] = await Promise.all([
      fetcher.getProjectHarnessEvents(projectId, 0, 250).catch(() => null),
      fetcher.getProjectEvidence(projectId).catch(() => null),
      fetcher.getProjectLease(projectId, 12).catch(() => null),
    ]);
    if (!isCurrentBuilderProtocolRequest(gate, reqSeq, projectId)) {
      return false;
    }
    setSnapshot((prev) =>
      applyBuilderProtocolResponse(prev, projectId, {
        eventsRes,
        evidenceRes,
        leaseRes,
      })
    );
    return true;
  } finally {
    if (isCurrentBuilderProtocolRequest(gate, reqSeq, projectId)) {
      setLoading(false);
    }
  }
}
