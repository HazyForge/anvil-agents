import test from "node:test";
import assert from "node:assert/strict";

import {
  type BuilderProtocolFetcher,
  type BuilderProtocolSnapshot,
  createBuilderProtocolGate,
  emptyBuilderProtocolSnapshot,
  runBuilderProtocolRefresh,
  selectScopedBuilderProtocol,
  syncBuilderProtocolProject,
} from "../src/builderProtocolState.ts";

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeEvent(projectId: string, seq: number, summary: string) {
  return {
    seq,
    ts_ms: 1700000000000 + seq,
    project_id: projectId,
    harness_kind: "pi",
    lease_id: `lease-${projectId}`,
    stack_revision: seq,
    event_type: "message_end",
    summary,
    raw_json: JSON.stringify({ projectId, seq, summary }),
  };
}

function makeEvidence(projectId: string, headCommit: string, files: string[]) {
  return {
    project_id: projectId,
    workspace_path: `/tmp/${projectId}`,
    branch: "master",
    head_commit: headCommit,
    status_short: files.map((f) => ` M ${f}`).join("\n"),
    diff_stat: `${files.length} file(s) changed`,
    changed_files: files,
    captured_at_ms: 1700000000000,
  };
}

function makeLeaseRes(projectId: string, stackRevision: number, claimed: string[]) {
  return {
    stack_revision: stackRevision,
    active_lease: {
      lease_id: `lease-${projectId}-r${stackRevision}`,
      project_id: projectId,
      harness_kind: "pi",
      role: "implementation",
      access_mode: "read_write",
      state: "active",
      stack_revision: stackRevision,
      claimed_work_ids: claimed,
      owned_paths: [`apps/${projectId}/**`],
      negotiation_round: 0,
      max_negotiation_rounds: 2,
      note: `active on ${projectId}`,
      issued_at_ms: 1700000000000,
      updated_at_ms: 1700000000001,
    },
    leases: [],
  };
}

test("A -> B project switch with delayed A resolving last does not overwrite B", async () => {
  const gate = createBuilderProtocolGate(null);
  let snapshot: BuilderProtocolSnapshot = emptyBuilderProtocolSnapshot(null);
  let loading = false;

  const setSnapshot = (
    updater:
      | BuilderProtocolSnapshot
      | ((prev: BuilderProtocolSnapshot) => BuilderProtocolSnapshot)
  ) => {
    snapshot = typeof updater === "function" ? updater(snapshot) : updater;
  };
  const setLoading = (next: boolean) => {
    loading = next;
  };

  const aEvents = deferred<{ events: ReturnType<typeof makeEvent>[] }>();
  const aEvidence = deferred<{ evidence: ReturnType<typeof makeEvidence> }>();
  const aLease = deferred<ReturnType<typeof makeLeaseRes>>();

  const bEvents = deferred<{ events: ReturnType<typeof makeEvent>[] }>();
  const bEvidence = deferred<{ evidence: ReturnType<typeof makeEvidence> }>();
  const bLease = deferred<ReturnType<typeof makeLeaseRes>>();

  const fetcher: BuilderProtocolFetcher = {
    getProjectHarnessEvents: (projectId) =>
      projectId === "proj-a" ? aEvents.promise : bEvents.promise,
    getProjectEvidence: (projectId) =>
      projectId === "proj-a" ? aEvidence.promise : bEvidence.promise,
    getProjectLease: (projectId) =>
      projectId === "proj-a" ? aLease.promise : bLease.promise,
  };

  // Start request for Project A
  const reqA = runBuilderProtocolRefresh({
    gate,
    projectId: "proj-a",
    connected: true,
    fetcher,
    setSnapshot,
    setLoading,
  });
  assert.equal(loading, true);

  // Switch to Project B before A resolves
  const reqB = runBuilderProtocolRefresh({
    gate,
    projectId: "proj-b",
    connected: true,
    fetcher,
    setSnapshot,
    setLoading,
  });
  assert.equal(loading, true);
  assert.deepEqual(selectScopedBuilderProtocol(snapshot, "proj-b"), {
    projectId: "proj-b",
    events: [],
    evidence: null,
    leaseData: null,
  });

  // Project B resolves first
  const bEv = [makeEvent("proj-b", 1, "B event")];
  const bEvid = makeEvidence("proj-b", "bbbb111", ["src/b.ts"]);
  const bLs = makeLeaseRes("proj-b", 7, ["wi-b"]);
  bEvents.resolve({ events: bEv });
  bEvidence.resolve({ evidence: bEvid });
  bLease.resolve(bLs);

  assert.equal(await reqB, true);
  assert.equal(loading, false);
  assert.equal(snapshot.projectId, "proj-b");
  assert.deepEqual(snapshot.events, bEv);
  assert.deepEqual(snapshot.evidence, bEvid);
  assert.equal(snapshot.leaseData?.stack_revision, 7);
  assert.equal(snapshot.leaseData?.active_lease?.project_id, "proj-b");

  // Delayed Project A resolves LAST — must be rejected completely
  aEvents.resolve({ events: [makeEvent("proj-a", 99, "stale A event")] });
  aEvidence.resolve({ evidence: makeEvidence("proj-a", "aaaa999", ["src/a.ts"]) });
  aLease.resolve(makeLeaseRes("proj-a", 99, ["wi-a"]));

  assert.equal(await reqA, false);
  assert.equal(loading, false);

  // Project B's scoped state remains completely intact
  const scopedB = selectScopedBuilderProtocol(snapshot, "proj-b");
  assert.equal(scopedB.projectId, "proj-b");
  assert.deepEqual(scopedB.events, bEv);
  assert.deepEqual(scopedB.evidence, bEvid);
  assert.equal(scopedB.leaseData?.stack_revision, 7);
  assert.equal(scopedB.leaseData?.active_lease?.project_id, "proj-b");
});

test("synchronous render-time scoping hides A on switch even before fetch or while disconnected", async () => {
  const gate = createBuilderProtocolGate("proj-a");
  let snapshot: BuilderProtocolSnapshot = {
    projectId: "proj-a",
    events: [makeEvent("proj-a", 1, "A event")],
    evidence: makeEvidence("proj-a", "aaaa111", ["src/a.ts"]),
    leaseData: makeLeaseRes("proj-a", 3, ["wi-1"]),
  };
  let loading = false;

  const setSnapshot = (
    updater:
      | BuilderProtocolSnapshot
      | ((prev: BuilderProtocolSnapshot) => BuilderProtocolSnapshot)
  ) => {
    snapshot = typeof updater === "function" ? updater(snapshot) : updater;
  };
  const setLoading = (next: boolean) => {
    loading = next;
  };

  // Before any effect runs, rendering with activeProjectId = "proj-b" must NOT expose A's data
  const immediateB = selectScopedBuilderProtocol(snapshot, "proj-b");
  assert.equal(immediateB.projectId, "proj-b");
  assert.deepEqual(immediateB.events, []);
  assert.equal(immediateB.evidence, null);
  assert.equal(immediateB.leaseData, null);

  // Now simulate an in-flight request for A when the user switches to B while disconnected
  const aEvents = deferred<{ events: ReturnType<typeof makeEvent>[] }>();
  const aEvidence = deferred<{ evidence: ReturnType<typeof makeEvidence> }>();
  const aLease = deferred<ReturnType<typeof makeLeaseRes>>();

  const reqA = runBuilderProtocolRefresh({
    gate,
    projectId: "proj-a",
    connected: true,
    fetcher: {
      getProjectHarnessEvents: () => aEvents.promise,
      getProjectEvidence: () => aEvidence.promise,
      getProjectLease: () => aLease.promise,
    },
    setSnapshot,
    setLoading,
  });
  assert.equal(loading, true);

  // Project switches to B (even without starting a new fetch for B)
  assert.equal(syncBuilderProtocolProject(gate, "proj-b"), true);
  setSnapshot(emptyBuilderProtocolSnapshot("proj-b"));
  setLoading(false);

  // Late A response arrives and must be dropped
  aEvents.resolve({ events: [makeEvent("proj-a", 2, "late A")] });
  aEvidence.resolve({ evidence: makeEvidence("proj-a", "aaaa222", ["src/a2.ts"]) });
  aLease.resolve(makeLeaseRes("proj-a", 4, ["wi-a2"]));

  assert.equal(await reqA, false);
  assert.equal(loading, false);
  assert.deepEqual(selectScopedBuilderProtocol(snapshot, "proj-b"), {
    projectId: "proj-b",
    events: [],
    evidence: null,
    leaseData: null,
  });
});

test("delayed A resolving while B is still pending does not clear B loading or leak into B", async () => {
  const gate = createBuilderProtocolGate(null);
  let snapshot: BuilderProtocolSnapshot = emptyBuilderProtocolSnapshot(null);
  let loading = false;

  const setSnapshot = (
    updater:
      | BuilderProtocolSnapshot
      | ((prev: BuilderProtocolSnapshot) => BuilderProtocolSnapshot)
  ) => {
    snapshot = typeof updater === "function" ? updater(snapshot) : updater;
  };
  const setLoading = (next: boolean) => {
    loading = next;
  };

  const aEvents = deferred<{ events: ReturnType<typeof makeEvent>[] }>();
  const aEvidence = deferred<{ evidence: ReturnType<typeof makeEvidence> }>();
  const aLease = deferred<ReturnType<typeof makeLeaseRes>>();

  const bEvents = deferred<{ events: ReturnType<typeof makeEvent>[] }>();
  const bEvidence = deferred<{ evidence: null }>();
  const bLease = deferred<null>();

  const fetcher: BuilderProtocolFetcher = {
    getProjectHarnessEvents: (projectId) =>
      projectId === "proj-a" ? aEvents.promise : bEvents.promise,
    getProjectEvidence: (projectId) =>
      projectId === "proj-a" ? aEvidence.promise : bEvidence.promise,
    getProjectLease: (projectId) =>
      projectId === "proj-a" ? aLease.promise : bLease.promise,
  };

  const reqA = runBuilderProtocolRefresh({
    gate,
    projectId: "proj-a",
    connected: true,
    fetcher,
    setSnapshot,
    setLoading,
  });

  const reqB = runBuilderProtocolRefresh({
    gate,
    projectId: "proj-b",
    connected: true,
    fetcher,
    setSnapshot,
    setLoading,
  });

  // A resolves while B is still in flight
  aEvents.resolve({ events: [makeEvent("proj-a", 1, "A")] });
  aEvidence.resolve({ evidence: makeEvidence("proj-a", "aaaa", ["a.ts"]) });
  aLease.resolve(makeLeaseRes("proj-a", 1, ["wi-a"]));
  assert.equal(await reqA, false);
  assert.equal(loading, true, "stale A completion must not clear loading while B is in flight");
  assert.deepEqual(selectScopedBuilderProtocol(snapshot, "proj-b").events, []);

  // B resolves with empty events, null evidence, and failed/null lease
  bEvents.resolve({ events: [] });
  bEvidence.resolve({ evidence: null });
  bLease.resolve(null);
  assert.equal(await reqB, true);
  assert.equal(loading, false);
  assert.deepEqual(selectScopedBuilderProtocol(snapshot, "proj-b"), {
    projectId: "proj-b",
    events: [],
    evidence: null,
    leaseData: null,
  });
});

test("normal refresh on same project preserves existing data while loading, updates cleanly, and fences stale overlap", async () => {
  const gate = createBuilderProtocolGate(null);
  let snapshot: BuilderProtocolSnapshot = emptyBuilderProtocolSnapshot(null);
  let loading = false;

  const setSnapshot = (
    updater:
      | BuilderProtocolSnapshot
      | ((prev: BuilderProtocolSnapshot) => BuilderProtocolSnapshot)
  ) => {
    snapshot = typeof updater === "function" ? updater(snapshot) : updater;
  };
  const setLoading = (next: boolean) => {
    loading = next;
  };

  const v1Ev = [makeEvent("proj-a", 1, "v1")];
  const v1Evid = makeEvidence("proj-a", "1111", ["a.ts"]);
  const v1Lease = makeLeaseRes("proj-a", 1, ["wi-1"]);

  // Initial load for Project A
  const initialOk = await runBuilderProtocolRefresh({
    gate,
    projectId: "proj-a",
    connected: true,
    fetcher: {
      getProjectHarnessEvents: async () => ({ events: v1Ev }),
      getProjectEvidence: async () => ({ evidence: v1Evid }),
      getProjectLease: async () => v1Lease,
    },
    setSnapshot,
    setLoading,
  });
  assert.equal(initialOk, true);
  assert.equal(loading, false);
  assert.deepEqual(snapshot.events, v1Ev);
  assert.deepEqual(snapshot.evidence, v1Evid);
  assert.equal(snapshot.leaseData?.stack_revision, 1);

  // Normal refresh #1 (delayed) and #2 (faster) on the same project
  const slowEvents = deferred<{ events: ReturnType<typeof makeEvent>[] }>();
  const slowEvidence = deferred<{ evidence: ReturnType<typeof makeEvidence> }>();
  const slowLease = deferred<ReturnType<typeof makeLeaseRes>>();

  const req1 = runBuilderProtocolRefresh({
    gate,
    projectId: "proj-a",
    connected: true,
    fetcher: {
      getProjectHarnessEvents: () => slowEvents.promise,
      getProjectEvidence: () => slowEvidence.promise,
      getProjectLease: () => slowLease.promise,
    },
    setSnapshot,
    setLoading,
  });

  // Same-project refresh must NOT flash-clear existing data while loading
  assert.equal(loading, true);
  assert.deepEqual(snapshot.events, v1Ev);
  assert.deepEqual(snapshot.evidence, v1Evid);

  // Newer refresh #2 arrives with updated events + lease, and a transient null evidence failure
  const v2Ev = [makeEvent("proj-a", 1, "v1"), makeEvent("proj-a", 2, "v2")];
  const v2Lease = makeLeaseRes("proj-a", 2, ["wi-1", "wi-2"]);
  const req2 = runBuilderProtocolRefresh({
    gate,
    projectId: "proj-a",
    connected: true,
    fetcher: {
      getProjectHarnessEvents: async () => ({ events: v2Ev }),
      getProjectEvidence: async () => {
        throw new Error("transient network blip");
      },
      getProjectLease: async () => v2Lease,
    },
    setSnapshot,
    setLoading,
  });

  assert.equal(await req2, true);
  assert.equal(loading, false);
  assert.deepEqual(snapshot.events, v2Ev);
  assert.deepEqual(
    snapshot.evidence,
    v1Evid,
    "transient single-endpoint error on same-project refresh preserves existing same-project evidence"
  );
  assert.equal(snapshot.leaseData?.stack_revision, 2);

  // Delayed refresh #1 finally resolves — must be rejected so v1 does not overwrite v2
  slowEvents.resolve({ events: v1Ev });
  slowEvidence.resolve({ evidence: makeEvidence("proj-a", "0000", ["old.ts"]) });
  slowLease.resolve(v1Lease);

  assert.equal(await req1, false);
  assert.deepEqual(snapshot.events, v2Ev);
  assert.deepEqual(snapshot.evidence, v1Evid);
  assert.equal(snapshot.leaseData?.stack_revision, 2);
});
