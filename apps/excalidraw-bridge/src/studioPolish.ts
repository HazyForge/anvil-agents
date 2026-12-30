/**
 * Pure Studio UI helpers for wi-61:
 * - Billion-scale compact token formatting (`B`, `M`, `k`)
 * - Inline backtick-delimited identifier parsing (`<code>` chips)
 * - Bounded list pagination/windowing for Work Items & Execution Inbox
 * - Built-in protected Agent Hall profile check
 * - Agent Forge Deck filtered roster selection reconciliation
 */

export const WORK_ITEMS_PAGE_SIZE = 50;
export const INBOX_CARDS_PAGE_SIZE = 24;

/**
 * Formats token counts compactly across all Studio surfaces, scaling cleanly into billions (`B`)
 * instead of oversized `12631.64M` / `1153.1M` strings.
 */
export function formatCompactTokens(count: number, millionDecimals: 1 | 2 = 2): string {
  if (!Number.isFinite(count) || count <= 0) return "0";
  if (count < 1_000) return String(Math.round(count));
  if (count < 10_000) {
    return `${(count / 1_000).toFixed(millionDecimals === 1 ? 1 : 2)}k`;
  }
  if (count < 1_000_000) return `${(count / 1_000).toFixed(1)}k`;
  if (count < 1_000_000_000) return `${(count / 1_000_000).toFixed(millionDecimals)}M`;
  return `${(count / 1_000_000_000).toFixed(2)}B`;
}

export interface InlineCodeSegment {
  kind: "text" | "code";
  value: string;
}

/**
 * Splits plain prose into alternating text and inline `` `code` `` segments.
 * Unmatched backticks, empty `` `` `` pairs, and multiline spans remain literal text.
 */
export function parseInlineCodeSegments(text: string): InlineCodeSegment[] {
  if (!text) return [];
  const out: InlineCodeSegment[] = [];
  const pattern = /`([^`\r\n]+)`/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      out.push({ kind: "text", value: text.slice(lastIndex, match.index) });
    }
    const inner = match[1];
    if (inner.trim().length > 0) {
      out.push({ kind: "code", value: inner });
    } else {
      out.push({ kind: "text", value: match[0] });
    }
    lastIndex = pattern.lastIndex;
  }
  if (lastIndex < text.length) {
    out.push({ kind: "text", value: text.slice(lastIndex) });
  }
  return out;
}

export interface PageSliceResult<T> {
  items: T[];
  page: number;
  totalPages: number;
  totalCount: number;
  startIndex: number;
  endIndex: number;
}

/**
 * Slices a list into a strictly bounded 1-indexed page so large lists (e.g. 550+ work items or
 * 100+ inbox cards) only mount one page of DOM nodes at a time.
 */
export function paginateItems<T>(
  allItems: readonly T[],
  requestedPage: number,
  pageSize: number
): PageSliceResult<T> {
  const safePageSize = Math.max(1, Math.floor(pageSize));
  const totalCount = allItems.length;
  const totalPages = Math.max(1, Math.ceil(totalCount / safePageSize));
  const page = Math.max(1, Math.min(totalPages, Math.floor(requestedPage) || 1));
  const startIndex = (page - 1) * safePageSize;
  const endIndex = Math.min(totalCount, startIndex + safePageSize);
  return {
    items: allItems.slice(startIndex, endIndex),
    page,
    totalPages,
    totalCount,
    startIndex,
    endIndex,
  };
}

/** Returns the 1-indexed page containing `itemIndex`, or 1 if not found. */
export function pageForItemIndex(itemIndex: number, pageSize: number): number {
  if (itemIndex < 0) return 1;
  return Math.floor(itemIndex / Math.max(1, Math.floor(pageSize))) + 1;
}

/**
 * Built-in seeded Agent Hall defaults (`origin === "builtin"`) are protected from destructive
 * deletion in the UI (`BUILT-IN · PROTECTED`).
 */
export function isProtectedBuiltinAgent(profile: { origin?: string | null }): boolean {
  return (profile.origin ?? "").trim().toLowerCase() === "builtin";
}

/**
 * Reconciles the inspected unit in Agent Forge Deck when category/search filters change:
 * keeps the current selection if still visible, selects the first visible unit if it moved out
 * of the filtered roster, or returns `null` when no units match.
 */
export function reconcileDeckSelection(
  filteredEntityIds: readonly string[],
  currentSelectedId: string | null
): string | null {
  if (filteredEntityIds.length === 0) return null;
  if (currentSelectedId && filteredEntityIds.includes(currentSelectedId)) {
    return currentSelectedId;
  }
  return filteredEntityIds[0];
}

const KNOWN_TOKEN_LANE_LABELS: Readonly<Record<string, string>> = {
  categorizer: "Categorizer",
  project_pm: "Project PM",
  project_manager: "Project PM",
  ro_pm: "RO·PM Consult",
  readonly_pm: "RO·PM Consult",
  specialist: "Specialists",
  agent_hall: "Agent Hall",
  human_trier: "Human Trier",
  artifact_producer: "Artifact Producer",
  quota_strategist: "Quota Strategist",
  goal_director: "Goal Director",
  scheduler: "Scheduler",
  efficiency_architect: "Efficiency Architect",
  inbox_steward: "Inbox Steward",
  system_ops: "System Ops",
  general_q: "General Q",
  lane_q: "General Q",
  lookback: "Lookback ?",
  lane_unsure: "Lookback ?",
  discovery: "Discovery",
  outbound_composer: "Outbound Composer",
};

/**
 * Formats any daemon/agent token ledger lane key into a clean, consistent Title Case label,
 * with graceful fallback for unknown `snake_case` or `kebab-case` lane keys.
 */
export function formatTokenLaneLabel(lane: string): string {
  const trimmed = lane.trim();
  if (!trimmed) return "Unknown";
  const lower = trimmed.toLowerCase();
  if (KNOWN_TOKEN_LANE_LABELS[lower]) {
    return KNOWN_TOKEN_LANE_LABELS[lower];
  }
  if (lower.startsWith("builder:")) {
    const harness = trimmed.slice("builder:".length).trim();
    return harness ? `Builder · ${harness.toUpperCase()}` : "Builder";
  }
  if (lower.startsWith("agent_hall:") || lower.startsWith("hall:")) {
    const slug = trimmed.slice(trimmed.indexOf(":") + 1).trim();
    const label = slug
      .split(/[_-]+/)
      .filter(Boolean)
      .map((part) => part.charAt(0).toUpperCase() + part.slice(1).toLowerCase())
      .join(" ");
    return label ? `Agent Hall · ${label}` : "Agent Hall";
  }
  return trimmed
    .split(/[_-]+/)
    .filter(Boolean)
    .map((part) => {
      const pLower = part.toLowerCase();
      if (pLower === "pm" || pLower === "qa" || pLower === "ai" || pLower === "ui" || pLower === "db") {
        return pLower.toUpperCase();
      }
      return part.charAt(0).toUpperCase() + part.slice(1).toLowerCase();
    })
    .join(" ");
}

const WORK_STATUS_RANK: Readonly<Record<string, number>> = {
  active: 0,
  queued: 1,
  failed: 2,
  completed: 3,
  cancelled: 4,
};

function parseIsoMs(iso?: string | null): number {
  if (!iso) return 0;
  const ms = Date.parse(iso);
  return Number.isFinite(ms) ? ms : 0;
}

/**
 * Orders Work Items so active and recent work across all projects surface first instead of
 * letting older completed items from a single project bury active work on later pages.
 */
export function sortWorkItemsDefault<
  T extends {
    status: string;
    updated_at?: string | null;
    created_at?: string | null;
    priority?: number;
  },
>(items: readonly T[]): T[] {
  return [...items].sort((a, b) => {
    const rankA = WORK_STATUS_RANK[a.status.toLowerCase()] ?? 5;
    const rankB = WORK_STATUS_RANK[b.status.toLowerCase()] ?? 5;
    if (rankA !== rankB) return rankA - rankB;
    const tsA = parseIsoMs(a.updated_at) || parseIsoMs(a.created_at);
    const tsB = parseIsoMs(b.updated_at) || parseIsoMs(b.created_at);
    if (tsA !== tsB) return tsB - tsA;
    return (b.priority ?? 0) - (a.priority ?? 0);
  });
}

export interface DeckRosterEntityLike {
  category: string;
  entity_id: string;
  custom_profile_id?: string | null;
}

/**
 * Matches an Agent Forge Deck unit against a category filter chip.
 * `agent_hall` (`HALL`) includes ALL Agent Hall personas (both built-in defaults and
 * operator/PM-created custom personas) while `custom` (`CUST`) narrows to custom/PM personas.
 */
export function matchesDeckRosterFilter(
  entity: DeckRosterEntityLike,
  filter: string
): boolean {
  if (filter === "all") return true;
  if (filter === "agent_hall") {
    return (
      entity.category === "agent_hall" ||
      entity.category === "custom" ||
      entity.entity_id.startsWith("agent_hall:") ||
      entity.entity_id.startsWith("hall:") ||
      Boolean(entity.custom_profile_id)
    );
  }
  return entity.category === filter;
}

/**
 * Clarifies the provenance badge in Agent Forge Deck so built-in vs custom Agent Hall personas
 * and the control-plane Human Trier QA runner are clearly distinguishable.
 */
export function deckEntityOriginBadge(entity: DeckRosterEntityLike): string | null {
  if (entity.category === "agent_hall") return "HALL · BUILT-IN";
  if (entity.category === "custom") return "HALL · CUSTOM";
  if (entity.category === "control_plane" && entity.entity_id === "human_trier") {
    return "CTRL ENGINE";
  }
  return null;
}

/** Roster search text for a unit, so typing "agent hall" finds every Agent Hall persona. */
export function deckSearchAliases(entity: DeckRosterEntityLike): string {
  return matchesDeckRosterFilter(entity, "agent_hall") ? "agent hall" : "";
}

/**
 * The project the Inbox is actually scoped to. A requested id is trusted while the inbox is still
 * loading; after that an id no project option knows falls back to `"all"`.
 */
export function resolveInboxProject(
  requested: string,
  knownIds: readonly string[],
  inboxLoaded: boolean
): string {
  return !inboxLoaded || knownIds.includes(requested) ? requested : "all";
}

export interface MachinePressureInput {
  online: boolean;
  pressure_level: string;
  cpu_usage_percent?: number | null;
  mem_total_mib: number;
  mem_used_percent?: number | null;
  disk_total_gib: number;
  disk_used_percent?: number | null;
  disk_available_percent?: number | null;
  waiting_agents_count: number;
  availability_score: number;
}

/**
 * Labels a machine's pressure badge with the metric behind it. The daemon sets the level from the
 * busiest of CPU, RAM, and disk, so that metric is named instead of a bare percentage.
 */
export function describeMachinePressure(m: MachinePressureInput): { label: string; title: string } {
  if (!m.online || m.pressure_level === "offline") {
    return { label: "Offline", title: "This machine is offline, so its pressure is unknown." };
  }
  const known = (v?: number | null): v is number => typeof v === "number" && Number.isFinite(v);
  const metrics: Array<{ load: number; text: string }> = [];
  if (known(m.cpu_usage_percent)) {
    metrics.push({ load: m.cpu_usage_percent, text: `CPU ${Math.round(m.cpu_usage_percent)}%` });
  }
  if (m.mem_total_mib > 0 && known(m.mem_used_percent)) {
    metrics.push({ load: m.mem_used_percent, text: `RAM ${Math.round(m.mem_used_percent)}%` });
  }
  if (m.disk_total_gib > 0) {
    const free = known(m.disk_available_percent)
      ? m.disk_available_percent
      : known(m.disk_used_percent)
        ? 100 - m.disk_used_percent
        : null;
    if (free !== null) metrics.push({ load: 100 - free, text: `Disk ${free.toFixed(1)}% free` });
  }
  const level = m.pressure_level.charAt(0).toUpperCase() + m.pressure_level.slice(1);
  const status = m.pressure_level === "healthy" ? level : `${level} pressure`;
  const driver = metrics.reduce<(typeof metrics)[number] | null>(
    (top, metric) => (top && top.load >= metric.load ? top : metric),
    null
  );
  return {
    label: driver ? `${status} · ${driver.text}` : status,
    title: [
      driver
        ? `${status}, set by the busiest of CPU, RAM, and disk: ${driver.text}`
        : `${status}. No CPU, RAM, or disk readings yet.`,
      metrics.map((metric) => metric.text).join(" · "),
      `Availability score ${m.availability_score}/100, which also counts running agents and ${m.waiting_agents_count} waiting`,
    ]
      .filter(Boolean)
      .join("\n"),
  };
}

/** Formats singular/plural worktree counts cleanly (`1 worktree` vs `3 worktrees`). */
export function formatWorktreeCount(count: number): string {
  return `${count} ${count === 1 ? "worktree" : "worktrees"}`;
}

/** Disambiguates Inbox work-item jump actions from the inline `▸ Technical details` disclosure. */
export function inboxActionDisplayLabel(action: { kind: string; label: string }): string {
  // The header's "Acknowledge All" covers the whole view; this one covers a single bundle.
  if (action.kind === "approve_bundle") {
    return action.label.replace(/^acknowledge all \((\d+)\)$/i, "Acknowledge bundle ($1)");
  }
  if (action.kind === "inspect_work" && /^technical details$/i.test(action.label.trim())) {
    return "Open work item";
  }
  return action.label;
}

/**
 * Model names for a quota pool as its harness accepts them. Antigravity groups name Claude models
 * without the effort suffix that `agy --model` requires, and may advertise Opus 5.6, which the
 * daemon runs as 5.5 because the CLI does not offer it.
 */
export function quotaPoolModelLabels(provider: string, models: readonly string[]): string[] {
  if (provider !== "antigravity-3p") return [...models];
  const labels = models.map((name) => {
    const runnable = name === "claude-opus-5-6" ? "claude-opus-5-5" : name;
    return /^claude-(opus|sonnet)-\d+-\d+$/.test(runnable) ? `${runnable}-{low,medium,high}` : runnable;
  });
  return Array.from(new Set(labels));
}

interface TrierEntityLike extends DeckRosterEntityLike {
  role_id: string;
  effective_model?: string | null;
}

/** The control-plane engine that runs every Human Trier persona. */
export function humanTrierEngine<T extends DeckRosterEntityLike>(entities: readonly T[]): T | null {
  return entities.find((e) => e.entity_id === "human_trier") ?? null;
}

/**
 * The model a Forge Deck unit runs. A Human Trier persona with no model or harness of its own runs
 * on its engine's model, which the directory reports only on the engine.
 */
export function deckUnitModel(
  unit: TrierEntityLike & { harness?: string | null },
  entities: readonly TrierEntityLike[]
): string | null {
  if (unit.effective_model) return unit.effective_model;
  const native = !unit.harness || unit.harness === "harness-core" || unit.harness === "native";
  if (unit.role_id !== "human_trier" || !native) return null;
  return humanTrierEngine(entities)?.effective_model ?? null;
}

/**
 * Pill color for one provider quota: green only for a pool that is reporting healthy quota.
 * `remainingPercent` is null when no metered window is available.
 */
export function quotaPillClass(status: string, remainingPercent: number | null): string {
  if (status === "error") return "wb-pill-danger";
  if (status === "unconfigured") return "wb-pill-muted";
  if (remainingPercent !== null) {
    if (remainingPercent < 15) return "wb-pill-danger";
    return remainingPercent < 35 ? "wb-pill-warn" : "wb-pill-ok";
  }
  return status === "ok" ? "wb-pill-ok" : "wb-pill-muted";
}

interface PeerUpdateDetailInput {
  online: boolean;
  up_to_date: boolean;
  current_build?: { git_sha: string } | null;
  update_status?: {
    target_git_sha?: string | null;
    detail?: string | null;
    last_error?: string | null;
  } | null;
  last_result?: string | null;
}

/**
 * The rollout note under a peer. Once a peer is up to date, notes about a different build are
 * leftovers from an earlier rollout and are dropped.
 */
export function peerUpdateDetail(peer: PeerUpdateDetailInput): string | null {
  const st = peer.update_status;
  const running = peer.current_build?.git_sha.toLowerCase();
  const isOtherBuild = (sha?: string | null) => {
    if (!sha || !running) return false;
    const other = sha.toLowerCase();
    return !running.startsWith(other) && !other.startsWith(running);
  };
  const isLeftover = (text: string, target?: string | null) => {
    if (!peer.up_to_date) return false;
    // Older leaders can retain the scheduling acknowledgement without a build ID.
    if (/^\s*scheduled\s*:/i.test(text)) return true;
    const named = text.match(/@([0-9a-f]{7,40})\b/i)?.[1];
    return isOtherBuild(named ?? target);
  };
  const notes: Array<[string | null | undefined, string | null | undefined]> = [
    [st?.last_error, st?.target_git_sha],
    [st?.detail, st?.target_git_sha],
    [peer.last_result, null],
  ];
  for (const [text, target] of notes) {
    if (text && !isLeftover(text, target)) return text;
  }
  return null;
}

/**
 * Left edge for a floating canvas chip so it is never cut by the pane's sides. Returns null when
 * the chip should not be drawn: its building is outside the pane and only a sliver would show.
 */
export function containChipLeft(
  left: number,
  width: number,
  anchorX: number,
  paneWidth: number,
  margin = 6
): number | null {
  if (paneWidth <= 0) return left;
  const right = left + width;
  if (left >= margin && right <= paneWidth - margin) return left;
  if (right <= 0 || left >= paneWidth) return left;
  if (anchorX < 0 || anchorX > paneWidth) return null;
  return Math.max(margin, Math.min(left, paneWidth - margin - width));
}

interface ChipRect {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

/**
 * Places a status badge centred on `anchor`: inside the pane, and clear of badges already placed.
 * `shift` is the side it moves to when blocked; with no room on that side it drops below instead.
 * Returns null when the badge should not be drawn (see `containChipLeft`).
 */
export function placeCanvasBadge(
  anchor: { x: number; y: number },
  size: { width: number; height: number },
  placed: readonly ChipRect[],
  paneWidth: number,
  shift: "left" | "right" | "down" = "down",
  margin = 6
): ChipRect | null {
  const { width, height } = size;
  const start = containChipLeft(anchor.x - width / 2, width, anchor.x, paneWidth, margin);
  if (start === null) return null;
  let left = start;
  let top = anchor.y - height / 2;
  for (let attempt = 0; attempt < 6; attempt++) {
    const hit = placed.find(
      (r) =>
        left < r.right + 4 && left + width > r.left - 4 && top < r.bottom + 3 && top + height > r.top - 3
    );
    if (!hit) break;
    const beside = shift === "left" ? hit.left - width - 5 : hit.right + 5;
    const fits = paneWidth <= 0 || (beside >= margin && beside + width <= paneWidth - margin);
    if (shift !== "down" && fits) {
      left = beside;
    } else {
      top = hit.bottom + 3;
    }
  }
  return { left, top, right: left + width, bottom: top + height };
}

interface DeckTelemetryEntity {
  live_status: string;
  recent_runs: number;
  recent_errors: number;
  last_active_at?: string | null;
}

interface DeckTelemetrySnapshot {
  active_span?: { started_at: string } | null;
  recent_spans: ReadonlyArray<{ status: string }>;
}

/**
 * Run, error, and status figures for a Forge Deck unit. Loaded spans win over the directory row, so
 * every counter on screen agrees with the span list beneath it.
 */
export function deckUnitStats(
  unit: DeckTelemetryEntity,
  snapshot: DeckTelemetrySnapshot | null
): { runs: number; errors: number; status: string; lastActiveAt: string | null } {
  const active = snapshot?.active_span ?? null;
  const lastActiveAt = unit.last_active_at ?? null;
  return {
    runs: snapshot ? snapshot.recent_spans.length : unit.recent_runs,
    errors: snapshot
      ? snapshot.recent_spans.filter((s) => /^(failed|error)$/i.test(s.status)).length
      : unit.recent_errors,
    status: active && unit.live_status !== "disabled" ? "running" : unit.live_status,
    lastActiveAt:
      active && (!lastActiveAt || Date.parse(active.started_at) > Date.parse(lastActiveAt))
        ? active.started_at
        : lastActiveAt,
  };
}
