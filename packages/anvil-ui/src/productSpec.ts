/**
 * Product Spec (`docs/PRODUCT_SPEC.md`) DTOs and pure helpers shared by Studio & Anvil Desktop.
 *
 * Kept free of React/CSS imports so it can be unit-tested directly with `node --test`.
 */

export type ProductSpecChangeKind = "initial_spec" | "amendment" | "conflict";
export type ProductSpecApplyMode = "append_section" | "replace_section" | "replace_full";
export type ProductSpecResolutionAction = "approve" | "edit_and_approve" | "reject";

export interface ProductSpecSectionDto {
  heading: string;
  title: string;
  level: number;
  /** Section body (excluding the heading line, including nested sub-sections). */
  body: string;
  /** 1-indexed line of the heading. */
  start_line: number;
  /** 1-indexed inclusive last line of the section. */
  end_line: number;
}

export interface ProductSpecChangeCardDto {
  prompt_id: string;
  project_id: string;
  change_kind: ProductSpecChangeKind;
  mode: ProductSpecApplyMode;
  title: string;
  section_heading?: string | null;
  baseline_excerpt?: string | null;
  conflicting_instruction?: string | null;
  proposed_markdown: string;
  rationale: string;
  topic_key: string;
  target_path: string;
  created_at: string;
}

export interface ProjectProductSpecDto {
  project_id: string;
  exists: boolean;
  source_kind: "repo_file" | "kb_fallback" | "missing" | string;
  relative_path?: string | null;
  absolute_path?: string | null;
  content: string;
  total_chars: number;
  truncated_for_prompt: boolean;
  updated_at?: string | null;
}

export interface ProjectProductSpecResponse {
  ok: boolean;
  canonical_rel_path?: string;
  spec: ProjectProductSpecDto;
  sections?: ProductSpecSectionDto[];
  pending_changes?: ProductSpecChangeCardDto[];
  starter_template?: string | null;
}

export interface StageProductSpecChangeRequest {
  change_kind: ProductSpecChangeKind;
  title: string;
  rationale?: string;
  mode?: ProductSpecApplyMode;
  section_heading?: string;
  baseline_excerpt?: string;
  conflicting_instruction?: string;
  proposed_markdown: string;
  topic_key?: string;
}

export interface StageProductSpecChangesResponse {
  ok: boolean;
  project_id: string;
  staged_count: number;
  cards: ProductSpecChangeCardDto[];
  pending_changes: ProductSpecChangeCardDto[];
}

export interface ResolveProductSpecChangeRequest {
  action: ProductSpecResolutionAction;
  edited_markdown?: string;
  note?: string;
}

export interface ResolveProductSpecChangeResponse<P = unknown> {
  ok: boolean;
  action: ProductSpecResolutionAction;
  applied: boolean;
  /** Full resolved `QuestionPromptDto`. */
  prompt: P;
  spec: ProjectProductSpecDto;
  sections: ProductSpecSectionDto[];
  pending_changes: ProductSpecChangeCardDto[];
}

/** Transport adapter supplied by each host app (Studio HTTP bridge or Desktop Tauri IPC). */
export interface ProductSpecApi<P = unknown> {
  get: (projectId: string) => Promise<ProjectProductSpecResponse>;
  save: (projectId: string, content: string) => Promise<ProjectProductSpecResponse>;
  stage: (
    projectId: string,
    changes: StageProductSpecChangeRequest[]
  ) => Promise<StageProductSpecChangesResponse>;
  resolve: (
    projectId: string,
    promptId: string,
    request: ResolveProductSpecChangeRequest
  ) => Promise<ResolveProductSpecChangeResponse<P>>;
}

const CHANGE_KINDS: readonly string[] = ["initial_spec", "amendment", "conflict"];
const APPLY_MODES: readonly string[] = ["append_section", "replace_section", "replace_full"];

function text(value: unknown): string | null {
  return typeof value === "string" && value.trim().length > 0 ? value : null;
}

/** Defensively parse `product_spec_change` metadata from a Question Prompt or Inbox entry. */
export function parseProductSpecChangeCard(
  raw: unknown,
  fallback: { promptId?: string | null; projectId?: string | null } = {}
): ProductSpecChangeCardDto | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  const promptId = text(obj.prompt_id) ?? text(fallback.promptId);
  const projectId = text(obj.project_id) ?? text(fallback.projectId);
  const proposed = text(obj.proposed_markdown);
  if (!promptId || !projectId || !proposed) return null;
  const kind = String(obj.change_kind ?? "amendment");
  const mode = String(obj.mode ?? "append_section");
  // Unknown kinds/modes from a newer daemon fall back to the generic Question Card.
  if (!CHANGE_KINDS.includes(kind) || !APPLY_MODES.includes(mode)) return null;
  return {
    prompt_id: promptId,
    project_id: projectId,
    change_kind: kind as ProductSpecChangeKind,
    mode: mode as ProductSpecApplyMode,
    title: text(obj.title) ?? "Product Spec change",
    section_heading: text(obj.section_heading),
    baseline_excerpt: text(obj.baseline_excerpt),
    conflicting_instruction: text(obj.conflicting_instruction),
    proposed_markdown: proposed,
    rationale: text(obj.rationale) ?? "",
    topic_key: text(obj.topic_key) ?? "",
    target_path: text(obj.target_path) ?? "docs/PRODUCT_SPEC.md",
    created_at: text(obj.created_at) ?? "",
  };
}

export function changeKindLabel(kind: ProductSpecChangeKind): string {
  switch (kind) {
    case "initial_spec":
      return "New spec";
    case "conflict":
      return "Conflict";
    default:
      return "Amendment";
  }
}

export function headingTitle(heading: string): string {
  return heading.trim().replace(/^#+/, "").trim();
}

/** Plain-language description of what approving the card does to the document. */
export function applyModeSummary(change: {
  change_kind: ProductSpecChangeKind;
  mode: ProductSpecApplyMode;
  section_heading?: string | null;
}): string {
  const section = change.section_heading ? headingTitle(change.section_heading) : "";
  if (change.mode === "replace_full") {
    return change.change_kind === "initial_spec"
      ? "Creates the document"
      : "Replaces the entire document";
  }
  if (change.mode === "replace_section") {
    return section ? `Replaces section “${section}”` : "Adds to the end of the document";
  }
  return section ? `Adds to section “${section}”` : "Adds to the end of the document";
}

// ---------------------------------------------------------------------------
// Section targeting & splicing
// ---------------------------------------------------------------------------

/**
 * Whether a staged `section_heading` would land on exactly this section.
 *
 * The daemon targets the FIRST level 2–6 heading that contains the requested title, so duplicate
 * or overlapping titles (and the level-1 document title) cannot be targeted safely by name.
 */
export function canTargetSection(
  sections: ProductSpecSectionDto[],
  section: ProductSpecSectionDto
): boolean {
  if (section.level < 2) return false;
  const needle = headingTitle(section.heading).toLowerCase();
  const first = sections.find(
    (s) => s.level >= 2 && headingTitle(s.heading).toLowerCase().includes(needle)
  );
  return first?.start_line === section.start_line;
}

/** Whether a brand-new heading would be mistaken for an existing section by the daemon. */
export function newHeadingCollision(
  sections: ProductSpecSectionDto[],
  heading: string
): ProductSpecSectionDto | null {
  const needle = headingTitle(heading).toLowerCase();
  if (!needle) return null;
  return (
    sections.find(
      (s) => s.level >= 2 && headingTitle(s.heading).toLowerCase().includes(needle)
    ) ?? null
  );
}

/** Replace one section's body by its exact line range, leaving every other line untouched. */
export function spliceSectionBody(
  content: string,
  section: Pick<ProductSpecSectionDto, "start_line" | "end_line">,
  nextBody: string
): string {
  const lines = content.split(/\r?\n/);
  const before = lines.slice(0, section.start_line);
  const after = lines.slice(section.end_line);
  const body = nextBody.trim();
  const out = [...before];
  if (body) out.push(body);
  if (after.some((line) => line.trim().length > 0)) {
    out.push("", ...after);
  }
  const joined = `${out.join("\n").trimEnd()}\n`;
  // Preserve CRLF documents so an edit never rewrites every line ending.
  return content.includes("\r\n") ? joined.replace(/\r?\n/g, "\r\n") : joined;
}

export function appendToSectionBody(body: string, addition: string): string {
  const base = body.trimEnd();
  const extra = addition.trim();
  return base ? `${base}\n${extra}` : extra;
}

export function appendNewSection(content: string, heading: string, body: string): string {
  const joined = `${content.trimEnd()}\n\n## ${headingTitle(heading)}\n${body.trim()}\n`;
  return content.includes("\r\n") ? joined.replace(/\r?\n/g, "\r\n") : joined;
}

/** Find the same section in a refreshed document; `null` when it moved away or is now ambiguous. */
export function relocateSection(
  sections: ProductSpecSectionDto[],
  previous: ProductSpecSectionDto
): ProductSpecSectionDto | null {
  const matches = sections.filter((s) => s.heading === previous.heading);
  if (matches.length <= 1) return matches[0] ?? null;
  return matches.find((s) => s.body === previous.body) ?? null;
}

// ---------------------------------------------------------------------------
// Staging
// ---------------------------------------------------------------------------

function slug(raw: string): string {
  return raw
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
}

/**
 * Keep the leading words of a new card title distinct from open siblings.
 *
 * The daemon folds a new question into an open one when their (truncated) title and question text
 * match, which would overwrite the sibling's proposal.
 */
export function distinctChangeTitle(title: string, pending: ProductSpecChangeCardDto[]): string {
  const taken = new Set(pending.map((c) => slug(c.title).slice(0, 24)));
  if (!taken.has(slug(title).slice(0, 24))) return title;
  for (let n = 2; n < 100; n += 1) {
    const candidate = `v${n} ${title}`;
    if (!taken.has(slug(candidate).slice(0, 24))) return candidate;
  }
  return title;
}

/** Unique per-submission topic so re-proposing a recently resolved section is never suppressed. */
export function operatorTopicKey(title: string, nonce: string): string {
  return `operator-${slug(title).slice(0, 40) || "change"}-${nonce}`;
}

// ---------------------------------------------------------------------------
// Line diff
// ---------------------------------------------------------------------------

export interface DiffLine {
  kind: "same" | "add" | "remove";
  text: string;
}

const MAX_DIFF_CELLS = 400_000;

/** Whether the excerpt is the complete current text (the daemon marks truncation with `…`). */
export function isCompleteExcerpt(excerpt: string | null | undefined): boolean {
  return Boolean(excerpt) && !excerpt!.trimEnd().endsWith("…");
}

/** LCS line diff. Returns `null` when the inputs are too large to compare cheaply. */
export function diffLines(before: string, after: string): DiffLine[] | null {
  const a = before.trimEnd().split(/\r?\n/);
  const b = after.trimEnd().split(/\r?\n/);
  if (a.length * b.length > MAX_DIFF_CELLS) return null;
  const width = b.length + 1;
  const table = new Uint32Array((a.length + 1) * width);
  for (let i = a.length - 1; i >= 0; i -= 1) {
    for (let j = b.length - 1; j >= 0; j -= 1) {
      table[i * width + j] =
        a[i] === b[j]
          ? table[(i + 1) * width + j + 1] + 1
          : Math.max(table[(i + 1) * width + j], table[i * width + j + 1]);
    }
  }
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < a.length && j < b.length) {
    if (a[i] === b[j]) {
      out.push({ kind: "same", text: a[i] });
      i += 1;
      j += 1;
    } else if (table[(i + 1) * width + j] >= table[i * width + j + 1]) {
      out.push({ kind: "remove", text: a[i] });
      i += 1;
    } else {
      out.push({ kind: "add", text: b[j] });
      j += 1;
    }
  }
  while (i < a.length) out.push({ kind: "remove", text: a[i++] });
  while (j < b.length) out.push({ kind: "add", text: b[j++] });
  return out;
}

/** Diff a section replacement; `null` when a trustworthy comparison is not possible. */
export function diffSectionReplacement(change: ProductSpecChangeCardDto): DiffLine[] | null {
  if (change.mode !== "replace_section" || !isCompleteExcerpt(change.baseline_excerpt)) {
    return null;
  }
  const baseline = change.baseline_excerpt!.trim();
  const [firstLine] = baseline.split(/\r?\n/, 1);
  const proposed = change.proposed_markdown.trim();
  // The excerpt starts with the heading line; the daemon keeps it when the proposal omits it.
  const keepsHeading =
    /^#{1,6}\s/.test(firstLine) &&
    !(
      /^#{2,6}\s/.test(proposed) &&
      headingTitle(proposed.split(/\r?\n/, 1)[0])
        .toLowerCase()
        .includes(headingTitle(change.section_heading ?? firstLine).toLowerCase())
    );
  return diffLines(baseline, keepsHeading ? `${firstLine}\n${proposed}` : proposed);
}

/** Append a hint to authorization failures so operators know how to fix them. */
export function describeSpecError(err: unknown): string {
  const raw = err instanceof Error ? err.message : String(err);
  if (/requires '?admin'? scope/i.test(raw)) {
    return "This device is not allowed to change the Product Spec. Grant it the admin scope from Studio → Devices & Sessions, then try again.";
  }
  return raw;
}
