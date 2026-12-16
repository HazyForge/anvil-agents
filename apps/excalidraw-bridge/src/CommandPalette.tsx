import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  getFocusableElements,
  getNextTrappedFocusTarget,
  isElementFocusable,
  resolveFocusRestoreTarget,
} from "./studioA11y";
import type {
  ClusterDoctorReport,
  DoctorCheckDto,
  DoctorOverallStatus,
  DoctorSeverity,
} from "./types";

export type CommandPaletteGroup =
  | "Navigation"
  | "Projects"
  | "Profiles"
  | "Cluster & Diagnostics";

export interface CommandPaletteItem {
  id: string;
  group: CommandPaletteGroup;
  label: string;
  subtitle?: string;
  badge?: string;
  keywords?: string[];
  disabled?: boolean;
  onSelect: () => void;
}

export interface CommandPaletteProps {
  open: boolean;
  items: CommandPaletteItem[];
  shortcutHint: string;
  onClose: () => void;
  fallbackFocusRef?: React.RefObject<HTMLElement | null>;
}

const GROUP_ORDER: CommandPaletteGroup[] = [
  "Navigation",
  "Projects",
  "Profiles",
  "Cluster & Diagnostics",
];

function fuzzySubsequenceScore(query: string, target: string): number {
  let qi = 0;
  let score = 0;
  let consecutive = 0;
  for (let ti = 0; ti < target.length && qi < query.length; ti++) {
    if (target[ti] === query[qi]) {
      qi++;
      consecutive++;
      score += 4 + consecutive * 3;
      if (ti === 0 || /[\s\-_/.:]/.test(target[ti - 1])) {
        score += 6;
      }
    } else {
      consecutive = 0;
    }
  }
  return qi === query.length ? score : -1;
}

function scoreField(query: string, field: string, weight: number): number {
  const lower = field.toLowerCase();
  if (!lower) return -1;
  const idx = lower.indexOf(query);
  if (idx === 0) return (120 + Math.max(0, 20 - lower.length)) * weight;
  if (idx > 0) {
    const wordStart = /[\s\-_/.:]/.test(lower[idx - 1]);
    return (wordStart ? 95 : 70) * weight - idx * 0.25;
  }
  const fuzzy = fuzzySubsequenceScore(query, lower);
  return fuzzy >= 0 ? fuzzy * weight : -1;
}

function scoreCommandItem(queryRaw: string, item: CommandPaletteItem): number {
  const query = queryRaw.trim().toLowerCase();
  if (!query) return 1;

  const tokens = query.split(/\s+/).filter(Boolean);
  const fields: Array<{ text: string; weight: number }> = [
    { text: item.label, weight: 1.5 },
    { text: item.subtitle ?? "", weight: 1.0 },
    { text: item.group, weight: 0.9 },
    { text: item.badge ?? "", weight: 0.75 },
    { text: (item.keywords ?? []).join(" "), weight: 0.85 },
  ];

  let total = 0;
  for (const token of tokens) {
    let bestTokenScore = -1;
    for (const f of fields) {
      const s = scoreField(token, f.text, f.weight);
      if (s > bestTokenScore) bestTokenScore = s;
    }
    if (bestTokenScore < 0) return -1;
    total += bestTokenScore;
  }
  return total;
}

export const CommandPalette: React.FC<CommandPaletteProps> = ({
  open,
  items,
  shortcutHint,
  onClose,
  fallbackFocusRef,
}) => {
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);
  const cardRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const itemRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const wasOpenRef = useRef(false);
  const skipRestoreOnCloseRef = useRef(false);

  useLayoutEffect(() => {
    let raf = 0;
    if (open && !wasOpenRef.current) {
      const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      previousFocusRef.current =
        active && !cardRef.current?.contains(active) ? active : null;
      skipRestoreOnCloseRef.current = false;
      setQuery("");
      setActiveIndex(0);
      inputRef.current?.focus();
      raf = window.requestAnimationFrame(() => {
        if (inputRef.current && document.activeElement !== inputRef.current) {
          inputRef.current.focus();
        }
      });
    } else if (!open && wasOpenRef.current) {
      const shouldRestore = !skipRestoreOnCloseRef.current;
      skipRestoreOnCloseRef.current = false;
      const prev = previousFocusRef.current;
      previousFocusRef.current = null;
      if (shouldRestore) {
        const target = resolveFocusRestoreTarget(
          prev,
          fallbackFocusRef?.current ?? null,
          isElementFocusable
        );
        target?.focus();
      }
    }
    wasOpenRef.current = open;
    return () => {
      if (raf) window.cancelAnimationFrame(raf);
    };
  }, [open, fallbackFocusRef]);

  const { flatItems, groupedSections } = useMemo(() => {
    const trimmed = query.trim();
    const scored = items
      .map((item, originalIndex) => ({
        item,
        originalIndex,
        score: scoreCommandItem(trimmed, item),
      }))
      .filter((entry) => entry.score >= 0);

    const byGroup = new Map<
      CommandPaletteGroup,
      Array<{ item: CommandPaletteItem; score: number; originalIndex: number }>
    >();

    for (const entry of scored) {
      const list = byGroup.get(entry.item.group) ?? [];
      list.push(entry);
      byGroup.set(entry.item.group, list);
    }

    const sections: Array<{
      group: CommandPaletteGroup;
      items: Array<{ item: CommandPaletteItem; flatIdx: number }>;
    }> = [];
    const flat: CommandPaletteItem[] = [];

    for (const group of GROUP_ORDER) {
      const groupEntries = byGroup.get(group);
      if (!groupEntries || groupEntries.length === 0) continue;
      if (trimmed) {
        groupEntries.sort((a, b) => b.score - a.score || a.originalIndex - b.originalIndex);
      }
      const mapped = groupEntries.map(({ item }) => {
        const flatIdx = flat.length;
        flat.push(item);
        return { item, flatIdx };
      });
      sections.push({ group, items: mapped });
    }

    return { flatItems: flat, groupedSections: sections };
  }, [items, query]);

  useEffect(() => {
    if (flatItems.length === 0) {
      setActiveIndex(0);
    } else if (activeIndex >= flatItems.length) {
      setActiveIndex(0);
    }
  }, [flatItems.length, activeIndex]);

  useEffect(() => {
    if (!open) return;
    const activeEl = itemRefs.current[activeIndex];
    if (activeEl) {
      activeEl.scrollIntoView({ block: "nearest" });
    }
  }, [activeIndex, open, flatItems.length]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Tab") {
        e.preventDefault();
        e.stopPropagation();
        const card = cardRef.current;
        if (!card) return;
        const focusables = getFocusableElements(card);
        const next = getNextTrappedFocusTarget(focusables, document.activeElement, e.shiftKey);
        if (next) {
          next.focus();
        } else {
          card.focus();
        }
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        skipRestoreOnCloseRef.current = false;
        onClose();
        return;
      }
      if (e.key === "ArrowDown") {
        e.preventDefault();
        e.stopPropagation();
        if (flatItems.length > 0) {
          const nextIdx = (activeIndex + 1) % flatItems.length;
          setActiveIndex(nextIdx);
          if (document.activeElement !== inputRef.current) {
            itemRefs.current[nextIdx]?.focus();
          }
        }
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        e.stopPropagation();
        if (flatItems.length > 0) {
          const nextIdx = (activeIndex - 1 + flatItems.length) % flatItems.length;
          setActiveIndex(nextIdx);
          if (document.activeElement !== inputRef.current) {
            itemRefs.current[nextIdx]?.focus();
          }
        }
        return;
      }
      if (e.key === "Enter") {
        const chosen = flatItems[activeIndex];
        if (!chosen) return;
        e.preventDefault();
        e.stopPropagation();
        if (!chosen.disabled) {
          skipRestoreOnCloseRef.current = true;
          onClose();
          chosen.onSelect();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [open, flatItems, activeIndex, onClose]);

  if (!open) return null;

  return (
    <div
      className="cmd-palette-backdrop"
      onClick={() => {
        skipRestoreOnCloseRef.current = false;
        onClose();
      }}
    >
      <div
        ref={cardRef}
        tabIndex={-1}
        className="cmd-palette-card"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
        aria-label="Anvil Studio Command Palette"
      >
        <div className="cmd-palette-input-row">
          <span className="cmd-palette-search-icon" aria-hidden="true">
            ⌘
          </span>
          <input
            ref={inputRef}
            type="text"
            className="cmd-palette-input"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setActiveIndex(0);
            }}
            placeholder="Jump to tab, inspect project, switch profile, or run diagnostics…"
            aria-label="Filter commands"
          />
          <kbd className="cmd-palette-kbd">Esc</kbd>
        </div>

        <div className="cmd-palette-list" role="listbox" aria-label="Commands">
          {groupedSections.length === 0 ? (
            <div className="cmd-palette-empty">
              No commands match <strong>“{query}”</strong>
            </div>
          ) : (
            groupedSections.map((section) => (
              <div className="cmd-palette-group" key={section.group}>
                <div className="cmd-palette-group-title">{section.group}</div>
                {section.items.map(({ item, flatIdx }) => {
                  const isActive = flatIdx === activeIndex;
                  return (
                    <button
                      key={item.id}
                      ref={(el) => {
                        itemRefs.current[flatIdx] = el;
                      }}
                      type="button"
                      role="option"
                      aria-selected={isActive}
                      disabled={item.disabled}
                      className={`cmd-palette-item ${isActive ? "active" : ""} ${
                        item.disabled ? "disabled" : ""
                      }`}
                      onFocus={() => setActiveIndex(flatIdx)}
                      onMouseEnter={() => setActiveIndex(flatIdx)}
                      onClick={() => {
                        if (item.disabled) return;
                        skipRestoreOnCloseRef.current = true;
                        onClose();
                        item.onSelect();
                      }}
                    >
                      <div className="cmd-palette-item-main">
                        <span className="cmd-palette-item-label">{item.label}</span>
                        {item.subtitle && (
                          <span className="cmd-palette-item-sub">{item.subtitle}</span>
                        )}
                      </div>
                      {item.badge && <span className="cmd-palette-item-badge">{item.badge}</span>}
                    </button>
                  );
                })}
              </div>
            ))
          )}
        </div>

        <div className="cmd-palette-footer">
          <div className="cmd-palette-hints">
            <span>
              <kbd className="cmd-palette-kbd">↑</kbd>
              <kbd className="cmd-palette-kbd">↓</kbd> navigate
            </span>
            <span>
              <kbd className="cmd-palette-kbd">↵</kbd> run
            </span>
            <span>
              <kbd className="cmd-palette-kbd">Esc</kbd> close
            </span>
          </div>
          <span className="cmd-palette-shortcut-note">{shortcutHint}</span>
        </div>
      </div>
    </div>
  );
};

export interface ClusterDoctorModalProps {
  open: boolean;
  connected: boolean;
  report: ClusterDoctorReport | null;
  loading: boolean;
  error: string | null;
  onRefresh: () => void;
  onClose: () => void;
}

function resolveOverallStatus(report: ClusterDoctorReport): DoctorOverallStatus {
  const raw = report.overall_status ?? report.status;
  if (raw === "healthy" || raw === "degraded" || raw === "unhealthy" || raw === "critical") {
    return raw;
  }
  const hasFail = report.checks.some((c) => c.severity === "fail");
  if (hasFail) return "unhealthy";
  const hasWarn = report.checks.some((c) => c.severity === "warn");
  if (hasWarn) return "degraded";
  return "healthy";
}

function overallStatusLabel(status: DoctorOverallStatus): string {
  if (status === "healthy") return "HEALTHY";
  if (status === "degraded") return "DEGRADED";
  if (status === "critical") return "CRITICAL";
  return "UNHEALTHY";
}

function severityBadgeLabel(severity: DoctorSeverity): string {
  if (severity === "pass") return "PASS";
  if (severity === "warn") return "WARN";
  return "FAIL";
}

function formatDoctorTimestamp(iso?: string): string {
  if (!iso) return "";
  const dt = new Date(iso);
  if (Number.isNaN(dt.getTime())) return iso;
  return dt.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

function formatCheckTitle(check: DoctorCheckDto): string {
  return check.title || check.name || check.id;
}

export const ClusterDoctorModal: React.FC<ClusterDoctorModalProps> = ({
  open,
  connected,
  report,
  loading,
  error,
  onRefresh,
  onClose,
}) => {
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [open, onClose]);

  if (!open) return null;

  const overall = report ? resolveOverallStatus(report) : null;
  const checks = report?.checks ?? [];
  const passCount =
    typeof report?.passed === "number"
      ? report.passed
      : typeof report?.pass_count === "number"
        ? report.pass_count
        : checks.filter((c) => c.severity === "pass").length;
  const warnCount =
    typeof report?.warnings === "number"
      ? report.warnings
      : typeof report?.warn_count === "number"
        ? report.warn_count
        : checks.filter((c) => c.severity === "warn").length;
  const failCount =
    typeof report?.failures === "number"
      ? report.failures
      : typeof report?.fail_count === "number"
        ? report.fail_count
        : checks.filter((c) => c.severity === "fail").length;
  const timestamp = formatDoctorTimestamp(report?.generated_at ?? report?.checked_at);

  const is404Error = Boolean(error && /\b404\b/i.test(error));
  const isOfflineError = !connected || Boolean(error && /offline|unreachable|failed to fetch/i.test(error));

  return (
    <div className="token-popover-backdrop" onClick={onClose}>
      <div
        className="token-popover-card doctor-modal-card"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
        aria-label="Cluster Doctor Diagnostics"
      >
        <div className="token-popover-head">
          <div>
            <div className="token-popover-kicker">CLUSTER &amp; NODE DIAGNOSTICS · GET /api/doctor</div>
            <div className="token-popover-total" style={{ fontSize: 18 }}>
              Cluster Doctor
            </div>
          </div>
          <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
            <button
              type="button"
              className="mini-btn"
              disabled={loading}
              onClick={onRefresh}
            >
              {loading ? "Running…" : "↻ Refresh"}
            </button>
            <button type="button" className="mini-btn" onClick={onClose} aria-label="Close">
              ✕
            </button>
          </div>
        </div>

        {(error || !connected) && (
          <div className="doctor-error-banner" role="alert">
            <div className="doctor-error-title">
              {is404Error
                ? "Cluster Doctor endpoint unavailable (404)"
                : isOfflineError
                  ? "Server offline or unreachable"
                  : "Cluster Doctor check failed"}
            </div>
            <div className="doctor-error-msg">
              {error ??
                "Studio is currently disconnected from the Rust viz-server (:4177). Start or reconnect the server and click Refresh."}
            </div>
          </div>
        )}

        {loading && !report && (
          <div className="doctor-loading-state">Running cluster health checks…</div>
        )}

        {report && overall && (
          <>
            <div className={`doctor-overall-banner status-${overall}`}>
              <div className="doctor-overall-left">
                <span className={`doctor-status-pill status-${overall}`}>
                  {overallStatusLabel(overall)}
                </span>
                <div className="doctor-overall-meta">
                  {report.summary ? (
                    <span className="doctor-overall-summary">{report.summary}</span>
                  ) : (
                    <span className="doctor-overall-summary">
                      {checks.length} diagnostic check{checks.length === 1 ? "" : "s"} evaluated
                    </span>
                  )}
                  {(report.active_profile_id || report.node_label || report.node_id || timestamp) && (
                    <span className="doctor-overall-sub">
                      {[
                        report.active_profile_id
                          ? `Profile: ${report.active_profile_id}${
                              typeof report.state_epoch === "number"
                                ? ` (epoch ${report.state_epoch})`
                                : ""
                            }`
                          : null,
                        report.node_label || report.node_id
                          ? `Node: ${report.node_label || report.node_id}`
                          : null,
                        timestamp || null,
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                    </span>
                  )}
                </div>
              </div>
              <div className="doctor-count-pills">
                <span className="doctor-sev-badge sev-pass">{passCount} pass</span>
                <span className="doctor-sev-badge sev-warn">{warnCount} warn</span>
                <span className="doctor-sev-badge sev-fail">{failCount} fail</span>
              </div>
            </div>

            {checks.length === 0 ? (
              <div className="doctor-empty-state">No diagnostic checks were returned in this report.</div>
            ) : (
              <div className="doctor-checks-list">
                {checks.map((check) => {
                  const nodeLabel = check.node || check.node_label || check.node_id;
                  return (
                    <div
                      key={`${check.id}:${nodeLabel ?? "cluster"}`}
                      className={`doctor-check-card sev-${check.severity}`}
                    >
                      <div className="doctor-check-head">
                        <div className="doctor-check-title-row">
                          <span className={`doctor-sev-badge sev-${check.severity}`}>
                            {severityBadgeLabel(check.severity)}
                          </span>
                          <span className="doctor-check-title">{formatCheckTitle(check)}</span>
                          {check.category && (
                            <span className="doctor-check-category">{check.category}</span>
                          )}
                        </div>
                        {nodeLabel && (
                          <span className="doctor-node-label" title={`Node: ${nodeLabel}`}>
                            {nodeLabel}
                          </span>
                        )}
                      </div>
                      <div className="doctor-check-summary">{check.summary}</div>
                      {check.remediation && (
                        <div className="doctor-check-remediation">
                          <strong>Remediation:</strong> {check.remediation}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </>
        )}
      </div>
    </div>
  );
};
