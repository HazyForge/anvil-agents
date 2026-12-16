/**
 * Pure Studio display/formatting helpers for wi-19:
 * 1. Defensive JSON envelope unwrapping for Inbox Steward summaries/notes (Obs #5)
 * 2. Inbox `Awaiting Inspection` / `Approve All` review-target reconciliation (Obs #5)
 * 3. Goal Log prompt-cache percentage clamping on historical proof spans (Obs #7)
 * 4. Friendly cluster hostname resolution for raw 37-char `node-...` UUIDs (Obs #8)
 * 5. Automation sub-tab URL query parameter parsing & syncing (Obs #9)
 */

import type { InboxCategory, InboxEntryDto } from "./types";
import type { StudioWorkspaceView } from "./layoutPrefs";

export type AutomationUrlSubTab = "goals" | "schedules" | "agents";

const RAW_NODE_UUID_RE = /^node-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const RAW_NODE_LONG_ID_RE = /^node-[0-9a-f-]{16,}$/i;

function unescapePartialJsonString(raw: string): string {
  return raw
    .replace(/\\n/g, " ")
    .replace(/\\r/g, " ")
    .replace(/\\t/g, " ")
    .replace(/\\"/g, '"')
    .replace(/\\\\/g, "\\")
    .trim();
}

function extractTextFromStewardObject(obj: Record<string, unknown>): string | null {
  for (const key of ["content", "summary", "final", "message", "text", "note", "result", "reason"]) {
    const v = obj[key];
    if (typeof v === "string" && v.trim().length > 0) {
      return v.trim();
    }
  }
  const typ = typeof obj.type === "string" ? obj.type.toLowerCase() : "";
  if (typ === "tool_calls" || Array.isArray(obj.tool_calls)) {
    return "Steward curation pass completed.";
  }
  return null;
}

/**
 * Defensively unwraps JSON envelopes (such as `{"type":"final","content":"..."}`,
 * code-fenced JSON, double-encoded JSON, or truncated JSON envelopes) so raw JSON
 * never leaks into the Inbox Steward banner or curation notes.
 */
export function unwrapStewardText(raw?: string | null): string {
  if (!raw) return "";
  let current = raw.trim();
  if (!current) return "";

  for (let depth = 0; depth < 4; depth++) {
    // Strip markdown ```json ... ``` fences if present
    const fenceMatch = current.match(/^```(?:json)?\s*([\s\S]*?)\s*```$/i);
    if (fenceMatch && fenceMatch[1]) {
      current = fenceMatch[1].trim();
    }

    // Attempt full JSON parse when the payload looks like a JSON object or JSON string literal
    if (current.startsWith("{") || current.startsWith('"')) {
      try {
        const parsed: unknown = JSON.parse(current);
        if (typeof parsed === "string") {
          const next = parsed.trim();
          if (next === current) break;
          current = next;
          continue;
        }
        if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
          const extracted = extractTextFromStewardObject(parsed as Record<string, unknown>);
          if (extracted !== null) {
            if (extracted === current) break;
            current = extracted;
            continue;
          }
        }
      } catch {
        // Fall through to truncated/embedded JSON recovery below
      }
    }

    // Embedded complete JSON envelope inside surrounding text
    const embeddedMatch = current.match(
      /\{\s*"type"\s*:\s*"(?:final|tool_calls)"[\s\S]*?\}\s*$/i
    );
    if (embeddedMatch) {
      try {
        const parsed = JSON.parse(embeddedMatch[0]) as Record<string, unknown>;
        const extracted = extractTextFromStewardObject(parsed);
        if (extracted !== null) {
          const prefix = current.slice(0, embeddedMatch.index).replace(/[:\s—–-]+$/, "").trim();
          current = prefix ? `${prefix}: ${extracted}` : extracted;
          continue;
        }
      } catch {
        // Try truncated fallback below
      }
    }

    // Truncated JSON envelope fallback (e.g. server truncated `{"type":"final","content":"...` mid-string)
    if (/^\{\s*"(?:type|content|summary|final)"\s*:/i.test(current)) {
      const contentMatch = current.match(
        /"(?:content|summary|final|message|text|note)"\s*:\s*"((?:\\.|[^"\\])*)(?:"|$)/i
      );
      if (contentMatch && contentMatch[1]) {
        const recovered = unescapePartialJsonString(contentMatch[1]);
        if (recovered) {
          current = recovered;
          continue;
        }
      }
      if (/"type"\s*:\s*"tool_calls"/i.test(current)) {
        return "Steward curation pass completed.";
      }
    }

    break;
  }

  return current.replace(/\s+/g, " ").trim();
}

export interface InboxReviewTarget {
  entryId: string;
  projectId: string;
  workItemId: string;
}

export interface InboxReviewReconciliation {
  targets: InboxReviewTarget[];
  coveredEntryIds: string[];
  hasBundledTargets: boolean;
}

/**
 * Extracts all approvable completed work item targets from the given Inbox entries,
 * including both individual `completed_awaiting_inspection` cards AND Steward-bundled
 * `approve_bundle` cards (whose top-level `work_item_id` is null).
 */
export function collectReviewableTargets(
  entries: readonly InboxEntryDto[]
): InboxReviewReconciliation {
  const targets: InboxReviewTarget[] = [];
  const seenWorkKeys = new Set<string>();
  const coveredEntryIds: string[] = [];
  let hasBundledTargets = false;

  const pushTarget = (entryId: string, projectId: unknown, workItemId: unknown): boolean => {
    const pid = typeof projectId === "string" ? projectId.trim() : "";
    const wid = typeof workItemId === "string" ? workItemId.trim() : "";
    if (!pid || !wid) return false;
    const key = `${pid}:${wid}`;
    if (seenWorkKeys.has(key)) return true;
    seenWorkKeys.add(key);
    targets.push({ entryId, projectId: pid, workItemId: wid });
    return true;
  };

  for (const entry of entries) {
    if (entry.category !== "completed_awaiting_inspection") continue;
    let addedForEntry = false;

    if (entry.project_id && entry.work_item_id) {
      if (pushTarget(entry.id, entry.project_id, entry.work_item_id)) {
        addedForEntry = true;
      }
    } else {
      const approveBundle = entry.actions.find((a) => a.kind === "approve_bundle");
      const bundleItems = approveBundle?.payload?.items;
      if (Array.isArray(bundleItems) && bundleItems.length > 0) {
        for (const item of bundleItems) {
          if (item && typeof item === "object") {
            const rec = item as Record<string, unknown>;
            if (pushTarget(entry.id, rec.project_id, rec.work_item_id)) {
              addedForEntry = true;
              hasBundledTargets = true;
            }
          }
        }
      }

      if (!addedForEntry) {
        const approveWork = entry.actions.find((a) => a.kind === "approve_work");
        if (approveWork?.payload) {
          if (
            pushTarget(
              entry.id,
              approveWork.payload.project_id ?? entry.project_id,
              approveWork.payload.work_item_id ?? entry.work_item_id
            )
          ) {
            addedForEntry = true;
          }
        }
      }

      if (!addedForEntry) {
        const md = (entry.metadata ?? {}) as Record<string, unknown>;
        if (Array.isArray(md.bundle_members)) {
          for (const member of md.bundle_members) {
            if (member && typeof member === "object") {
              const rec = member as Record<string, unknown>;
              if (pushTarget(entry.id, rec.project_id, rec.work_item_id)) {
                addedForEntry = true;
                hasBundledTargets = true;
              }
            }
          }
        }
      }
    }

    if (addedForEntry) {
      coveredEntryIds.push(entry.id);
    }
  }

  return { targets, coveredEntryIds, hasBundledTargets };
}

/**
 * Computes consistent Inbox category counts directly from the active visible entries
 * (excluding optimistically resolved tombstones) so filter pill counts and header
 * totals always stay strictly reconciled with the cards in the view.
 */
export function computeInboxCategoryCounts(
  entries: readonly InboxEntryDto[]
): { total: number; critical: number; byCategory: Record<InboxCategory, number> } {
  const byCategory: Record<InboxCategory, number> = {
    question_awaiting_answer: 0,
    blocked_agent: 0,
    failed_task: 0,
    conflicting_change: 0,
    completed_awaiting_inspection: 0,
    decision_awaiting_approval: 0,
    agent_waiting_resources: 0,
  };
  let critical = 0;
  for (const entry of entries) {
    if (entry.category in byCategory) {
      byCategory[entry.category] += 1;
    }
    if (entry.severity === "critical") {
      critical += 1;
    }
  }
  return {
    total: entries.length,
    critical,
    byCategory,
  };
}

function clampPercentageString(numStr: string): string {
  const parsed = Number.parseFloat(numStr);
  if (!Number.isFinite(parsed)) return numStr;
  if (parsed >= 0 && parsed <= 100) return numStr;
  const clamped = Math.max(0, Math.min(100, parsed));
  const dotIdx = numStr.indexOf(".");
  if (dotIdx >= 0) {
    const decimals = Math.min(2, numStr.length - dotIdx - 1);
    return clamped.toFixed(decimals);
  }
  return String(Math.round(clamped));
}

/**
 * Clamps nonsensical prompt-cache percentages (>100% or <0%, e.g. `814.6% prompt cache`
 * from historical spans before cache-math normalization) to `[0, 100]` while leaving
 * valid percentages and non-cache metrics untouched.
 */
export function sanitizePromptCachePercentages(text: string): string {
  if (!text) return text;
  let out = text.replace(
    /(-?\d+(?:\.\d+)?)%(\s*(?:prompt[- ]?cache|cached?\b))/gi,
    (_full, numStr: string, suffix: string) => `${clampPercentageString(numStr)}%${suffix}`
  );
  out = out.replace(
    /(prompt[- ]?cache(?:\s+hit)?(?:\s+rate)?\s*[:=]?\s*)(-?\d+(?:\.\d+)?)%/gi,
    (_full, prefix: string, numStr: string) => `${prefix}${clampPercentageString(numStr)}%`
  );
  return out;
}

export interface NodeLabelSource {
  node_id?: string | null;
  label?: string | null;
  node_label?: string | null;
  worker_id?: string | null;
  worker_label?: string | null;
}

export interface ResolvedNodeDisplay {
  display: string;
  raw: string;
  isResolved: boolean;
  isUuid: boolean;
  title: string;
}

export function isRawNodeUuid(value: string | null | undefined): boolean {
  if (!value) return false;
  const trimmed = value.trim();
  return RAW_NODE_UUID_RE.test(trimmed) || RAW_NODE_LONG_ID_RE.test(trimmed);
}

/**
 * Builds a lowercase `node_id -> friendly hostname` map from daemon health,
 * cluster peers, capacity machines, and workspace replica records.
 */
export function buildNodeLabelMap(
  sources: Iterable<NodeLabelSource | null | undefined>
): Record<string, string> {
  const map: Record<string, string> = {};
  for (const src of sources) {
    if (!src) continue;
    const rawId = (src.node_id ?? src.worker_id ?? "").trim();
    const rawLabel = (src.label ?? src.node_label ?? src.worker_label ?? "").trim();
    if (!rawId || !rawLabel) continue;
    // Never overwrite a friendly hostname with a raw node UUID
    if (isRawNodeUuid(rawLabel)) continue;
    map[rawId.toLowerCase()] = rawLabel;
  }
  return map;
}

/**
 * Resolves a raw `node-...` UUID (or hostname/worker ID) to a friendly display
 * hostname when known, or a compact shortened ID when unknown, always preserving
 * the full raw node UUID in `title` for hover inspection.
 */
export function resolveNodeDisplay(
  rawId: string | null | undefined,
  labelMap: Readonly<Record<string, string>>
): ResolvedNodeDisplay {
  const raw = (rawId ?? "").trim();
  if (!raw) {
    return {
      display: "local",
      raw: "local",
      isResolved: false,
      isUuid: false,
      title: "local",
    };
  }

  const isUuid = isRawNodeUuid(raw);
  const mapped = labelMap[raw.toLowerCase()];
  if (mapped && !isRawNodeUuid(mapped)) {
    return {
      display: mapped,
      raw,
      isResolved: true,
      isUuid,
      title: mapped.toLowerCase() === raw.toLowerCase() ? raw : `${mapped} (${raw})`,
    };
  }

  if (isUuid) {
    return {
      display: `${raw.slice(0, 13)}…`,
      raw,
      isResolved: false,
      isUuid: true,
      title: raw,
    };
  }

  return {
    display: raw,
    raw,
    isResolved: false,
    isUuid: false,
    title: raw,
  };
}

/**
 * Parses an Automation sub-tab URL query parameter (`?view=automation&tab=...`).
 */
export function parseAutomationSubTabParam(raw: string | null): AutomationUrlSubTab | null {
  if (!raw) return null;
  const norm = raw.trim().toLowerCase();
  if (norm === "goals") return "goals";
  if (norm === "schedules" || norm === "scheduler") return "schedules";
  if (norm === "agents" || norm === "agent_hall" || norm === "agent-hall") return "agents";
  return null;
}

/**
 * Syncs `view` and `tab` (for Automation sub-tabs) query parameters on `url` in place.
 * Returns `true` if `url.toString()` changed.
 */
export function syncStudioUrlParams(
  url: URL,
  state: { activeView: StudioWorkspaceView; automationSubTab: AutomationUrlSubTab }
): boolean {
  const before = url.toString();
  url.searchParams.set("view", state.activeView);
  if (state.activeView === "automation") {
    url.searchParams.set("tab", state.automationSubTab);
  } else {
    url.searchParams.delete("tab");
    url.searchParams.delete("subtab");
  }
  if (state.activeView !== "work") {
    url.searchParams.delete("project");
    url.searchParams.delete("work");
  }
  return url.toString() !== before;
}
