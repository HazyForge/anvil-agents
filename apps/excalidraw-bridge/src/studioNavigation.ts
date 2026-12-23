/**
 * Studio URL <-> navigation state mapping, so Browser Back/Forward, reloads, and shared links all
 * land on the same view. Pure helpers; `App.tsx` owns the `history` calls.
 */

import type { ContextViewMode } from "./ContextTransparencyView";
import type { StudioWorkspaceView } from "./layoutPrefs";
import type { InboxCategory } from "./types";
import {
  parseAutomationSubTabParam,
  syncStudioUrlParams,
  type AutomationUrlSubTab,
} from "./studioFormatters.ts";

export type InboxFilter = "all" | InboxCategory;
export type InboxLayout = "triage" | "grid";

export interface WorkSelection {
  projectId: string;
  workItemId: string;
}

export interface StudioNavState {
  activeView: StudioWorkspaceView;
  automationSubTab: AutomationUrlSubTab;
  contextMode: ContextViewMode;
  workSelection: WorkSelection | null;
  inboxFilter: InboxFilter;
  inboxLayout: InboxLayout;
}

/** What a URL says about navigation. `null` means the URL leaves that choice to saved state. */
export interface StudioUrlState {
  view: StudioWorkspaceView | null;
  automationSubTab: AutomationUrlSubTab | null;
  contextMode: ContextViewMode;
  workSelection: WorkSelection | null;
  inboxFilter: InboxFilter;
  inboxLayout: InboxLayout;
}

const VIEWS: readonly StudioWorkspaceView[] = [
  "factory",
  "inbox",
  "work",
  "resources",
  "context",
  "automation",
  "time_travel",
];

const INBOX_CATEGORIES: readonly InboxCategory[] = [
  "question_awaiting_answer",
  "blocked_agent",
  "failed_task",
  "conflicting_change",
  "completed_awaiting_inspection",
  "decision_awaiting_approval",
  "agent_waiting_resources",
];

const CONTEXT_MODES: readonly ContextViewMode[] = [
  "transparency",
  "catalog",
  "manage",
  "product_spec",
];

function oneOf<T extends string>(raw: string | null, allowed: readonly T[]): T | null {
  const norm = raw?.trim().toLowerCase().replace(/-/g, "_");
  return allowed.find((v) => v === norm) ?? null;
}

export function parseStudioUrl(search: string): StudioUrlState {
  const sp = new URLSearchParams(search);
  const tab = sp.get("tab") ?? sp.get("subtab");
  const automationSubTab = parseAutomationSubTabParam(tab);
  const project = sp.get("project");
  const work = sp.get("work");
  const layout = sp.get("layout");
  return {
    view: oneOf(sp.get("view"), VIEWS) ?? (automationSubTab ? "automation" : null),
    automationSubTab,
    contextMode: oneOf(tab, CONTEXT_MODES) ?? "transparency",
    workSelection: project && work ? { projectId: project, workItemId: work } : null,
    inboxFilter: oneOf(sp.get("category"), INBOX_CATEGORIES) ?? "all",
    inboxLayout: layout === "cards" || layout === "grid" ? "grid" : "triage",
  };
}

export type HistoryWrite = { kind: "push" | "replace"; url: string } | null;

/**
 * Decides how `state` reaches the address bar from `currentHref`:
 * - nothing when the URL already matches (including right after `popstate` restored it),
 * - `push` when the operator moved to another view or sub-tab,
 * - `replace` for refinements inside one view (Inbox filters, selected work item) and for filling
 *   in a URL that did not name a view yet.
 */
export function planHistoryWrite(currentHref: string, state: StudioNavState): HistoryWrite {
  const url = new URL(currentHref);
  const from = parseStudioUrl(url.search);
  syncStudioUrlParams(url, state);

  const params = url.searchParams;
  params.delete("category");
  params.delete("layout");
  if (state.activeView === "inbox") {
    if (state.inboxFilter !== "all") params.set("category", state.inboxFilter);
    if (state.inboxLayout === "grid") params.set("layout", "cards");
  } else if (state.activeView === "work" && state.workSelection) {
    params.set("project", state.workSelection.projectId);
    params.set("work", state.workSelection.workItemId);
  } else if (state.activeView === "context" && state.contextMode !== "transparency") {
    params.set("tab", state.contextMode);
  }

  if (url.href === new URL(currentHref).href) return null;
  const moved =
    from.view !== null &&
    (from.view !== state.activeView ||
      (state.activeView === "automation" &&
        from.automationSubTab !== null &&
        from.automationSubTab !== state.automationSubTab) ||
      (state.activeView === "context" && from.contextMode !== state.contextMode));
  return { kind: moved ? "push" : "replace", url: url.href };
}
