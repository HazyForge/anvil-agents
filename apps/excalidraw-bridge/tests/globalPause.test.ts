import test from "node:test";
import assert from "node:assert/strict";

import {
  describePauseResult,
  describeResumeResult,
  formatPausedAt,
  normalizeGlobalPause,
  projectPauseControl,
} from "../src/globalPause.ts";
import type { GlobalPauseActionResultDto } from "../src/types.ts";

const result = (patch: Partial<GlobalPauseActionResultDto>): GlobalPauseActionResultDto => ({
  state: { global_paused: true },
  changed: true,
  projects_affected: 0,
  active_builders_aborted: 0,
  agent_hall_tasks_aborted: 0,
  leases_released: 0,
  work_items_requeued: 0,
  projects_resumed: 0,
  projects_kept_paused: 0,
  projects_woken: 0,
  ...patch,
});

test("normalizeGlobalPause rejects malformed payloads", () => {
  assert.equal(normalizeGlobalPause(undefined), null);
  assert.equal(normalizeGlobalPause({}), null);
  assert.deepEqual(normalizeGlobalPause({ global_paused: false }), {
    global_paused: false,
    paused_at: null,
    reason: null,
    paused_by: null,
    prior_project_paused: {},
  });
});

test("project control describes what happens after Resume All", () => {
  assert.deepEqual(projectPauseControl(null, "a", false), { label: "Pause", nextPaused: true });
  assert.deepEqual(projectPauseControl(null, "a", true), { label: "Resume", nextPaused: false });
  const paused = { global_paused: true, prior_project_paused: { a: true, b: false } };
  // builder_paused is true for every project during Pause All, so only the prior state matters.
  const a = projectPauseControl(paused, "a", true);
  const b = projectPauseControl(paused, "b", true);
  assert.deepEqual([a.label, a.nextPaused], ["Resume with all", false]);
  assert.deepEqual([b.label, b.nextPaused], ["Keep paused", true]);
});

test("result and time copy", () => {
  assert.equal(
    describePauseResult(result({ active_builders_aborted: 1, work_items_requeued: 2 })),
    "All work paused: stopped 1 builder, returned 2 work items to the queue."
  );
  assert.equal(describePauseResult(result({ changed: false })), "Everything was already paused.");
  assert.equal(
    describeResumeResult(result({ projects_resumed: 3, projects_kept_paused: 1 })),
    "Resumed 3 projects. 1 project stayed paused, as before."
  );
  assert.equal(formatPausedAt("nope"), null);
  assert.match(formatPausedAt("2026-01-02T12:00:00Z", new Date("2026-02-02T12:00:00Z")) ?? "", /Jan/);
});
