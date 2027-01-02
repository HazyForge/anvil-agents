(() => {
  const app = window.__anvilMobile;
  if (!app) return;
  const {
    $,
    DEST,
    state,
    hooks,
    clearCreds,
    setView,
    setPhase,
    apiGet,
    escapeHtml,
    renderMarkdown,
    renderQuestionPromptNode,
    updateChatNoticesBarVisibility,
    apiPostJson,
    openHandoffModal,
    hydrateAndConnect,
    sendOptimistic,
    callMobileRpc,
  } = app;

  function updateAsideHeaderBadge() {
    const badge = $("aside-count-badge");
    if (!badge) return;
    const n = state.asideThreads.length;
    badge.textContent = String(n);
    badge.style.display = n > 0 ? "inline-block" : "none";
  }

  async function loadMobileAsides() {
    try {
      const data = await callMobileRpc("list_chat_asides", { destination: DEST, limit: 40 });
      state.asideThreads = Array.isArray(data?.threads) ? data.threads : [];
      if (state.activeAsideThreadId && !state.asideThreads.some((t) => t.thread_id === state.activeAsideThreadId)) {
        state.activeAsideThreadId = state.asideThreads[0]?.thread_id || null;
      }
      updateAsideHeaderBadge();
      if ($("aside-backdrop").classList.contains("show")) renderMobileAside();
    } catch {}
  }

  function openMobileAside(anchor) {
    $("pending-backdrop")?.classList.remove("show");
    const nextAnchor = anchor || { kind: "chat" };
    state.asideAnchor = nextAnchor;
    const matched = state.asideThreads.find((t) => {
      if (nextAnchor.prompt_id && t.anchor?.prompt_id === nextAnchor.prompt_id) return true;
      if (nextAnchor.entry_id && t.anchor?.entry_id === nextAnchor.entry_id) return true;
      if (nextAnchor.message_id && t.anchor?.message_id === nextAnchor.message_id) return true;
      return false;
    });
    if (matched) {
      state.activeAsideThreadId = matched.thread_id;
    } else if (nextAnchor.kind !== "chat") {
      state.activeAsideThreadId = null;
    } else if (!state.activeAsideThreadId && state.asideThreads.length > 0) {
      state.activeAsideThreadId = state.asideThreads[0].thread_id;
    }
    $("aside-error").style.display = "none";
    $("aside-backdrop").classList.add("show");
    renderMobileAside();
    setTimeout(() => { try { $("aside-input").focus(); } catch {} }, 60);
  }

  function renderMobileAside() {
    const thread = state.asideThreads.find((t) => t.thread_id === state.activeAsideThreadId) || null;
    const effAnchor = (thread && thread.anchor) || state.asideAnchor || { kind: "chat" };
    $("aside-clear-btn").style.display = thread ? "inline-block" : "none";

    const bar = $("aside-thread-bar");
    const sel = $("aside-thread-select");
    if (state.asideThreads.length > 0) {
      bar.style.display = "block";
      sel.innerHTML = "";
      const newOpt = document.createElement("option");
      newOpt.value = "";
      newOpt.textContent = effAnchor.kind !== "chat" && !thread
        ? `New Aside · ${effAnchor.title || effAnchor.project_id || effAnchor.kind}`
        : "New General Chat Aside";
      sel.appendChild(newOpt);
      for (const t of state.asideThreads) {
        const opt = document.createElement("option");
        opt.value = t.thread_id;
        const lbl = (t.anchor?.title || t.anchor?.project_id || "General Chat Aside").slice(0, 44);
        opt.textContent = `${lbl} (${(t.turns || []).length})`;
        sel.appendChild(opt);
      }
      sel.value = thread ? thread.thread_id : "";
    } else {
      bar.style.display = "none";
    }

    const anchorBox = $("aside-anchor-box");
    if (effAnchor && effAnchor.kind && effAnchor.kind !== "chat") {
      anchorBox.style.display = "block";
      const head = `<strong>${escapeHtml(String(effAnchor.kind).toUpperCase())}</strong>`
        + (effAnchor.project_id ? ` · <code>${escapeHtml(effAnchor.project_id)}</code>` : "")
        + (effAnchor.title ? ` · ${escapeHtml(effAnchor.title)}` : "");
      const exc = effAnchor.excerpt
        ? `<div class="aside-anchor-excerpt">${escapeHtml(effAnchor.excerpt)}</div>`
        : "";
      anchorBox.innerHTML = head + exc;
    } else {
      anchorBox.style.display = "none";
    }

    const body = $("aside-body");
    body.innerHTML = "";
    const turns = (thread && Array.isArray(thread.turns)) ? thread.turns : [];
    if (turns.length === 0 && !state.asideBusy) {
      const intro = document.createElement("div");
      intro.style.cssText = "font-size:13px;color:var(--muted);line-height:1.45;";
      intro.textContent = "Ask anything about this chat, a card, quotas, conflicts, or how Anvil's code works. I inspect live cluster state, git, and source files read-only without touching main chat.";
      body.appendChild(intro);
      const starters = effAnchor.kind === "question"
        ? [
            "What is this actually asking and why?",
            "Check live quotas & code — is this recommendation right?",
            "What happens if I unlock it with an xhigh coding floor?",
          ]
        : [
            "Explain what's happening here from live state & code",
            "Check live quotas, active runs, and any inbox blockers",
            "What's the cleanest reply to send in main chat?",
          ];
      const list = document.createElement("div");
      list.className = "aside-starters";
      for (const s of starters) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "aside-starter";
        b.textContent = s;
        b.onclick = () => sendMobileAside(s);
        list.appendChild(b);
      }
      body.appendChild(list);
    } else {
      for (const t of turns) {
        const el = document.createElement("div");
        el.className = "aside-turn " + (t.role === "user" ? "user" : "assistant");
        const meta = document.createElement("div");
        meta.className = "aside-turn-meta";
        const who = document.createElement("span");
        who.className = "aside-turn-author";
        who.textContent = t.role === "user" ? "You" : "Aside Advisor";
        meta.appendChild(who);
        if (t.model) {
          const mSpan = document.createElement("span");
          mSpan.textContent = t.model;
          meta.appendChild(mSpan);
        }
        if (t.duration_ms > 0) {
          const dSpan = document.createElement("span");
          dSpan.textContent = (t.duration_ms / 1000).toFixed(1) + "s";
          meta.appendChild(dSpan);
        }
        el.appendChild(meta);

        const content = document.createElement("div");
        if (t.role === "assistant") {
          content.className = "md";
          content.innerHTML = renderMarkdown(t.content || "");
        } else {
          content.textContent = t.content || "";
        }
        el.appendChild(content);

        if (t.role === "assistant") {
          if (Array.isArray(t.inspected_sources) && t.inspected_sources.length > 0) {
            const srcs = document.createElement("div");
            srcs.className = "aside-sources";
            for (const src of t.inspected_sources.slice(0, 6)) {
              const pill = document.createElement("span");
              pill.className = "aside-src-pill";
              pill.textContent = src;
              srcs.appendChild(pill);
            }
            el.appendChild(srcs);
          }
          const useBtn = document.createElement("button");
          useBtn.type = "button";
          useBtn.className = "aside-use-btn";
          useBtn.textContent = "Use in Main Chat";
          useBtn.onclick = () => {
            const inp = $("msg-input");
            inp.value = inp.value.trim() ? `${inp.value}\n\n${t.content}` : t.content;
            inp.dispatchEvent(new Event("input"));
            $("aside-backdrop").classList.remove("show");
            inp.focus();
          };
          el.appendChild(useBtn);
        }
        body.appendChild(el);
      }
      if (state.asideBusy) {
        const wait = document.createElement("div");
        wait.className = "aside-turn assistant";
        wait.innerHTML = `<div class="aside-turn-meta"><span class="aside-turn-author">Aside Advisor</span></div><div style="color:var(--muted);font-style:italic;">Inspecting live cluster state &amp; codebase…</div>`;
        body.appendChild(wait);
      }
    }
    body.scrollTop = body.scrollHeight;
  }

  async function sendMobileAside(rawText) {
    const inp = $("aside-input");
    const text = String(rawText != null ? rawText : inp.value).trim();
    if (!text || state.asideBusy) return;
    if (rawText == null) {
      inp.value = "";
      inp.style.height = "auto";
    }
    state.asideBusy = true;
    $("aside-send").disabled = true;
    $("aside-error").style.display = "none";
    renderMobileAside();
    try {
      const thread = state.asideThreads.find((t) => t.thread_id === state.activeAsideThreadId) || null;
      const data = await callMobileRpc("send_chat_aside", {
        destination: DEST,
        thread_id: thread ? thread.thread_id : null,
        anchor: (thread && thread.anchor) || state.asideAnchor || { kind: "chat" },
        message: text,
      });
      const updated = data && data.thread ? data.thread : data;
      if (updated && updated.thread_id) {
        state.asideThreads = [
          updated,
          ...state.asideThreads.filter((t) => t.thread_id !== updated.thread_id),
        ];
        state.activeAsideThreadId = updated.thread_id;
        updateAsideHeaderBadge();
      }
    } catch (err) {
      const errEl = $("aside-error");
      errEl.textContent = String(err.message || err);
      errEl.style.display = "block";
      if (rawText == null) inp.value = text;
    } finally {
      state.asideBusy = false;
      $("aside-send").disabled = false;
      renderMobileAside();
    }
  }

  $("aside-btn").onclick = () => openMobileAside({ kind: "chat" });
  $("aside-close-btn").onclick = () => $("aside-backdrop").classList.remove("show");
  $("aside-backdrop").onclick = (e) => { if (e.target === $("aside-backdrop")) $("aside-backdrop").classList.remove("show"); };
  $("aside-new-btn").onclick = () => {
    state.activeAsideThreadId = null;
    state.asideAnchor = { kind: "chat" };
    renderMobileAside();
  };
  $("aside-clear-btn").onclick = async () => {
    if (!state.activeAsideThreadId || state.asideBusy) return;
    const tid = state.activeAsideThreadId;
    try {
      await callMobileRpc("clear_chat_aside", { thread_id: tid });
      state.asideThreads = state.asideThreads.filter((t) => t.thread_id !== tid);
      state.activeAsideThreadId = state.asideThreads[0]?.thread_id || null;
      updateAsideHeaderBadge();
      renderMobileAside();
    } catch (err) {
      $("aside-error").textContent = String(err.message || err);
      $("aside-error").style.display = "block";
    }
  };
  $("aside-thread-select").onchange = (e) => {
    const id = e.target.value || null;
    state.activeAsideThreadId = id;
    const found = state.asideThreads.find((t) => t.thread_id === id);
    if (found && found.anchor) state.asideAnchor = found.anchor;
    renderMobileAside();
  };
  $("aside-composer").onsubmit = (e) => { e.preventDefault(); sendMobileAside(); };
  $("aside-input").addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      sendMobileAside();
    }
  });

  // -------------------------------------------------------------------------
  // Mobile Web Reels Inbox + Direct Discuss (owning agent) + Aside Advisor
  // -------------------------------------------------------------------------
  const REELS_CATEGORIES = [
    { id: "all", label: "All" },
    { id: "question_awaiting_answer", label: "Questions" },
    { id: "blocked_agent", label: "Blocked" },
    { id: "failed_task", label: "Failed" },
    { id: "conflicting_change", label: "Conflicts" },
    { id: "decision_awaiting_approval", label: "Approvals" },
    { id: "completed_awaiting_inspection", label: "Review" },
    { id: "agent_waiting_resources", label: "Resources" },
  ];
  const PUSH_ACTION_CATEGORIES = new Set([
    "question_awaiting_answer",
    "blocked_agent",
    "failed_task",
    "conflicting_change",
    "decision_awaiting_approval",
  ]);
  let inboxRefreshDebounce = null;

  function scheduleInboxRefresh() {
    clearTimeout(inboxRefreshDebounce);
    inboxRefreshDebounce = setTimeout(() => { refreshExecutionInbox(); }, 350);
  }

  function showReelsToast(text, isError) {
    const el = $("reels-toast");
    if (!el) return;
    clearTimeout(state.inboxToastTimer);
    el.textContent = text;
    el.className = isError ? "err show" : "show";
    state.inboxToastTimer = setTimeout(() => { el.classList.remove("show"); }, 3400);
  }

  function catShortLabel(cat) {
    return (REELS_CATEGORIES.find((c) => c.id === cat) || {}).label || String(cat || "item").replace(/_/g, " ");
  }

  function formatRelAge(iso) {
    const ms = Date.parse(iso || "");
    if (!Number.isFinite(ms)) return "";
    const secs = Math.max(0, Math.floor((Date.now() - ms) / 1000));
    if (secs < 60) return "just now";
    if (secs < 3600) return `${Math.floor(secs / 60)}m ago`;
    if (secs < 86400) return `${Math.floor(secs / 3600)}h ago`;
    return `${Math.floor(secs / 86400)}d ago`;
  }

  function resolveDiscussTargetForPrompt(prompt) {
    const h = String(prompt?.harness || "").trim().toLowerCase();
    if (prompt?.source === "anvil_agent") {
      if (h === "quota_strategist" || h === "quota-strategist" || String(prompt.prompt_id || "").startsWith("qp-qs-")) {
        return { entityId: "quota_strategist", label: "Quota Strategist" };
      }
      if (h === "system_ops" || h === "system-ops") return { entityId: "system_ops", label: "System Ops" };
      if (h === "goal_director" || h === "goal-director") return { entityId: "goal_director", label: "Goal Director" };
      if (h === "efficiency_architect" || h === "efficiency-architect" || String(prompt.prompt_id || "").startsWith("qp-eff-")) {
        return { entityId: "efficiency_architect", label: "Efficiency Architect" };
      }
      if (h === "inbox_steward" || h === "inbox-steward") return { entityId: "inbox_steward", label: "Inbox Steward" };
    }
    if (prompt?.project_id) return { entityId: `project_manager:${prompt.project_id}`, label: `${prompt.project_id} PM` };
    return { entityId: "system_ops", label: "System Ops" };
  }

  function resolveDiscussTargetForEntry(entry, synthesizedPrompt) {
    if (synthesizedPrompt) return resolveDiscussTargetForPrompt(synthesizedPrompt);
    if (entry.category === "decision_awaiting_approval") return { entityId: "goal_director", label: "Goal Director" };
    if (entry.category === "agent_waiting_resources" && !entry.project_id) return { entityId: "quota_strategist", label: "Quota Strategist" };
    if (entry.project_id) return { entityId: `project_manager:${entry.project_id}`, label: `${entry.project_id} PM` };
    return { entityId: "system_ops", label: "System Ops" };
  }

  function synthesizePromptFromInboxEntry(entry) {
    const md = entry.metadata || {};
    const answerAct = (entry.actions || []).find((a) => a.kind === "answer_question");
    if (entry.category !== "question_awaiting_answer" || !answerAct) return null;
    const promptId = String(md.prompt_id || answerAct.payload?.prompt_id || "").trim() || String(entry.id || "").replace(/^question:/, "");
    if (!promptId) return null;
    const matched = (state.pendingReplies || []).find((pr) => pr.question_prompt?.prompt_id === promptId);
    if (matched?.question_prompt && matched.question_prompt.status === "pending") return matched.question_prompt;
    const rawQs = Array.isArray(md.questions) ? md.questions : [];
    const questions = rawQs.length > 0
      ? rawQs.map((q, idx) => ({
          id: q?.id || `q${idx + 1}`,
          header: q?.header || null,
          question: q?.question || entry.summary || "",
          options: Array.isArray(q?.options) ? q.options.map((o) => ({
            label: String(o?.label || o?.id || ""),
            description: o?.description || null,
            recommended: Boolean(o?.recommended),
          })).filter((o) => o.label) : [],
          multi_select: Boolean(q?.multi_select || q?.allow_multiple),
          allow_other: q?.allow_other === undefined ? true : Boolean(q.allow_other),
          is_secret: Boolean(q?.is_secret),
        }))
      : [{ id: "q1", header: null, question: entry.summary || "", options: [], multi_select: false, allow_other: true, is_secret: false }];
    return {
      prompt_id: promptId,
      source: md.source === "builder_harness" ? "builder_harness" : "anvil_agent",
      title: entry.title,
      summary: entry.detail || null,
      project_id: entry.project_id || null,
      harness: md.harness || null,
      destination: md.destination || answerAct.payload?.destination || DEST,
      questions,
      status: "pending",
      answers: [],
    };
  }

  function applyExecutionInbox(inbox) {
    state.inbox = inbox;
    const entries = inbox?.entries || [];
    const total = Number(inbox?.total_count ?? entries.length) || 0;
    const badge = $("tab-inbox-badge");
    if (badge) {
      badge.textContent = String(total);
      badge.style.display = total > 0 ? "inline-block" : "none";
    }
    const banner = $("chat-inbox-banner");
    if (banner) {
      $("chat-inbox-banner-text").textContent = `${total} Inbox`;
      banner.classList.toggle("show", total > 0);
    }
    if (typeof updateChatNoticesBarVisibility === "function") {
      updateChatNoticesBarVisibility();
    }

    // Optional browser notification fallback for newly arrived action-needed items
    const keys = entries.map((e) => `${e.id}::${e.fingerprint || e.title}`);
    if (!state.hasSeededInboxNotifs) {
      state.hasSeededInboxNotifs = true;
      keys.forEach((k) => state.notifiedInboxKeys.add(k));
    } else if (typeof Notification !== "undefined" && Notification.permission === "granted") {
      const fresh = [];
      for (const e of entries) {
        const k = `${e.id}::${e.fingerprint || e.title}`;
        if (state.notifiedInboxKeys.has(k)) continue;
        state.notifiedInboxKeys.add(k);
        if (PUSH_ACTION_CATEGORIES.has(e.category)) fresh.push(e);
      }
      if (fresh.length > 0 && (document.hidden || state.activeSurface !== "inbox")) {
        const top = fresh[0];
        const title = fresh.length === 1
          ? `${catShortLabel(top.category)}${top.project_id ? ` · ${top.project_id}` : ""}`
          : `${fresh.length} Inbox Items Need You`;
        const body = fresh.length === 1
          ? `${top.title} — ${top.summary}`
          : fresh.slice(0, 3).map((x) => x.title).join(" · ");
        try {
          const n = new Notification(title, { body, tag: "anvil-inbox" });
          n.onclick = () => {
            window.focus();
            state.inboxFocusedEntryId = top.id;
            setView("inbox");
          };
        } catch {}
      }
    }

    if (state.activeSurface === "inbox") {
      renderInboxReels();
    }
  }

  async function refreshExecutionInbox() {
    try {
      const res = await apiGet("/v1/inbox");
      if (res && res.inbox) applyExecutionInbox(res.inbox);
    } catch {}
  }

  async function executeMobileInboxAction(entry, action, note) {
    if (state.inboxBusyId === entry.id) return;
    state.inboxBusyId = entry.id;
    const p = action.payload || {};
    try {
      let msg = "Done.";
      switch (action.kind) {
        case "approve_work":
          await callMobileRpc("acknowledge_work_review", {
            project_id: p.project_id || entry.project_id,
            work_item_id: p.work_item_id || entry.work_item_id,
            accepted: true,
            note: note || "Acknowledged from Mobile Reels",
          });
          msg = `Acknowledged ${p.work_item_id || entry.work_item_id}.`;
          break;
        case "approve_bundle": {
          const items = Array.isArray(p.items) ? p.items : [];
          let n = 0;
          for (const it of items) {
            if (!it?.project_id || !it?.work_item_id) continue;
            await callMobileRpc("acknowledge_work_review", {
              project_id: it.project_id,
              work_item_id: it.work_item_id,
              accepted: true,
              note: "Bundle acknowledged from Mobile Reels",
            });
            n += 1;
          }
          msg = `Acknowledged ${n} bundled item${n === 1 ? "" : "s"}.`;
          break;
        }
        case "reopen_work":
          await callMobileRpc("reopen_work", {
            project_id: p.project_id || entry.project_id,
            work_item_id: p.work_item_id || entry.work_item_id,
            reason: note || "Evidence did not satisfy original request",
          });
          msg = `Reopened ${p.work_item_id || entry.work_item_id}.`;
          break;
        case "cancel_work":
          await callMobileRpc("cancel_work", {
            project_id: p.project_id || entry.project_id,
            work_item_id: p.work_item_id || entry.work_item_id || null,
            reason: "Cancelled from Mobile Reels",
          });
          msg = "Work item cancelled.";
          break;
        case "dismiss_inbox_entry":
          await callMobileRpc("dismiss_inbox_entry", {
            entry_id: p.entry_id || entry.id,
            fingerprint: p.fingerprint || (typeof p.snooze_secs === "number" ? null : entry.fingerprint || null),
            snooze_secs: typeof p.snooze_secs === "number" ? p.snooze_secs : null,
          });
          msg = p.dismiss_label
            ? String(p.dismiss_label)
            : p.snooze_secs
              ? `Snoozed for ${Math.max(1, Math.round(p.snooze_secs / 3600))}h.`
              : "Dismissed.";
          break;
        case "dismiss_bundle": {
          const ids = Array.isArray(p.entry_ids) ? p.entry_ids : [];
          for (const eid of ids) {
            await callMobileRpc("dismiss_inbox_entry", { entry_id: String(eid), fingerprint: null, snooze_secs: null });
          }
          msg = `Dismissed ${ids.length} bundled item${ids.length === 1 ? "" : "s"}.`;
          break;
        }
        case "unbundle_entries": {
          const ids = Array.isArray(p.entry_ids) ? p.entry_ids : [];
          for (const eid of ids) {
            await callMobileRpc("restore_inbox_curation", { entry_id: String(eid) });
          }
          msg = `Expanded ${ids.length} bundled item${ids.length === 1 ? "" : "s"}.`;
          break;
        }
        case "resolve_pending_reply":
          await callMobileRpc("resolve_pending_reply", { message_id: p.message_id || entry.metadata?.message_id || "" });
          msg = "Marked resolved.";
          break;
        case "retry_message":
          await callMobileRpc("retry_message_processing", {
            message_id: p.message_id || entry.metadata?.message_id || "",
            destination: p.destination || entry.metadata?.destination || DEST,
          });
          msg = "Retry requested.";
          break;
        case "resume_checkpoint":
          await callMobileRpc("resume_from_checkpoint", {
            checkpoint_id: p.checkpoint_id || "",
            extra_instructions: "Resumed from Mobile Reels",
          });
          msg = "Checkpoint resumed.";
          break;
        case "resolve_conflict":
          await callMobileRpc("resolve_workspace_sync_conflict", {
            conflict_id: p.conflict_id || "",
            resolution: p.resolution || "keep_destination",
          });
          msg = "Conflict resolved.";
          break;
        case "reconcile_cluster":
          await callMobileRpc("reconcile_cluster", {
            strategy: p.strategy === "acknowledge_local" ? "acknowledge" : (p.strategy || "backup_and_adopt_leader"),
          });
          msg = "Cluster reconciled.";
          break;
        case "approve_goal_dispatch":
          await callMobileRpc("execute_goal_dispatch_now", { dispatch_id: p.dispatch_id || "" });
          msg = "Goal dispatch approved.";
          break;
        case "veto_goal_dispatch":
          await callMobileRpc("veto_goal_dispatch", { dispatch_id: p.dispatch_id || "", reason: "Vetoed from Mobile Reels" });
          msg = "Goal dispatch vetoed.";
          break;
        case "unpause_builder":
          await callMobileRpc("set_builder_paused", { project_id: p.project_id || entry.project_id, paused: false });
          msg = `Resumed builder on ${p.project_id || entry.project_id}.`;
          break;
        case "trigger_feeder":
          await callMobileRpc("trigger_feeder", { project_id: p.project_id || entry.project_id });
          msg = `Nudged PM on ${p.project_id || entry.project_id}.`;
          break;
        case "complete_browser_handoff":
          await callMobileRpc("complete_browser_handoff", {
            session_id: p.session_id || entry.metadata?.session_id || "",
            note: "Completed from Mobile Reels",
          });
          msg = "Browser handoff completed.";
          break;
        case "close_browser_handoff":
          await callMobileRpc("close_browser_handoff", { session_id: p.session_id || entry.metadata?.session_id || "" });
          msg = "Browser handoff closed.";
          break;
        case "open_browser_handoff": {
          const sid = p.session_id || entry.metadata?.session_id;
          if (sid && state.handoffs.has(sid)) {
            openHandoffModal(sid);
            return;
          }
          showReelsToast("Handoff session no longer active.", true);
          return;
        }
        case "ask_ops_disk_cleanup": {
          const nl = p.node_label || "local";
          await sendOptimistic(`Please run safe regenerable disk cache & untouched target/ cleanup on ${nl} and report before/after free GiB.`);
          await callMobileRpc("dismiss_inbox_entry", { entry_id: entry.id, fingerprint: null, snooze_secs: 7200 });
          msg = `Asked System Ops for cleanup on ${nl}.`;
          break;
        }
        default:
          showReelsToast(`Action '${action.kind}' is available in Desktop/Studio.`, true);
          return;
      }
      state.inboxAddressedCount += 1;
      showReelsToast(msg);
      await refreshExecutionInbox();
    } catch (err) {
      showReelsToast(String(err.message || err), true);
    } finally {
      state.inboxBusyId = null;
    }
  }

  function updateReelsPositionBadge() {
    const scroller = $("reels-scroller");
    const slides = scroller ? scroller.querySelectorAll(".reel-slide") : [];
    const posEl = $("reels-pos");
    if (!posEl) return;
    if (!slides.length) {
      posEl.style.display = "none";
      return;
    }
    const h = scroller.clientHeight || 1;
    const idx = Math.max(0, Math.min(slides.length - 1, Math.round(scroller.scrollTop / h)));
    posEl.textContent = `${idx + 1}/${slides.length}`;
    posEl.style.display = "inline-block";
  }

  function renderInboxReels() {
    const allEntries = state.inbox?.entries || [];
    const curated = state.inbox?.curated_entries || [];
    const filtered = state.inboxFilter === "all"
      ? allEntries
      : allEntries.filter((e) => e.category === state.inboxFilter);

    const clearedEl = $("reels-cleared");
    if (clearedEl) {
      clearedEl.textContent = `✓ ${state.inboxAddressedCount}`;
      clearedEl.style.display = state.inboxAddressedCount > 0 ? "inline-block" : "none";
    }
    const curBtn = $("reels-curated-btn");
    if (curBtn) {
      curBtn.textContent = `✦ ${curated.length}`;
      curBtn.style.display = curated.length > 0 ? "inline-block" : "none";
    }
    const notifyBtn = $("reels-notify-btn");
    if (notifyBtn) {
      const on = typeof Notification !== "undefined" && Notification.permission === "granted";
      notifyBtn.classList.toggle("active", on);
      notifyBtn.textContent = on ? "🔔 On" : "🔔";
    }

    // Filter pills
    const filterBar = $("reels-filters");
    filterBar.innerHTML = "";
    for (const cat of REELS_CATEGORIES) {
      const cnt = cat.id === "all" ? allEntries.length : allEntries.filter((e) => e.category === cat.id).length;
      if (cat.id !== "all" && cnt === 0 && state.inboxFilter !== cat.id) continue;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "reels-filter-pill" + (state.inboxFilter === cat.id ? " active" : "");
      btn.textContent = cnt > 0 ? `${cat.label} (${cnt})` : cat.label;
      btn.onclick = () => {
        state.inboxFilter = cat.id;
        renderInboxReels();
      };
      filterBar.appendChild(btn);
    }

    const scroller = $("reels-scroller");
    const prevTop = scroller.scrollTop;
    scroller.innerHTML = "";

    if (!filtered.length) {
      const z = document.createElement("div");
      z.className = "reels-zero";
      z.innerHTML = `
        <div class="reels-zero-icon">✓</div>
        <div style="font-size:20px;font-weight:800;">${state.inboxFilter === "all" ? "Inbox Zero" : "Category Clear"}</div>
        <div style="font-size:13.5px;color:var(--muted);max-width:290px;">
          ${state.inboxAddressedCount > 0
            ? `You addressed ${state.inboxAddressedCount} item${state.inboxAddressedCount === 1 ? "" : "s"} this session.`
            : "Nothing across your cluster needs your attention right now."}
        </div>
      `;
      if (state.inboxFilter !== "all" && allEntries.length > 0) {
        const showAll = document.createElement("button");
        showAll.type = "button";
        showAll.className = "primary-btn";
        showAll.textContent = `Show All (${allEntries.length})`;
        showAll.onclick = () => { state.inboxFilter = "all"; renderInboxReels(); };
        z.appendChild(showAll);
      }
      scroller.appendChild(z);
      updateReelsPositionBadge();
      return;
    }

    filtered.forEach((entry, idx) => {
      const slide = document.createElement("div");
      slide.className = `reel-slide sev-${entry.severity || "normal"}`;
      slide.dataset.entryId = entry.id;

      const card = document.createElement("div");
      card.className = "reel-card";

      // Badges
      const brief = entry.operator_brief || null;
      const attnLevel = brief?.attention_level || "";
      const attnDot = attnLevel === "informational" ? "🟢" : attnLevel === "review_recommended" ? "🟠" : attnLevel === "decision_required" ? "🔴" : "";
      const attnText = attnLevel === "informational" ? "Informational" : attnLevel === "review_recommended" ? "Review recommended" : attnLevel === "decision_required" ? "Decision required" : "";
      const badges = document.createElement("div");
      badges.className = "reel-badges";
      badges.innerHTML = `
        ${brief ? `<span class="reel-attn ${escapeHtml(attnLevel)}">${attnDot} ${escapeHtml(attnText)}</span>` : `<span class="reel-sev ${escapeHtml(entry.severity || "normal")}">${escapeHtml(entry.severity || "normal")}</span>`}
        <span class="reel-cat">${escapeHtml(catShortLabel(entry.category))}</span>
        ${(entry.bundled_entry_ids || []).length > 0 ? `<span class="reel-steward">Bundle · ${entry.bundled_entry_ids.length}</span>` : ""}
        ${(entry.superseded_entry_ids || []).length > 0 ? `<span class="reel-steward">Merged +${entry.superseded_entry_ids.length}</span>` : ""}
        <span class="reel-age">${escapeHtml(formatRelAge(entry.created_at))}</span>
      `;
      card.appendChild(badges);

      if (entry.project_id) {
        const proj = document.createElement("div");
        proj.className = "reel-proj";
        const projDisplay = (entry.metadata && entry.metadata.project_name) || entry.project_id;
        proj.textContent = entry.category === "completed_awaiting_inspection"
          ? `${projDisplay} · Completed`
          : (entry.work_item_id ? `${projDisplay} · ${entry.work_item_id}` : projDisplay);
        card.appendChild(proj);
      }

      const title = document.createElement("div");
      title.className = "reel-title";
      title.textContent = (brief && brief.headline) || entry.title || entry.id;
      card.appendChild(title);

      const prompt = synthesizePromptFromInboxEntry(entry);
      const isPendingReply = !prompt && String(entry.id || "").startsWith("pending_reply:");

      if (!prompt && brief) {
        const bWrap = document.createElement("div");
        bWrap.className = "reel-brief";
        const addSec = (label, text) => {
          if (!text) return;
          const sec = document.createElement("div");
          sec.className = "reel-brief-section";
          sec.innerHTML = `<div class="reel-brief-label">${escapeHtml(label)}</div><div class="reel-brief-text">${escapeHtml(text)}</div>`;
          bWrap.appendChild(sec);
        };
        addSec("What was done?", brief.what_was_done);
        addSec("Why does it matter?", brief.why_it_matters);
        if (Array.isArray(brief.results) && brief.results.length) {
          const sec = document.createElement("div");
          sec.className = "reel-brief-section";
          sec.innerHTML = `<div class="reel-brief-label">Results</div>`;
          const ul = document.createElement("ul");
          ul.className = "reel-brief-list";
          brief.results.forEach((r) => {
            const li = document.createElement("li");
            li.innerHTML = `<span>✅</span><span>${escapeHtml(r)}</span>`;
            ul.appendChild(li);
          });
          sec.appendChild(ul);
          bWrap.appendChild(sec);
        }
        if (Array.isArray(brief.risks) && brief.risks.length) {
          const sec = document.createElement("div");
          sec.className = "reel-brief-section";
          sec.innerHTML = `<div class="reel-brief-label">Risks &amp; Caveats</div>`;
          const ul = document.createElement("ul");
          ul.className = "reel-brief-list risks";
          brief.risks.forEach((r) => {
            const li = document.createElement("li");
            li.innerHTML = `<span>⚠️</span><span>${escapeHtml(r)}</span>`;
            ul.appendChild(li);
          });
          sec.appendChild(ul);
          bWrap.appendChild(sec);
        }
        if (brief.attention_reason) {
          const attSec = document.createElement("div");
          attSec.className = "reel-brief-section";
          attSec.innerHTML = `<div class="reel-brief-label">Requires your attention?</div><div class="reel-brief-attn-box ${escapeHtml(attnLevel)}">${attnDot} ${escapeHtml(brief.attention_reason)}</div>`;
          bWrap.appendChild(attSec);
        }
        addSec("What's next?", brief.whats_next);
        card.appendChild(bWrap);
      } else if (!prompt && entry.summary) {
        const sum = document.createElement("div");
        sum.className = "reel-summary";
        sum.textContent = entry.summary;
        card.appendChild(sum);
      }
      if (entry.curation_note) {
        const note = document.createElement("div");
        note.className = "reel-note";
        note.textContent = `✦ ${entry.curation_note}`;
        card.appendChild(note);
      }
      const techBody = (brief && brief.technical_details) || entry.detail || "";
      if (!prompt && techBody) {
        const det = document.createElement("details");
        const sm = document.createElement("summary");
        sm.style.cssText = "font-size:12px;color:var(--muted);cursor:pointer;font-weight:700;";
        sm.textContent = "Technical details";
        const body = document.createElement("div");
        body.className = "reel-detail-box";
        body.style.marginTop = "6px";
        body.style.fontFamily = "ui-monospace, SFMono-Regular, Menlo, monospace";
        body.textContent = techBody;
        det.appendChild(sm);
        det.appendChild(body);
        card.appendChild(det);
      }

      if (prompt) {
        card.appendChild(renderQuestionPromptNode(prompt));
      } else if (isPendingReply) {
        const md = entry.metadata || {};
        const mid = String(md.message_id || "").trim() || String(entry.id).replace(/^pending_reply:/, "");
        const choices = Array.isArray(md.choices) ? md.choices.map(String).filter(Boolean) : [];
        const acts = document.createElement("div");
        acts.className = "reel-actions";
        choices.forEach((choice, cIdx) => {
          const b = document.createElement("button");
          b.type = "button";
          b.className = "reel-act-btn" + (cIdx === 0 ? " primary" : "");
          b.textContent = choice;
          b.onclick = async () => {
            await sendOptimistic(choice);
            await callMobileRpc("resolve_pending_reply", { message_id: mid }).catch(() => {});
            state.inboxAddressedCount += 1;
            showReelsToast("Reply sent.");
            await refreshExecutionInbox();
          };
          acts.appendChild(b);
        });
        const row = document.createElement("div");
        row.className = "reel-inline-row";
        const inp = document.createElement("input");
        inp.type = "text";
        inp.placeholder = choices.length ? "Or type custom answer…" : "Type your reply…";
        const send = document.createElement("button");
        send.type = "button";
        send.className = "primary-btn";
        send.style.padding = "9px 14px";
        send.textContent = "Send";
        const doReply = async () => {
          const txt = inp.value.trim();
          if (!txt) return;
          inp.value = "";
          await sendOptimistic(txt);
          await callMobileRpc("resolve_pending_reply", { message_id: mid }).catch(() => {});
          state.inboxAddressedCount += 1;
          showReelsToast("Reply sent.");
          await refreshExecutionInbox();
        };
        send.onclick = doReply;
        inp.addEventListener("keydown", (ev) => { if (ev.key === "Enter") { ev.preventDefault(); doReply(); } });
        row.appendChild(inp);
        row.appendChild(send);
        acts.appendChild(row);
        card.appendChild(acts);
      } else {
        const acts = document.createElement("div");
        acts.className = "reel-actions";
        const visibleActs = (entry.actions || []).filter(
          (a) => a.kind !== "focus_iso_node" && (a.kind !== "dismiss_inbox_entry" || a.style === "primary")
        );
        for (const act of visibleActs) {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "reel-act-btn " + (act.style === "primary" ? "primary" : act.style === "danger" ? "danger" : "");
          btn.textContent = act.label || act.kind;
          btn.onclick = () => {
            if (act.kind === "reopen_work") {
              const reason = window.prompt("Why reopen this work item?", "Evidence did not satisfy original request");
              if (reason !== null) executeMobileInboxAction(entry, act, reason);
            } else {
              executeMobileInboxAction(entry, act, null);
            }
          };
          acts.appendChild(btn);
        }
        card.appendChild(acts);
      }

      slide.appendChild(card);

      // Right-hand Reels vertical thumb action rail
      const rail = document.createElement("div");
      rail.className = "reel-rail";

      if (idx > 0) {
        const up = document.createElement("button");
        up.type = "button";
        up.className = "rail-nav-btn";
        up.textContent = "▲";
        up.title = "Previous";
        up.onclick = () => scroller.scrollBy({ top: -scroller.clientHeight, behavior: "smooth" });
        rail.appendChild(up);
      }

      const discussTurns = (state.discussTurnsByEntry.get(entry.id) || []).length;
      const discussRail = document.createElement("button");
      discussRail.type = "button";
      discussRail.className = "rail-btn orange";
      discussRail.innerHTML = `<span class="rail-icon">💬</span><span class="rail-lbl">${discussTurns > 0 ? `Discuss (${discussTurns})` : "Discuss"}</span>`;
      discussRail.onclick = () => openDirectDiscussForEntry(entry, prompt);
      rail.appendChild(discussRail);

      const asideRail = document.createElement("button");
      asideRail.type = "button";
      asideRail.className = "rail-btn cyan";
      asideRail.innerHTML = `<span class="rail-icon">✦</span><span class="rail-lbl">Aside</span>`;
      asideRail.onclick = () => openMobileAside({
        kind: entry.category === "conflicting_change" ? "conflict" : prompt ? "question" : "inbox_entry",
        entry_id: entry.id,
        prompt_id: prompt?.prompt_id || null,
        project_id: entry.project_id || null,
        title: entry.title,
        excerpt: [entry.summary, entry.detail].filter(Boolean).join("\n\n").slice(0, 800),
      });
      rail.appendChild(asideRail);

      const snoozeRail = document.createElement("button");
      snoozeRail.type = "button";
      snoozeRail.className = "rail-btn yellow";
      snoozeRail.innerHTML = `<span class="rail-icon">⏰</span><span class="rail-lbl">Snooze</span>`;
      snoozeRail.onclick = () => executeMobileInboxAction(entry, {
        kind: "dismiss_inbox_entry",
        label: "Snooze",
        payload: { entry_id: entry.id, fingerprint: entry.fingerprint || null, snooze_secs: 7200 },
      }, null);
      rail.appendChild(snoozeRail);

      const dismissRail = document.createElement("button");
      dismissRail.type = "button";
      dismissRail.className = "rail-btn";
      dismissRail.innerHTML = `<span class="rail-icon">✕</span><span class="rail-lbl">Dismiss</span>`;
      dismissRail.onclick = async () => {
        if (prompt) {
          await apiPostJson(`/v1/chat/questions/${encodeURIComponent(prompt.prompt_id)}/dismiss`, { reason: "Dismissed from Mobile Reels" }).catch(() => {});
          state.inboxAddressedCount += 1;
          showReelsToast("Question dismissed.");
          await refreshExecutionInbox();
        } else if (isPendingReply) {
          const mid = String(entry.metadata?.message_id || "").trim() || String(entry.id).replace(/^pending_reply:/, "");
          executeMobileInboxAction(entry, { kind: "resolve_pending_reply", label: "Dismiss", payload: { message_id: mid } }, null);
        } else {
          executeMobileInboxAction(entry, { kind: "dismiss_inbox_entry", label: "Dismiss", payload: { entry_id: entry.id, fingerprint: entry.fingerprint || null } }, null);
        }
      };
      rail.appendChild(dismissRail);

      if (idx + 1 < filtered.length) {
        const dn = document.createElement("button");
        dn.type = "button";
        dn.className = "rail-nav-btn";
        dn.textContent = "▼";
        dn.title = "Next";
        dn.onclick = () => scroller.scrollBy({ top: scroller.clientHeight, behavior: "smooth" });
        rail.appendChild(dn);
      }

      slide.appendChild(rail);
      scroller.appendChild(slide);
    });

    if (state.inboxFocusedEntryId) {
      const target = scroller.querySelector(`.reel-slide[data-entry-id="${CSS.escape(state.inboxFocusedEntryId)}"]`);
      state.inboxFocusedEntryId = null;
      if (target) target.scrollIntoView({ behavior: "smooth" });
    } else if (prevTop > 0) {
      scroller.scrollTop = Math.min(prevTop, scroller.scrollHeight);
    }
    updateReelsPositionBadge();
  }

  function openDirectDiscussForPrompt(prompt) {
    const target = resolveDiscussTargetForPrompt(prompt);
    const qCtx = (prompt.questions || []).map((q) => {
      const opts = (q.options || []).map((o) => `  - ${o.label}${o.description ? `: ${o.description}` : ""}`).join("\n");
      return `Question: ${q.question}${opts ? `\nOptions:\n${opts}` : ""}`;
    }).join("\n\n");
    openDirectDiscussSheet({
      entryId: `question:${prompt.prompt_id}`,
      promptId: prompt.prompt_id,
      projectId: prompt.project_id || null,
      anchorKind: "question",
      title: prompt.title || "Question Card",
      summary: prompt.summary || prompt.questions?.[0]?.question || "",
      cardContext: [prompt.summary ? `Card Summary: ${prompt.summary}` : "", qCtx].filter(Boolean).join("\n"),
      targetEntityId: target.entityId,
      targetLabel: target.label,
    });
  }

  function openDirectDiscussForEntry(entry, prompt) {
    if (prompt) {
      openDirectDiscussForPrompt(prompt);
      return;
    }
    const target = resolveDiscussTargetForEntry(entry, null);
    openDirectDiscussSheet({
      entryId: entry.id,
      promptId: null,
      projectId: entry.project_id || null,
      anchorKind: entry.category === "conflicting_change" ? "conflict" : "inbox_entry",
      title: entry.title || entry.id,
      summary: entry.summary || "",
      cardContext: [entry.summary ? `Summary: ${entry.summary}` : "", entry.detail ? `Detail: ${entry.detail}` : ""].filter(Boolean).join("\n"),
      targetEntityId: target.entityId,
      targetLabel: target.label,
    });
  }

  function openDirectDiscussSheet(ctx) {
    state.discussCtx = ctx;
    $("discuss-title").textContent = `Discuss · ${ctx.targetLabel}`;
    $("discuss-sub").textContent = `Talking directly with ${ctx.targetLabel} (card stays open)`;
    $("discuss-mode-direct").textContent = `Direct · ${ctx.targetLabel}`;
    $("discuss-anchor-box").innerHTML = `<strong>${escapeHtml(ctx.targetLabel.toUpperCase())}</strong>${ctx.projectId ? ` · <code>${escapeHtml(ctx.projectId)}</code>` : ""} · ${escapeHtml(ctx.title)}<div class="aside-anchor-excerpt">${escapeHtml(ctx.summary)}</div>`;
    $("discuss-error").style.display = "none";
    $("discuss-backdrop").classList.add("show");
    renderDirectDiscussBody();
    setTimeout(() => { try { $("discuss-input").focus(); } catch {} }, 60);
  }

  function renderDirectDiscussBody() {
    const ctx = state.discussCtx;
    const body = $("discuss-body");
    if (!ctx || !body) return;
    body.innerHTML = "";
    const turns = state.discussTurnsByEntry.get(ctx.entryId) || [];
    if (!turns.length && !state.discussBusy) {
      const starters = [
        "Why are you recommending this?",
        ...(ctx.targetEntityId === "quota_strategist"
          ? ["How does temporary revert work?", "What if I unlock it, keep code on xhigh, and let other stuff flex?"]
          : ["What are the exact trade-offs of each option?", "What happens right after I approve or answer?"]),
      ];
      const list = document.createElement("div");
      list.className = "aside-starters";
      for (const s of starters) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "aside-starter";
        b.textContent = s;
        b.onclick = () => sendDirectDiscuss(s);
        list.appendChild(b);
      }
      body.appendChild(list);
    } else {
      for (const t of turns) {
        const el = document.createElement("div");
        el.className = "aside-turn " + (t.role === "user" ? "user" : "assistant");
        el.innerHTML = `<div class="aside-turn-meta"><span class="aside-turn-author">${escapeHtml(t.author)}</span></div>`;
        const c = document.createElement("div");
        if (t.role === "agent") { c.className = "md"; c.innerHTML = renderMarkdown(t.text); }
        else { c.textContent = t.text; }
        el.appendChild(c);
        body.appendChild(el);
      }
      if (state.discussBusy) {
        const wait = document.createElement("div");
        wait.className = "aside-turn assistant";
        wait.innerHTML = `<div class="aside-turn-meta"><span class="aside-turn-author">${escapeHtml(ctx.targetLabel)}</span></div><div style="color:var(--muted);font-style:italic;">Thinking…</div>`;
        body.appendChild(wait);
      }
    }
    body.scrollTop = body.scrollHeight;
  }

  async function sendDirectDiscuss(rawText) {
    const ctx = state.discussCtx;
    if (!ctx || state.discussBusy) return;
    const inp = $("discuss-input");
    const text = String(rawText != null ? rawText : inp.value).trim();
    if (!text) return;
    if (rawText == null) inp.value = "";
    const turns = [...(state.discussTurnsByEntry.get(ctx.entryId) || []), { role: "user", author: "You", text }];
    state.discussTurnsByEntry.set(ctx.entryId, turns);
    state.discussBusy = true;
    $("discuss-send").disabled = true;
    $("discuss-error").style.display = "none";
    renderDirectDiscussBody();
    try {
      const transcript = turns.slice(-6).map((t) => `${t.author}: ${t.text}`).join("\n");
      const cardRef = ctx.promptId || ctx.entryId;
      const res = await callMobileRpc("route_inter_agent_message", {
        request: {
          from_entity_id: "operator",
          target_entity_id: ctx.targetEntityId,
          subject: `Discuss pending inbox card (${cardRef}): ${ctx.title}`,
          message:
            `The operator clicked DISCUSS on your open Inbox / Question Card (\`${cardRef}\`) BEFORE submitting a final answer.\n` +
            `Do NOT close the card or make unrequested mutations unless explicitly instructed — just answer their question honestly, verify live numbers/quotas if relevant, and explain exact options or trade-offs concisely.\n\n` +
            `Card Title: ${ctx.title}\n` +
            (ctx.projectId ? `Project: ${ctx.projectId}\n` : "") +
            `${ctx.cardContext}\n\nDiscussion transcript:\n${transcript}`,
          project_id: ctx.projectId || null,
          wait_for_reply: true,
        },
      });
      const msg = res?.message || res;
      const reply = String(msg?.response_summary || "").trim() || "No response returned.";
      state.discussTurnsByEntry.set(ctx.entryId, [...turns, { role: "agent", author: ctx.targetLabel, text: reply }]);
      if (state.activeSurface === "inbox") renderInboxReels();
    } catch (err) {
      $("discuss-error").textContent = String(err.message || err);
      $("discuss-error").style.display = "block";
    } finally {
      state.discussBusy = false;
      $("discuss-send").disabled = false;
      renderDirectDiscussBody();
    }
  }

  function openCuratedSheet() {
    const curated = state.inbox?.curated_entries || [];
    const body = $("curated-body");
    body.innerHTML = "";
    if (!curated.length) {
      body.innerHTML = `<div style="color:var(--muted);font-size:13px;">No Steward-curated entries right now.</div>`;
    } else {
      for (const rec of curated) {
        const row = document.createElement("div");
        row.className = "aside-turn assistant";
        row.innerHTML = `
          <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;">
            <span class="reel-steward">${escapeHtml(String(rec.decision_kind || "").replace(/_/g, " "))}</span>
            <button type="button" class="icon-btn" style="padding:4px 9px;font-size:11.5px;">Restore</button>
          </div>
          <div style="font-weight:700;font-size:13.5px;">${escapeHtml(rec.original_title || rec.entry_id)}</div>
          <div style="font-size:12px;color:var(--muted);">${escapeHtml(rec.reason || "")}</div>
        `;
        row.querySelector("button").onclick = async () => {
          try {
            const res = await apiPostJson("/v1/inbox/restore", { entry_id: rec.entry_id });
            if (res?.inbox) applyExecutionInbox(res.inbox);
            openCuratedSheet();
            showReelsToast("Restored item to Inbox Reels.");
          } catch (err) {
            showReelsToast(String(err.message || err), true);
          }
        };
        body.appendChild(row);
      }
    }
    $("curated-backdrop").classList.add("show");
  }

  $("reels-refresh-btn").onclick = () => refreshExecutionInbox();
  $("reels-curated-btn").onclick = () => openCuratedSheet();
  $("reels-curate-btn").onclick = async () => {
    if (state.inboxCurating) return;
    state.inboxCurating = true;
    $("reels-curate-btn").textContent = "Curating…";
    try {
      const res = await apiPostJson("/v1/inbox/curate", { force: true });
      if (res?.inbox) applyExecutionInbox(res.inbox);
      showReelsToast(res?.inbox?.steward_status?.last_summary || "Inbox Steward pass complete.");
    } catch (err) {
      showReelsToast(String(err.message || err), true);
    } finally {
      state.inboxCurating = false;
      $("reels-curate-btn").textContent = "Curate";
    }
  };
  $("reels-notify-btn").onclick = async () => {
    if (typeof Notification === "undefined") {
      showReelsToast("Browser notifications unavailable; use the native iOS app for APNs push.", true);
      return;
    }
    const perm = await Notification.requestPermission();
    renderInboxReels();
    showReelsToast(perm === "granted" ? "Browser inbox alerts enabled." : "Notifications not granted.", perm !== "granted");
  };
  $("reels-scroller").addEventListener("scroll", () => updateReelsPositionBadge(), { passive: true });
  document.addEventListener("keydown", (ev) => {
    if (state.activeSurface !== "inbox") return;
    const tag = (ev.target && ev.target.tagName) || "";
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
    const sc = $("reels-scroller");
    if (!sc) return;
    if (ev.key === "ArrowDown" || ev.key === "j") {
      ev.preventDefault();
      sc.scrollBy({ top: sc.clientHeight, behavior: "smooth" });
    } else if (ev.key === "ArrowUp" || ev.key === "k") {
      ev.preventDefault();
      sc.scrollBy({ top: -sc.clientHeight, behavior: "smooth" });
    }
  });
  $("discuss-close-btn").onclick = () => $("discuss-backdrop").classList.remove("show");
  $("discuss-backdrop").onclick = (e) => { if (e.target === $("discuss-backdrop")) $("discuss-backdrop").classList.remove("show"); };
  $("discuss-mode-aside").onclick = () => {
    const ctx = state.discussCtx;
    $("discuss-backdrop").classList.remove("show");
    if (ctx) {
      openMobileAside({
        kind: ctx.anchorKind,
        entry_id: ctx.entryId,
        prompt_id: ctx.promptId,
        project_id: ctx.projectId,
        title: ctx.title,
        excerpt: ctx.summary,
      });
    }
  };
  $("discuss-composer").onsubmit = (e) => { e.preventDefault(); sendDirectDiscuss(); };
  $("discuss-input").addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); sendDirectDiscuss(); }
  });
  $("curated-close-btn").onclick = () => $("curated-backdrop").classList.remove("show");
  $("curated-backdrop").onclick = (e) => { if (e.target === $("curated-backdrop")) $("curated-backdrop").classList.remove("show"); };

  Object.assign(hooks, {
    loadMobileAsides,
    openMobileAside,
    scheduleInboxRefresh,
    showReelsToast,
    applyExecutionInbox,
    refreshExecutionInbox,
    renderInboxReels,
    openDirectDiscussForPrompt,
  });
})();
