import React from "react";
import type { DesktopSnapshot, SubscriptionQuotasSnapshot } from "../types";
import {
  AnvilBrandMark,
  ChevronDownIcon,
  ExternalLinkIcon,
  IsoCubeIcon,
  PanelLeftIcon,
  PlusIcon,
  SearchIcon,
  SettingsIcon,
} from "./AnvilIcon";
import { pickCompactQuotaWindow } from "./QuotasModal";

interface SidebarProps {
  snapshot: DesktopSnapshot;
  collapsed: boolean;
  onToggleCollapse: () => void;
  onSelectChat: (destination: string) => void;
  onNewChat: () => void;
  onOpenSearch: () => void;
  onOpenConnections: (tab?: "connections" | "pair" | "preferences") => void;
  onOpenInbox: () => void;
  onOpenQuotas: () => void;
  onOpenGoals: () => void;
  onOpenPrompts: () => void;
  onOpenProductSpec: () => void;
  pendingSpecChanges: number;
  onOpenIsoStudio: () => void;
  onSelectProject: (projectId: string) => void;
  onSwitchRuntimeProfile: (profileId: string) => void;
}

function formatCompactQuota(quotas?: SubscriptionQuotasSnapshot | null): string {
  const subs = quotas?.subscriptions ?? [];
  if (subs.length === 0) return "Quotas & Nodes";
  const parts: string[] = [];
  for (const sub of subs) {
    const windows = sub.windows ?? [];
    if (sub.status !== "ok" || windows.length === 0) continue;
    const short =
      sub.provider === "google-ai-ultra"
        ? "G"
        : sub.provider === "antigravity-3p"
          ? "3P"
          : sub.provider === "google-ai-ultra-external"
            ? "EXT"
            : sub.provider === "openai-codex"
              ? "O"
              : sub.provider === "anthropic-claude"
                ? "C"
                : sub.provider.slice(0, 1).toUpperCase();
    const picked = pickCompactQuotaWindow(windows, 20);
    if (picked) {
      parts.push(
        `${short} ${Math.round(picked.window.remaining_percent)}%${picked.isLowBurst ? " (5h!)" : ""}`
      );
    } else {
      parts.push(`${short} ✓`);
    }
  }
  return parts.length > 0 ? `Quota · ${parts.join(" · ")}` : "Quotas & Nodes";
}

function formatRelativeTime(iso: string): string {
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return "";
  const diffSec = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (diffSec < 60) return "now";
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h`;
  return `${Math.floor(diffSec / 86400)}d`;
}

export const Sidebar: React.FC<SidebarProps> = ({
  snapshot,
  collapsed,
  onToggleCollapse,
  onSelectChat,
  onNewChat,
  onOpenSearch,
  onOpenConnections,
  onOpenInbox,
  onOpenQuotas,
  onOpenGoals,
  onOpenPrompts,
  onOpenProductSpec,
  pendingSpecChanges,
  onOpenIsoStudio,
  onSelectProject,
  onSwitchRuntimeProfile,
}) => {
  if (collapsed) return null;

  const activeProfile = snapshot.profiles.find((p) => p.id === snapshot.active_profile_id);
  const nodeLabel = snapshot.health?.node.label || activeProfile?.name || "Local Daemon";
  const roleLabel =
    snapshot.health?.role.role === "leader"
      ? "Leader"
      : snapshot.health?.role.role === "follower"
        ? "Follower"
        : snapshot.connection_phase === "connected"
          ? "Online"
          : snapshot.connection_phase === "auth_failed"
            ? "Pair Needed"
            : snapshot.connection_phase === "reconnecting" ||
                snapshot.connection_phase === "connecting"
              ? "Connecting"
              : "Offline";

  const connTone =
    snapshot.connection_phase === "connected"
      ? "online"
      : snapshot.connection_phase === "auth_failed"
        ? "attention"
        : snapshot.connection_phase === "reconnecting" ||
            snapshot.connection_phase === "connecting"
          ? "connecting"
          : "offline";

  const needsCount = snapshot.attention.total_attention_count;
  const activeRunProjectIds = new Set(
    snapshot.active_runs.filter((r) => r.is_active).map((r) => r.project_id)
  );
  const runtimeProfiles = snapshot.profile_catalog?.profiles ?? [];
  const activeRuntimeProfileName =
    snapshot.health?.active_profile_name ||
    runtimeProfiles.find(
      (p) => (p.id ?? p.profile_id) === snapshot.profile_catalog?.active_profile_id
    )?.name ||
    "Main";

  return (
    <aside className="sidebar" aria-label="Navigation sidebar">
      <div className="sidebar-top">
        <div className="brand-row">
          <div className="brand-lockup">
            <AnvilBrandMark size={26} />
            <span className="brand-name">Anvil Agents</span>
          </div>
          <button
            type="button"
            className="icon-btn"
            onClick={onToggleCollapse}
            title="Collapse sidebar (Ctrl+B)"
            aria-label="Collapse sidebar"
          >
            <PanelLeftIcon size={15} />
          </button>
        </div>

        <button
          type="button"
          className={`conn-switcher-pill tone-${connTone}`}
          onClick={() => onOpenConnections("connections")}
          title={`Connected target: ${activeProfile?.base_url ?? ""}\nClick to switch peer or pair`}
        >
          <span className={`conn-dot tone-${connTone}`} />
          <span className="conn-pill-text">
            {nodeLabel} · {roleLabel}
          </span>
          <ChevronDownIcon size={13} className="conn-chevron" />
        </button>

        <div className="sidebar-action-row">
          <button
            type="button"
            className="new-chat-btn"
            onClick={onNewChat}
            title="Start a fresh chat stack (Ctrl+N)"
          >
            <PlusIcon size={14} />
            <span>New Chat</span>
          </button>
          <button
            type="button"
            className="search-trigger-btn"
            onClick={onOpenSearch}
            title="Search chat archive & jump (Ctrl+K)"
            aria-label="Search archive"
          >
            <SearchIcon size={14} />
          </button>
        </div>
      </div>

      {needsCount > 0 && (
        <button
          type="button"
          className="needs-you-banner"
          onClick={onOpenInbox}
          title="Open Execution Inbox — swiftly triage everything needing your attention (Ctrl+I)"
        >
          <span className="needs-you-dot" />
          <span className="needs-you-label">
            Inbox · {needsCount} needs you
            {(snapshot.attention.critical_attention_count ?? 0) > 0
              ? ` (${snapshot.attention.critical_attention_count} critical)`
              : ""}
          </span>
        </button>
      )}

      <div className="sidebar-scroll">
        <div className="sidebar-section">
          <div className="sidebar-section-title">Chats</div>
          {snapshot.chats.length === 0 ? (
            <div className="sidebar-empty">
              {snapshot.connection_phase === "connected"
                ? "No chats yet — send a message."
                : "Connect to a daemon to load chats."}
            </div>
          ) : (
            <ul className="chat-list">
              {snapshot.chats.map((chat) => {
                const isActive = chat.destination === snapshot.active_destination;
                const unread = snapshot.unread_by_destination[chat.destination] ?? 0;
                const pendingInChat = snapshot.pending_replies.filter(
                  (p) => p.destination === chat.destination
                ).length;

                return (
                  <li key={chat.destination}>
                    <button
                      type="button"
                      className={`chat-list-item ${isActive ? "active" : ""}`}
                      onClick={() => onSelectChat(chat.destination)}
                    >
                      <div className="chat-list-row-top">
                        <span className="chat-list-title-wrap">
                          {isActive && <span className="chat-active-dot" />}
                          <span className="chat-list-title">{chat.title}</span>
                        </span>
                        <span className="chat-list-time">
                          {formatRelativeTime(chat.updated_at)}
                        </span>
                      </div>
                      {(chat.last_preview || pendingInChat > 0 || unread > 0) && (
                        <div className="chat-list-row-sub">
                          <span className="chat-list-preview">
                            {chat.last_preview || "Empty chat"}
                          </span>
                          {pendingInChat > 0 ? (
                            <span className="badge-pill amber">{pendingInChat}</span>
                          ) : unread > 0 ? (
                            <span className="badge-pill emerald">{unread}</span>
                          ) : null}
                        </div>
                      )}
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
        </div>

        {snapshot.projects.length > 0 && (
          <div className="sidebar-section">
            <div className="sidebar-section-title">Projects</div>
            <ul className="sidebar-project-list">
              {snapshot.projects.map((p, idx) => {
                const isRunning = activeRunProjectIds.has(p.project_id);
                const online = p.host_status.status !== "host_offline";
                const rank = p.focus_rank ?? idx + 1;
                const locked = p.machine_locked !== false;
                return (
                  <li key={p.project_id}>
                    <button
                      type="button"
                      className="sidebar-project-item"
                      onClick={() => onSelectProject(p.project_id)}
                      title={`${p.summary || p.project_id}\nFocus #${rank} · ${locked ? "Machine locked" : "Dual-node unlocked"}${p.builder_paused ? " · PAUSED" : ""}`}
                    >
                      <span
                        className={`proj-dot ${
                          !online ? "offline" : isRunning ? "running" : "online"
                        }`}
                      />
                      <span
                        style={{
                          fontSize: 10,
                          fontWeight: 600,
                          opacity: p.focus_rank != null ? 0.9 : 0.45,
                          color: rank === 1 && !p.builder_paused ? "#38bdf8" : undefined,
                          minWidth: 18,
                          textAlign: "left",
                        }}
                      >
                        #{rank}
                      </span>
                      <span className="sidebar-project-name">{p.name}</span>
                      {p.builder_paused ? (
                        <span className="sidebar-project-meta" style={{ color: "#f59e0b" }}>
                          paused
                        </span>
                      ) : (
                        p.queued_count > 0 && (
                          <span className="sidebar-project-meta">{p.queued_count}q</span>
                        )
                      )}
                    </button>
                  </li>
                );
              })}
            </ul>
          </div>
        )}
      </div>

      <div className="sidebar-footer" style={{ flexWrap: "wrap", gap: 6 }}>
        <button
          type="button"
          className="footer-telemetry-btn"
          style={{ flexBasis: "100%" }}
          onClick={onOpenIsoStudio}
          title={`Launch Iso Studio in browser (${activeProfile?.resolved_studio_url || "http://127.0.0.1:4177/"}) · Ctrl+Shift+O`}
        >
          <div className="footer-profile-row" style={{ justifyContent: "space-between", width: "100%" }}>
            <span className="footer-profile-name" style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
              <IsoCubeIcon size={13} />
              <span>Iso Studio</span>
            </span>
            <span className="footer-quota-line" style={{ display: "inline-flex", alignItems: "center", gap: 4 }}>
              <span>Browser</span>
              <ExternalLinkIcon size={11} />
            </span>
          </div>
        </button>

        <button
          type="button"
          className="footer-telemetry-btn"
          style={{ flexBasis: "100%" }}
          onClick={onOpenPrompts}
          title="Inspect every LLM building's context pieces, exact origins, and verbatim system prompts"
        >
          <div className="footer-profile-row" style={{ justifyContent: "space-between", width: "100%" }}>
            <span className="footer-profile-name">Prompts &amp; Context</span>
            <span className="footer-quota-line">All System Prompts</span>
          </div>
        </button>

        <button
          type="button"
          className="footer-telemetry-btn"
          style={{ flexBasis: "100%" }}
          onClick={onOpenProductSpec}
          title="Read, create, or amend a project's docs/PRODUCT_SPEC.md"
        >
          <div className="footer-profile-row" style={{ justifyContent: "space-between", width: "100%" }}>
            <span className="footer-profile-name">Product Spec</span>
            <span className="footer-quota-line">
              {pendingSpecChanges > 0 ? `${pendingSpecChanges} to review` : "Read & amend"}
            </span>
          </div>
        </button>

        <button
          type="button"
          className="footer-telemetry-btn"
          style={{ flexBasis: "100%" }}
          onClick={onOpenGoals}
          title="Manage cross-project Global Goals, daily quota usage, and pre-flight veto runs"
        >
          {(() => {
            const ov = snapshot.goals_overview;
            const active = (ov?.goals ?? []).filter((g) => g.status === "active").length;
            const pending = (ov?.dispatches ?? []).filter(
              (d) => d.status === "pending_veto" || d.status === "awaiting_approval"
            ).length;
            return (
              <div className="footer-profile-row" style={{ justifyContent: "space-between", width: "100%" }}>
                <span className="footer-profile-name">Global Goals</span>
                <span className="footer-quota-line">
                  {pending > 0
                    ? `⏱ ${pending} pending veto`
                    : active > 0
                    ? `${active} active`
                    : "Goal Director"}
                </span>
              </div>
            );
          })()}
        </button>

        <button
          type="button"
          className="footer-telemetry-btn"
          onClick={onOpenQuotas}
          title="Inspect subscription quotas & cluster node resources"
        >
          <div className="footer-profile-row">
            {runtimeProfiles.length > 1 ? (
              <select
                className="inline-profile-select"
                value={snapshot.profile_catalog?.active_profile_id ?? ""}
                onClick={(e) => e.stopPropagation()}
                onChange={(e) => {
                  e.stopPropagation();
                  onSwitchRuntimeProfile(e.target.value);
                }}
                aria-label="Switch runtime profile"
              >
                {runtimeProfiles.map((rp) => {
                  const rid = rp.id ?? rp.profile_id ?? "";
                  return (
                    <option key={rid} value={rid}>
                      Profile: {rp.name}
                    </option>
                  );
                })}
              </select>
            ) : (
              <span className="footer-profile-name">{activeRuntimeProfileName}</span>
            )}
          </div>
          <div className="footer-quota-line">{formatCompactQuota(snapshot.quotas)}</div>
        </button>

        <button
          type="button"
          className="icon-btn footer-settings-btn"
          onClick={() => onOpenConnections("preferences")}
          title="Connections, Pairing & Preferences (Ctrl+,)"
          aria-label="Settings and connections"
        >
          <SettingsIcon size={15} />
        </button>
      </div>
    </aside>
  );
};
