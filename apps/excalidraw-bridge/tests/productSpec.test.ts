import test from "node:test";
import assert from "node:assert/strict";

import {
  applyModeSummary,
  canTargetSection,
  describeSpecError,
  diffSectionReplacement,
  distinctChangeTitle,
  newHeadingCollision,
  parseProductSpecChangeCard,
  relocateSection,
  spliceSectionBody,
  type ProductSpecChangeCardDto,
  type ProductSpecSectionDto,
} from "../../../packages/anvil-ui/src/productSpec.ts";

const DOC = "# Spec\n\nIntro\n\n## 1. Auth\n- local\n\n### Auth tokens\n- short\n\n## 2. Goals\n- ship\n";

function section(
  heading: string,
  level: number,
  start: number,
  end: number,
  body = ""
): ProductSpecSectionDto {
  return {
    heading,
    title: heading.replace(/^#+\s*/, ""),
    level,
    body,
    start_line: start,
    end_line: end,
  };
}

const card = (patch: Partial<ProductSpecChangeCardDto> = {}): ProductSpecChangeCardDto => ({
  prompt_id: "qp-1",
  project_id: "atlas",
  change_kind: "amendment",
  mode: "replace_section",
  title: "Update Auth",
  section_heading: "## 1. Auth",
  baseline_excerpt: "## 1. Auth\n- local\n- short",
  proposed_markdown: "- remote\n- short",
  rationale: "",
  topic_key: "",
  target_path: "docs/PRODUCT_SPEC.md",
  created_at: "",
  ...patch,
});

test("parseProductSpecChangeCard fails closed on malformed or unknown metadata", () => {
  assert.equal(parseProductSpecChangeCard(null), null);
  assert.equal(parseProductSpecChangeCard({ prompt_id: "p", project_id: "a" }), null);
  assert.equal(parseProductSpecChangeCard({ ...card(), change_kind: "future_kind" }), null);
  const parsed = parseProductSpecChangeCard(
    { proposed_markdown: "x", change_kind: "conflict", mode: "append_section" },
    { promptId: "qp-9", projectId: "atlas" }
  );
  assert.equal(parsed?.prompt_id, "qp-9");
  assert.equal(parsed?.change_kind, "conflict");
});

test("spliceSectionBody rewrites only the target line range and keeps CRLF", () => {
  assert.equal(
    spliceSectionBody(DOC, { start_line: 5, end_line: 10 }, "- remote"),
    "# Spec\n\nIntro\n\n## 1. Auth\n- remote\n\n## 2. Goals\n- ship\n"
  );
  assert.equal(
    spliceSectionBody(DOC, { start_line: 11, end_line: 12 }, "- learn\n"),
    DOC.replace("- ship", "- learn")
  );
  const crlf = spliceSectionBody(
    DOC.replace(/\n/g, "\r\n"),
    { start_line: 11, end_line: 12 },
    "- a\n- b"
  );
  assert.ok(crlf.endsWith("## 2. Goals\r\n- a\r\n- b\r\n"));
  assert.equal(/[^\r]\n/.test(crlf), false);
});

test("section targeting mirrors the daemon's first-containing-heading rule", () => {
  const tokens = section("## Auth tokens", 2, 3, 5);
  const auth = section("## Auth", 2, 6, 8);
  const doc = section("# Spec", 1, 1, 8);
  const all = [doc, tokens, auth];
  assert.equal(canTargetSection(all, tokens), true);
  assert.equal(canTargetSection(all, auth), false);
  assert.equal(canTargetSection(all, doc), false);
  assert.equal(newHeadingCollision(all, "auth")?.heading, "## Auth tokens");
  assert.equal(newHeadingCollision(all, "Billing"), null);
});

test("relocateSection follows moved sections and refuses ambiguous ones", () => {
  const before = section("## Goals", 2, 3, 5, "- a");
  assert.equal(relocateSection([section("## Goals", 2, 9, 12, "- b")], before)?.start_line, 9);
  assert.equal(relocateSection([], before), null);
  const twins = [section("## Goals", 2, 3, 4, "- x"), section("## Goals", 2, 9, 12, "- a")];
  assert.equal(relocateSection(twins, before)?.start_line, 9);
  assert.equal(relocateSection([twins[0], { ...twins[0], start_line: 7 }], before), null);
});

test("distinctChangeTitle never reuses an open sibling's leading words", () => {
  assert.equal(distinctChangeTitle("Update Auth", []), "Update Auth");
  assert.equal(distinctChangeTitle("Update Auth", [card()]), "v2 Update Auth");
  assert.equal(
    distinctChangeTitle("Update Auth", [card(), card({ title: "v2 Update Auth" })]),
    "v3 Update Auth"
  );
});

test("diffSectionReplacement keeps the heading and skips untrustworthy baselines", () => {
  const signs = (c: ProductSpecChangeCardDto) =>
    diffSectionReplacement(c)?.map((l) => `${l.kind[0]}:${l.text}`);
  const expected = ["s:## 1. Auth", "r:- local", "a:- remote", "s:- short"];
  assert.deepEqual(signs(card()), expected);
  assert.deepEqual(
    signs(card({ proposed_markdown: "## 1. Auth\n- remote\n- short" })),
    expected
  );
  assert.equal(diffSectionReplacement(card({ baseline_excerpt: "## 1. Auth\n- loc…" })), null);
  assert.equal(diffSectionReplacement(card({ mode: "append_section" })), null);
});

test("operator-facing copy", () => {
  assert.equal(applyModeSummary(card()), "Replaces section “1. Auth”");
  assert.equal(
    applyModeSummary(card({ change_kind: "initial_spec", mode: "replace_full" })),
    "Creates the document"
  );
  assert.match(
    describeSpecError(new Error("operation requires 'admin' scope (caller has [\"view\"])")),
    /Devices & Sessions/
  );
});
