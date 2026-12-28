import test from "node:test";
import assert from "node:assert/strict";

import {
  acknowledgeAllLabel,
  effectiveAttentionLevel,
  failureReasons,
  repeatsReason,
} from "../src/inboxStatus.ts";
import { deckUnitModel, inboxActionDisplayLabel, quotaPoolModelLabels } from "../src/studioPolish.ts";

const brief = (attention_level: "informational" | "decision_required") =>
  ({ attention_level }) as never;

test("failed tasks are never graded informational; other levels are untouched", () => {
  const level = (category: never, attention: "informational" | "decision_required") =>
    effectiveAttentionLevel({ category, operator_brief: brief(attention) });
  assert.equal(level("failed_task" as never, "informational"), "review_recommended");
  assert.equal(level("failed_task" as never, "decision_required"), "decision_required");
  assert.equal(level("completed_awaiting_inspection" as never, "informational"), "informational");
  assert.equal(effectiveAttentionLevel({ category: "failed_task" }), null);
});

test("failureReasons counts repeated member reasons and ignores daemon placeholders", () => {
  const bundle = {
    category: "failed_task" as const,
    summary: "An overview written by the Steward",
    metadata: {
      bundle_members: [
        { summary: "claude: 401 unauthorized" },
        { summary: "Goal dispatch failed" },
        { summary: "claude: 401 unauthorized" },
        { summary: "Build failed" },
        null,
      ],
    },
  };
  assert.deepEqual(failureReasons(bundle), [
    { text: "claude: 401 unauthorized", count: 2 },
    { text: "Build failed", count: 1 },
  ]);
  assert.deepEqual(failureReasons({ ...bundle, summary: "Work item failed.", metadata: {} }), []);
  assert.deepEqual(failureReasons({ ...bundle, category: "blocked_agent" }), []);
  assert.ok(repeatsReason("claude: 401\n unauth", failureReasons(bundle)));
  assert.ok(!repeatsReason("Three runs failed", failureReasons(bundle)));
});

test("acknowledge labels name updates and cards only when they differ", () => {
  assert.equal(acknowledgeAllLabel(4, 4), "Acknowledge All (4)");
  assert.equal(acknowledgeAllLabel(7, 6), "Acknowledge 7 updates in 6 cards");
  assert.equal(acknowledgeAllLabel(2, 1), "Acknowledge 2 updates in 1 card");
  assert.equal(
    inboxActionDisplayLabel({ kind: "approve_bundle", label: "Acknowledge All (2)" }),
    "Acknowledge bundle (2)"
  );
});

test("Antigravity Claude models are listed the way `agy --model` accepts them", () => {
  assert.deepEqual(
    quotaPoolModelLabels("antigravity-3p", ["claude-opus-5-5", "claude-opus-5-6", "claude-sonnet-5-5", "gpt-oss-120b"]),
    ["claude-opus-5-5-{low,medium,high}", "claude-sonnet-5-5-{low,medium,high}", "gpt-oss-120b"]
  );
  assert.deepEqual(quotaPoolModelLabels("anthropic-claude", ["claude-opus-5-6"]), ["claude-opus-5-6"]);
});

test("a Human Trier persona without its own model shows its engine's", () => {
  const engine = { entity_id: "human_trier", category: "control_plane", role_id: "human_trier", effective_model: "gpt-6-luna" };
  const persona = { entity_id: "agent_hall:human-trier", category: "agent_hall", role_id: "human_trier", harness: "harness-core" };
  const all = [engine, persona];
  assert.equal(deckUnitModel(persona, all), "gpt-6-luna");
  assert.equal(deckUnitModel({ ...persona, effective_model: "own" }, all), "own");
  assert.equal(deckUnitModel({ ...persona, harness: "codex" }, all), null);
  assert.equal(deckUnitModel({ ...persona, role_id: "specialist" }, all), null);
});
