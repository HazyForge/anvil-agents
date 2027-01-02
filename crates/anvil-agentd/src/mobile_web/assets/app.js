(() => {
  const STORAGE_KEY = "anvil_mobile_chat_v1";
  const DEST = "local_chat";

  const $ = (id) => document.getElementById(id);
  const hooks = {};
  const loadMobileAsides = (...a) => hooks.loadMobileAsides && hooks.loadMobileAsides(...a);
  const openMobileAside = (...a) => hooks.openMobileAside && hooks.openMobileAside(...a);
  const scheduleInboxRefresh = (...a) => hooks.scheduleInboxRefresh && hooks.scheduleInboxRefresh(...a);
  const showReelsToast = (...a) => hooks.showReelsToast && hooks.showReelsToast(...a);
  const applyExecutionInbox = (...a) => hooks.applyExecutionInbox && hooks.applyExecutionInbox(...a);
  const refreshExecutionInbox = (...a) => hooks.refreshExecutionInbox && hooks.refreshExecutionInbox(...a);
  const renderInboxReels = (...a) => hooks.renderInboxReels && hooks.renderInboxReels(...a);
  const openDirectDiscussForPrompt = (...a) => hooks.openDirectDiscussForPrompt && hooks.openDirectDiscussForPrompt(...a);

  const state = {
    baseUrl: window.location.origin,
    token: "",
    localOpenAuth: false,
    deviceLabel: "iPhone",
    ws: null,
    reconnectTimer: null,
    reconnectDelay: 1000,
    headCursor: { term: 0, seq: 0 },
    oldestSeq: null,
    hasMore: false,
    loadingOlder: false,
    entries: new Map(), // key -> normalized message
    opsRuns: new Map(), // `${exec_id}:${node_id}` -> live ops stream
    opsExpandedCmdKeys: new Set(),
    opsDismissedBeforeMs: 0,
    handoffs: new Map(), // session_id -> BrowserHandoffSessionDto
    goalDispatches: new Map(), // dispatch_id -> GoalDispatchDto
    artifactReadState: new Map(), // `${project_id}/${artifact_id}` -> { viewed_at, view_count }
    activeHandoffId: null,
    activeHandoffFrame: null,
    handoffTimer: null,
    pendingReplies: [],
    cluster: null,
    health: null,
    targetWorker: null,
    activeProfileId: "main",
    draftsByProfile: new Map(),
    asideThreads: [],
    activeAsideThreadId: null,
    asideAnchor: { kind: "chat" },
    asideBusy: false,
    activeSurface: "chat", // "chat" | "inbox" | "guidelines"
    swStatus: "checking",
    offline: typeof navigator !== "undefined" ? !navigator.onLine : false,
    inbox: null,
    inboxFilter: "all",
    inboxAddressedCount: 0,
    inboxBusyId: null,
    inboxCurating: false,
    inboxFocusedEntryId: null,
    inboxToastTimer: null,
    notifiedInboxKeys: new Set(),
    hasSeededInboxNotifs: false,
    discussCtx: null,
    discussTurnsByEntry: new Map(),
    discussBusy: false,
    phase: "disconnected",
  };

  function uuid() {
    if (crypto && crypto.randomUUID) return crypto.randomUUID();
    return "m-" + Date.now().toString(36) + "-" + Math.random().toString(36).slice(2, 10);
  }

  function loadCreds() {
    let hasCodeInHash = false;
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (raw) {
        const parsed = JSON.parse(raw);
        if (parsed.baseUrl) state.baseUrl = parsed.baseUrl;
        if (parsed.token) state.token = parsed.token;
        if (parsed.deviceLabel) state.deviceLabel = parsed.deviceLabel;
        if (parsed.targetWorker) state.targetWorker = parsed.targetWorker;
      }
    } catch {}
    // Support pre-filled pairing code via URL fragment `#code=XXXX-XXXX`
    const hash = new URLSearchParams(window.location.hash.replace(/^#/, ""));
    const code = hash.get("code");
    if (code) {
      hasCodeInHash = true;
      state.baseUrl = window.location.origin;
      $("input-code").value = code.toUpperCase();
      history.replaceState(null, "", window.location.pathname);
    } else if (!state.token) {
      state.baseUrl = window.location.origin;
    }
    $("input-url").value = state.baseUrl;
    $("input-label").value = state.deviceLabel;
    return hasCodeInHash;
  }

  function saveCreds() {
    localStorage.setItem(STORAGE_KEY, JSON.stringify({
      baseUrl: state.baseUrl,
      token: state.token,
      deviceLabel: state.deviceLabel,
      targetWorker: state.targetWorker,
    }));
  }

  function clearCreds() {
    localStorage.removeItem(STORAGE_KEY);
    state.token = "";
  }

  function showError(msg) {
    const el = $("pair-error");
    if (!msg) { el.classList.remove("show"); el.textContent = ""; return; }
    el.textContent = msg;
    el.classList.add("show");
  }

  function getAuthScopes() {
    const raw = state.health && Array.isArray(state.health.auth_scopes) ? state.health.auth_scopes : [];
    return raw.map((s) => String(s).toLowerCase());
  }

  function hasScope(scope) {
    const scopes = getAuthScopes();
    const target = String(scope || "").toLowerCase();
    if (target === "admin") return scopes.includes("admin");
    if (target === "execute") return scopes.includes("execute") || scopes.includes("admin");
    if (target === "view") return scopes.includes("view") || scopes.includes("execute") || scopes.includes("admin");
    return false;
  }

  function isAdmin() {
    return hasScope("admin");
  }

  function setView(mode) {
    const isPairedView = mode !== "pair";
    $("pair-view").classList.toggle("active", !isPairedView);
    $("mobile-tabs").classList.toggle("show", isPairedView);
    if (!isPairedView) {
      $("chat-view").classList.remove("active");
      $("inbox-view").classList.remove("active");
      const gv = $("guidelines-view");
      if (gv) gv.classList.remove("active");
      return;
    }
    const surface = mode === "inbox" ? "inbox" : mode === "guidelines" ? "guidelines" : "chat";
    state.activeSurface = surface;
    $("chat-view").classList.toggle("active", surface === "chat");
    $("inbox-view").classList.toggle("active", surface === "inbox");
    const gv = $("guidelines-view");
    if (gv) gv.classList.toggle("active", surface === "guidelines");
    $("tab-chat-btn").classList.toggle("active", surface === "chat");
    $("tab-inbox-btn").classList.toggle("active", surface === "inbox");
    const gbtn = $("tab-guidelines-btn");
    if (gbtn) gbtn.classList.toggle("active", surface === "guidelines");
    if (surface === "inbox") {
      renderInboxReels();
      refreshExecutionInbox();
    } else if (surface === "guidelines") {
      if (hooks.onOpenGuidelines) hooks.onOpenGuidelines();
    }
  }

  function setPhase(phase) {
    state.phase = phase;
    const dot = $("status-dot");
    dot.className = "dot " + (phase === "connected" ? "ok" : phase === "reconnecting" || phase === "connecting" ? "warn" : "err");
    renderTopology();
  }

  function renderTopology() {
    const topo = $("topology");
    if (!state.token && !state.localOpenAuth) {
      topo.textContent = "Pair to connect";
      return;
    }
    const selfLabel = state.cluster?.self_node?.label || state.health?.node?.label || "daemon";
    const roleObj = state.cluster?.role || state.health?.role;
    const roleName = typeof roleObj === "string" ? roleObj : (roleObj?.role || "node");
    let leaderLabel = "";
    if (roleName === "follower") {
      const lid = state.cluster?.leader_id || roleObj?.leader_id;
      const peer = (state.cluster?.peers || []).find((p) => p.node_id === lid);
      leaderLabel = roleObj?.leader_label || peer?.label || state.cluster?.leader_addr || lid || "leader";
    }
    const prefix = state.phase === "connected" ? "" : `[${state.phase}] `;
    if (roleName === "follower" && leaderLabel) {
      topo.textContent = `${prefix}${selfLabel} (follower) → leader ${leaderLabel}`;
    } else if (roleName === "leader") {
      topo.textContent = `${prefix}${selfLabel} (leader)`;
    } else {
      topo.textContent = `${prefix}${selfLabel}`;
    }

    $("info-url").textContent = state.baseUrl;
    $("info-node").textContent = `${selfLabel} (${roleName})`;
    $("info-leader").textContent = roleName === "leader" ? `${selfLabel} (this node)` : (leaderLabel || state.cluster?.leader_addr || "-");
    $("info-cursor").textContent = `t${state.headCursor.term}:s${state.headCursor.seq}`;
    $("info-llm").textContent = state.health ? `${state.health.llm_provider} / ${state.health.llm_model}` : "-";
    $("info-device").textContent = state.token
      ? (state.deviceLabel || "-")
      : (state.localOpenAuth ? `Local mode (${state.health?.auth_mode || "local"})` : "-");
    const infoScopes = $("info-scopes");
    if (infoScopes) {
      const scopes = getAuthScopes();
      infoScopes.textContent = scopes.length
        ? `${scopes.join(", ")}${isAdmin() ? " (admin)" : " (read-only guidelines)"}`
        : "-";
    }
    const infoSw = $("info-sw");
    if (infoSw) {
      infoSw.textContent = state.swStatus || "-";
    }
    renderWorkerBar();
    if (hooks.onTopologyUpdated) hooks.onTopologyUpdated();
  }

  function shortPlatformBadge(plat) {
    if (!plat) return "";
    const env = (plat.environment || "").toLowerCase();
    const os = (plat.os || "").toLowerCase();
    const caps = (plat.capabilities || []).map((c) => String(c).toLowerCase());
    const base = env === "macos" || os === "macos" || os === "darwin" ? "mac"
      : env === "wsl" ? "wsl"
      : env === "archlinux" || env === "arch" ? "arch"
      : env || os || "";
    if (caps.includes("ios") || caps.includes("xcode")) return base ? `${base}·ios` : "ios";
    if (caps.includes("gpu") || caps.includes("cuda")) return base ? `${base}·gpu` : "gpu";
    return base;
  }

  function renderWorkerBar() {
    const bar = $("worker-bar");
    if (!bar) return;
    bar.innerHTML = `<span class="worker-label">Node:</span>`;
    const hosts = [];
    if (state.cluster?.self_node) {
      const r = typeof state.cluster.role === "string" ? state.cluster.role : (state.cluster.role?.role || "node");
      hosts.push({
        label: state.cluster.self_node.label || state.cluster.self_node.node_id,
        role: r,
        online: true,
        badge: shortPlatformBadge(state.cluster.self_platform || state.health?.platform),
      });
    }
    for (const p of state.cluster?.peers || []) {
      if (state.cluster?.self_node && p.node_id === state.cluster.self_node.node_id) continue;
      hosts.push({
        label: p.label || p.node_id,
        role: p.role || "peer",
        online: !!p.online,
        badge: shortPlatformBadge(p.platform),
      });
    }

    const mkChip = (label, display, online, active, onClick) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "worker-chip" + (active ? " active" : "");
      if (online !== null) {
        const dot = document.createElement("span");
        dot.className = "worker-dot" + (online ? " online" : "");
        btn.appendChild(dot);
      }
      const txt = document.createElement("span");
      txt.textContent = display;
      btn.appendChild(txt);
      btn.onclick = onClick;
      return btn;
    };

    bar.appendChild(mkChip(null, "Auto", null, !state.targetWorker, () => {
      state.targetWorker = null;
      saveCreds();
      renderWorkerBar();
    }));

    for (const h of hosts) {
      const badge = h.badge ? ` · ${h.badge}` : "";
      bar.appendChild(mkChip(h.label, `${h.label}${badge}`, h.online, state.targetWorker === h.label, () => {
        state.targetWorker = h.label;
        saveCreds();
        renderWorkerBar();
      }));
    }
  }

  function authHeaders() {
    const h = { "Content-Type": "application/json" };
    if (state.token) h["Authorization"] = "Bearer " + state.token;
    return h;
  }

  async function apiGet(path) {
    const res = await fetch(state.baseUrl.replace(/\/$/, "") + path, { headers: authHeaders() });
    if (res.status === 401) throw new Error("UNAUTHORIZED");
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return res.json();
  }

  async function apiRpc(requestObj, idempotencyKey) {
    const frame = {
      request_id: "mob-" + uuid().slice(0, 10),
      ...(idempotencyKey ? { idempotency_key: idempotencyKey } : {}),
      ...requestObj,
    };
    const res = await fetch(state.baseUrl.replace(/\/$/, "") + "/v1/rpc", {
      method: "POST",
      headers: authHeaders(),
      body: JSON.stringify(frame),
    });
    if (res.status === 401) throw new Error("UNAUTHORIZED");
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return res.json();
  }

  function escapeHtml(s) {
    return String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  }

  function renderMarkdown(raw) {
    const text = String(raw || "").replace(/\r\n?/g, "\n");
    const blocks = [];
    const fenceRe = /```([a-zA-Z0-9_-]*)\n([\s\S]*?)```/g;
    let lastIdx = 0;
    let m;
    while ((m = fenceRe.exec(text)) !== null) {
      if (m.index > lastIdx) blocks.push({ kind: "text", body: text.slice(lastIdx, m.index) });
      blocks.push({ kind: "code", lang: m[1], body: m[2] });
      lastIdx = fenceRe.lastIndex;
    }
    if (lastIdx < text.length) blocks.push({ kind: "text", body: text.slice(lastIdx) });

    return blocks.map((b) => {
      if (b.kind === "code") {
        return `<pre><code>${escapeHtml(b.body.replace(/\n$/, ""))}</code></pre>`;
      }
      return b.body.split(/\n{2,}/).filter((p) => p.trim()).map((para) => {
        const lines = para.split("\n");
        if (lines.length === 1) {
          const single = lines[0].trim();
          if (/^---+$/.test(single) || /^\*\*\*+$/.test(single)) return "<hr/>";
          const hm = single.match(/^(#{1,4})\s+(.+)$/);
          if (hm) {
            const lvl = Math.min(hm[1].length + 1, 5);
            return `<h${lvl}>${inlineMd(hm[2])}</h${lvl}>`;
          }
        }
        if (lines.every((l) => /^\s*[-*•]\s+/.test(l))) {
          return "<ul>" + lines.map((l) => `<li>${inlineMd(l.replace(/^\s*[-*•]\s+/, ""))}</li>`).join("") + "</ul>";
        }
        if (lines.every((l) => /^\s*\d+\.\s+/.test(l))) {
          return "<ol>" + lines.map((l) => `<li>${inlineMd(l.replace(/^\s*\d+\.\s+/, ""))}</li>`).join("") + "</ol>";
        }
        if (lines.every((l) => /^\s*>\s?/.test(l))) {
          return "<blockquote>" + lines.map((l) => inlineMd(l.replace(/^\s*>\s?/, ""))).join("<br/>") + "</blockquote>";
        }
        return `<p>${lines.map(inlineMd).join("<br/>")}</p>`;
      }).join("");
    }).join("");
  }

  function inlineMd(line) {
    let s = escapeHtml(line);
    s = s.replace(/`([^`]+)`/g, "<code>$1</code>");
    s = s.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
    s = s.replace(/\*([^*]+)\*/g, "<em>$1</em>");
    s = s.replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g, '<a href="$2" target="_blank" rel="noopener noreferrer">$1</a>');
    return s;
  }

  function renderWidget(w) {
    if (!w || w.widget !== "queue_receipt") return "";
    const isDone = w.status === "completed";
    const statusLabel = isDone ? "✓ Completed" : w.status.replace(/_/g, " ");
    const items = Array.isArray(w.items) && (w.items.length >= 2 || (isDone && w.items.length >= 1))
      ? `<ul class="receipt-items">${w.items.map((it) => `<li><span>${escapeHtml(it.title)}</span><span style="color:${it.status === "completed" ? "#34d399" : "var(--muted)"}">${escapeHtml(it.status.replace(/_/g, " "))}</span></li>`).join("")}</ul>`
      : "";
    const next = w.next_step ? `<div class="receipt-next">${isDone ? "Status" : "Next"}: ${escapeHtml(w.next_step)}</div>` : "";
    return `<div class="receipt"${isDone ? ' style="border-color:rgba(52,211,153,0.45)"' : ""}>
      <div class="receipt-head">
        <span class="receipt-proj">${escapeHtml(w.project_name || w.project_id)}</span>
        <span class="receipt-badge"${isDone ? ' style="background:rgba(52,211,153,0.18);color:#34d399"' : ""}>${escapeHtml(statusLabel)}</span>
      </div>
      <div class="receipt-goal">${escapeHtml(w.goal)}</div>
      <div class="receipt-understood">${escapeHtml(w.understood)}</div>
      ${items}
      ${next}
    </div>`;
  }

  function renderGoalDispatchNode(w) {
    const live = w.dispatch_id ? state.goalDispatches.get(w.dispatch_id) : null;
    const status = (live && live.status) || w.status || "pending_veto";
    const isPending = status === "pending_veto" || status === "awaiting_approval";
    const statusLabel =
      status === "pending_veto" ? "Pending Veto"
      : status === "awaiting_approval" ? "Awaiting Approval"
      : status === "dispatched" ? "Dispatched"
      : status === "completed" ? "✓ Completed"
      : status === "vetoed" ? "Stopped / Vetoed"
      : status === "failed" ? "Failed"
      : status === "skipped" ? "Skipped"
      : String(status).replace(/_/g, " ");

    const card = document.createElement("div");
    card.className = `gd-card status-${status}`;

    const head = document.createElement("div");
    head.className = "gd-head";
    const label = document.createElement("span");
    label.className = "gd-label";
    label.textContent = `Quota Strategist · ${w.goal_title || "Global Goal"}`;
    const badge = document.createElement("span");
    badge.className = `gd-badge status-${status}`;
    badge.textContent = statusLabel;
    head.appendChild(label);
    head.appendChild(badge);
    card.appendChild(head);

    const title = document.createElement("div");
    title.className = "gd-title";
    title.textContent = `${w.title || "Goal task"} → ${w.project_id || ""}`;
    card.appendChild(title);

    if (w.rationale) {
      const rat = document.createElement("div");
      rat.className = "gd-rationale";
      rat.textContent = w.rationale;
      card.appendChild(rat);
    }

    const metaParts = [
      w.provider,
      w.required_harness,
      w.remaining_percent_label,
      w.reset_countdown_label ? `resets in ${w.reset_countdown_label}` : null,
    ].filter(Boolean);
    if (metaParts.length > 0) {
      const meta = document.createElement("div");
      meta.className = "gd-meta";
      meta.textContent = metaParts.join(" · ");
      card.appendChild(meta);
    }

    if (live && live.resolution_note && !isPending) {
      const note = document.createElement("div");
      note.className = "gd-rationale";
      note.textContent = live.resolution_note;
      card.appendChild(note);
    }

    if (isPending && w.dispatch_id) {
      const actions = document.createElement("div");
      actions.className = "gd-actions";
      const stopBtn = document.createElement("button");
      stopBtn.type = "button";
      stopBtn.className = "gd-btn veto";
      stopBtn.textContent = "Stop / Veto";
      const runBtn = document.createElement("button");
      runBtn.type = "button";
      runBtn.className = "gd-btn run";
      runBtn.textContent = "Run Now";

      stopBtn.onclick = async () => {
        stopBtn.disabled = true;
        runBtn.disabled = true;
        try {
          const updated = await apiPostJson(
            `/v1/goals/dispatches/${encodeURIComponent(w.dispatch_id)}/veto`,
            { reason: "Stopped from Mobile Web" }
          );
          if (updated && updated.id) {
            state.goalDispatches.set(updated.id, updated);
          } else {
            state.goalDispatches.set(w.dispatch_id, { id: w.dispatch_id, status: "vetoed" });
          }
          renderTimeline(false);
        } catch (err) {
          stopBtn.disabled = false;
          runBtn.disabled = false;
        }
      };

      runBtn.onclick = async () => {
        stopBtn.disabled = true;
        runBtn.disabled = true;
        try {
          const updated = await apiPostJson(
            `/v1/goals/dispatches/${encodeURIComponent(w.dispatch_id)}/run-now`,
            {}
          );
          if (updated && updated.id) {
            state.goalDispatches.set(updated.id, updated);
          } else {
            state.goalDispatches.set(w.dispatch_id, { id: w.dispatch_id, status: "dispatched" });
          }
          renderTimeline(false);
        } catch (err) {
          stopBtn.disabled = false;
          runBtn.disabled = false;
        }
      };

      actions.appendChild(stopBtn);
      actions.appendChild(runBtn);
      card.appendChild(actions);
    }
    return card;
  }

  function formatArtifactSize(bytes) {
    const n = Number(bytes) || 0;
    if (n <= 0) return "";
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
    return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  }

  function formatArtifactDuration(ms) {
    const n = Number(ms) || 0;
    if (n <= 0) return "";
    const total = Math.floor(n / 1000);
    const m = Math.floor(total / 60);
    const s = total % 60;
    return `${m}:${String(s).padStart(2, "0")}`;
  }

  function isArtifactViewed(item) {
    if (!item || !item.project_id || !item.artifact_id) return false;
    const live = state.artifactReadState.get(`${item.project_id}/${item.artifact_id}`);
    return Boolean((live && live.viewed_at) || item.viewed_at);
  }

  async function openArtifactViewerModal(item) {
    const existing = $("artifact-viewer-modal");
    if (existing) existing.remove();

    const backdrop = document.createElement("div");
    backdrop.id = "artifact-viewer-modal";
    backdrop.className = "art-modal-backdrop";

    const sheet = document.createElement("div");
    sheet.className = "art-modal";

    const head = document.createElement("div");
    head.className = "art-modal-head";
    const titleWrap = document.createElement("div");
    titleWrap.style.cssText = "min-width:0;flex:1;";
    const titleEl = document.createElement("div");
    titleEl.className = "art-modal-title";
    titleEl.textContent = item.title || "Artifact";
    const subEl = document.createElement("div");
    subEl.className = "art-modal-sub";
    const metaParts = [item.project_id, formatArtifactDuration(item.duration_ms), formatArtifactSize(item.size_bytes)].filter(Boolean);
    subEl.textContent = metaParts.join(" · ");
    titleWrap.appendChild(titleEl);
    titleWrap.appendChild(subEl);

    const statusBadge = document.createElement("span");
    const alreadyViewed = isArtifactViewed(item);
    statusBadge.className = "art-read-badge " + (alreadyViewed ? "viewed" : "new");
    statusBadge.textContent = alreadyViewed ? "Viewed" : "Opening…";

    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "art-modal-close";
    closeBtn.textContent = "Close";

    head.appendChild(titleWrap);
    head.appendChild(statusBadge);
    head.appendChild(closeBtn);
    sheet.appendChild(head);

    const stage = document.createElement("div");
    stage.className = "art-modal-stage";
    stage.textContent = "Preparing secure stream…";
    sheet.appendChild(stage);

    if (item.caption) {
      const cap = document.createElement("div");
      cap.className = "art-modal-caption";
      cap.textContent = item.caption;
      sheet.appendChild(cap);
    }

    backdrop.appendChild(sheet);
    document.body.appendChild(backdrop);

    const closeModal = () => {
      const media = stage.querySelector("video,audio");
      if (media) {
        try { media.pause(); media.removeAttribute("src"); media.load(); } catch {}
      }
      backdrop.remove();
    };
    closeBtn.onclick = closeModal;
    backdrop.onclick = (e) => { if (e.target === backdrop) closeModal(); };

    const base = state.baseUrl.replace(/\/$/, "");
    const encProj = encodeURIComponent(item.project_id);
    const encArt = encodeURIComponent(item.artifact_id);

    // Explicitly mark read in database when the operator opens the artifact.
    apiPostJson(`/v1/artifacts/${encProj}/${encArt}/viewed`, {})
      .then((res) => {
        const art = res && res.artifact;
        const viewedAt = (art && art.viewed_at) || new Date().toISOString();
        const viewCount = (art && art.view_count) || 1;
        state.artifactReadState.set(`${item.project_id}/${item.artifact_id}`, {
          viewed_at: viewedAt,
          view_count: viewCount,
        });
        statusBadge.className = "art-read-badge viewed";
        statusBadge.textContent = "Viewed";
        renderTimeline(false);
      })
      .catch(() => {});

    try {
      const tokRes = await apiPostJson(`/v1/artifacts/${encProj}/${encArt}/stream-token`, {});
      const streamUrl = tokRes && tokRes.stream_url ? `${base}${tokRes.stream_url}` : "";
      if (!streamUrl) throw new Error("Missing stream URL");
      stage.textContent = "";
      const kind = String(item.artifact_kind || "").toLowerCase();
      const mime = String(item.mime_type || "").toLowerCase();
      if (kind === "video" || mime.startsWith("video/")) {
        const video = document.createElement("video");
        video.src = streamUrl;
        video.controls = true;
        video.playsInline = true;
        video.autoplay = true;
        video.preload = "metadata";
        video.className = "art-media-el";
        stage.appendChild(video);
      } else if (kind === "audio" || mime.startsWith("audio/")) {
        const audio = document.createElement("audio");
        audio.src = streamUrl;
        audio.controls = true;
        audio.autoplay = true;
        audio.style.width = "100%";
        stage.appendChild(audio);
      } else if (kind === "image" || mime.startsWith("image/")) {
        const img = document.createElement("img");
        img.src = streamUrl;
        img.alt = item.title || "Artifact image";
        img.className = "art-media-el";
        stage.appendChild(img);
      } else {
        const link = document.createElement("a");
        link.href = `${streamUrl}&download=1`;
        link.textContent = "Download artifact ↗";
        link.className = "art-download-link";
        stage.appendChild(link);
      }
    } catch (err) {
      stage.textContent = `Could not load stream: ${err.message || err}`;
    }
  }

  function renderArtifactGalleryNode(w) {
    const card = document.createElement("div");
    card.className = "art-gallery-card";

    const head = document.createElement("div");
    head.className = "art-gallery-head";
    const proj = document.createElement("span");
    proj.className = "art-proj-pill";
    proj.textContent = w.project_id || "project";
    const count = document.createElement("span");
    count.className = "art-count";
    const items = Array.isArray(w.artifacts) ? w.artifacts : [];
    count.textContent = `${items.length} item${items.length === 1 ? "" : "s"}`;
    head.appendChild(proj);
    head.appendChild(count);
    card.appendChild(head);

    const title = document.createElement("div");
    title.className = "art-gallery-title";
    title.textContent = w.title || "Artifacts";
    card.appendChild(title);

    if (w.summary) {
      const sum = document.createElement("div");
      sum.className = "art-gallery-summary";
      sum.textContent = w.summary;
      card.appendChild(sum);
    }

    const list = document.createElement("div");
    list.className = "art-gallery-list";
    for (const item of items) {
      const btn = document.createElement("button");
      btn.type = "button";
      const read = isArtifactViewed(item);
      btn.className = "art-item-row" + (read ? " viewed" : " unread");
      const info = document.createElement("div");
      info.className = "art-item-info";
      const itTitle = document.createElement("div");
      itTitle.className = "art-item-title";
      itTitle.textContent = item.title || item.artifact_id || "Artifact";
      const itMeta = document.createElement("div");
      itMeta.className = "art-item-meta";
      itMeta.textContent = [
        item.artifact_kind || "file",
        formatArtifactDuration(item.duration_ms),
        formatArtifactSize(item.size_bytes),
      ].filter(Boolean).join(" · ");
      info.appendChild(itTitle);
      info.appendChild(itMeta);

      const badge = document.createElement("span");
      badge.className = "art-read-badge " + (read ? "viewed" : "new");
      badge.textContent = read ? "Viewed" : "New";

      const action = document.createElement("span");
      action.className = "art-item-action";
      action.textContent = item.artifact_kind === "video" ? "▶" : "↗";

      btn.appendChild(info);
      btn.appendChild(badge);
      btn.appendChild(action);
      btn.onclick = () => { openArtifactViewerModal(item); };
      list.appendChild(btn);
    }
    card.appendChild(list);
    return card;
  }

  function applyQuestionPromptUpdate(prompt) {
    if (!prompt || !prompt.prompt_id) return;
    for (const entry of state.entries.values()) {
      if (!Array.isArray(entry.widgets)) continue;
      for (let i = 0; i < entry.widgets.length; i += 1) {
        const w = entry.widgets[i];
        if (w && w.widget === "question_prompt" && w.prompt_id === prompt.prompt_id) {
          entry.widgets[i] = { widget: "question_prompt", ...prompt };
        }
      }
    }
    if (prompt.status !== "pending") {
      state.pendingReplies = state.pendingReplies.filter(
        (p) => !(p.question_prompt && p.question_prompt.prompt_id === prompt.prompt_id)
      );
    }
    renderPending();
    renderTimeline(false);
  }

  function renderQuestionPromptNode(prompt) {
    const isPending = prompt.status === "pending";
    const card = document.createElement("form");
    card.className = `qp-card status-${prompt.status || "pending"} source-${prompt.source || "anvil_agent"}`;

    const head = document.createElement("div");
    head.className = "qp-head";
    const src = document.createElement("span");
    src.className = "qp-src";
    const srcLabel = prompt.source === "builder_harness"
      ? `${String(prompt.harness || "BUILDER").toUpperCase()}${prompt.project_id ? ` · ${prompt.project_id}` : ""}`
      : (prompt.project_id ? `Anvil · ${prompt.project_id}` : "Anvil Question");
    src.textContent = srcLabel;
    const badge = document.createElement("span");
    badge.className = `qp-badge status-${prompt.status || "pending"}`;
    badge.textContent =
      prompt.status === "pending" ? "Needs answer"
      : prompt.status === "answered" ? "✓ Answered"
      : prompt.status === "answered_by_pm" ? "✓ Answered by PM"
      : prompt.status === "dismissed" ? "Dismissed"
      : "Expired";
    head.appendChild(src);
    head.appendChild(badge);
    card.appendChild(head);

    const title = document.createElement("div");
    title.className = "qp-title";
    title.textContent = prompt.title || "Question";
    card.appendChild(title);

    if (prompt.summary) {
      const sum = document.createElement("div");
      sum.className = "qp-summary";
      sum.textContent = prompt.summary;
      card.appendChild(sum);
    }

    const questions = Array.isArray(prompt.questions) ? prompt.questions : [];
    const answersById = new Map();
    for (const a of (prompt.answers || [])) {
      if (a && a.question_id) answersById.set(a.question_id, a);
    }

    const selections = {};
    const otherActive = {};
    const otherText = {};
    let busy = false;
    const errEl = document.createElement("div");
    errEl.className = "qp-err";
    errEl.style.display = "none";

    const submitBtn = document.createElement("button");
    submitBtn.type = "submit";
    submitBtn.className = "qp-submit";
    submitBtn.textContent = prompt.source === "builder_harness" ? "Send to builder" : "Submit answer";

    const dismissBtn = document.createElement("button");
    dismissBtn.type = "button";
    dismissBtn.className = "qp-dismiss";
    dismissBtn.textContent = "Dismiss";

    const syncSubmitDisabled = () => {
      let missing = 0;
      for (const q of questions) {
        const sel = selections[q.id] || [];
        const txt = (otherText[q.id] || "").trim();
        const useOther = (q.options || []).length === 0 || !!otherActive[q.id] || txt.length > 0;
        if (sel.length === 0 && !(useOther && txt.length > 0)) missing += 1;
      }
      submitBtn.disabled = busy || missing > 0;
      dismissBtn.disabled = busy;
    };

    const qContainers = [];
    for (const q of questions) {
      const qBox = document.createElement("div");
      qBox.className = "qp-q";
      const qHead = document.createElement("div");
      qHead.className = "qp-qhead";
      if (q.header) {
        const tag = document.createElement("span");
        tag.className = "qp-qtag";
        tag.textContent = q.header;
        qHead.appendChild(tag);
      }
      const qTxt = document.createElement("span");
      qTxt.className = "qp-qtext";
      qTxt.textContent = q.question;
      qHead.appendChild(qTxt);
      if (isPending) {
        const hint = document.createElement("span");
        hint.className = "qp-qhint";
        hint.textContent = (q.options || []).length === 0
          ? (q.is_secret ? "Secret" : "Text")
          : (q.multi_select ? "Multi-select" : "Select one");
        qHead.appendChild(hint);
      }
      qBox.appendChild(qHead);

      if (isPending) {
        const optButtons = [];
        const otherInput = document.createElement("input");
        otherInput.className = "qp-other-input";
        otherInput.type = q.is_secret ? "password" : "text";
        otherInput.placeholder = q.is_secret ? "Enter secret value…" : "Type your answer…";

        const refreshQ = () => {
          const sel = selections[q.id] || [];
          for (const item of optButtons) {
            const on = item.isOther ? !!otherActive[q.id] : sel.includes(item.label);
            item.btn.classList.toggle("selected", on);
            item.mark.classList.toggle("checked", on);
            item.mark.textContent = on ? (q.multi_select ? "✓" : "●") : "";
          }
          const showInput = (q.options || []).length === 0 || !!otherActive[q.id];
          otherInput.style.display = showInput ? "block" : "none";
          syncSubmitDisabled();
        };

        for (const opt of (q.options || [])) {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "qp-opt";
          const mark = document.createElement("span");
          mark.className = `qp-mark ${q.multi_select ? "multi" : "single"}`;
          const body = document.createElement("span");
          body.className = "qp-opt-body";
          const top = document.createElement("span");
          const lbl = document.createElement("span");
          lbl.className = "qp-opt-label";
          lbl.textContent = opt.label;
          top.appendChild(lbl);
          if (opt.recommended) {
            const rec = document.createElement("span");
            rec.className = "qp-rec";
            rec.textContent = "Recommended";
            top.appendChild(rec);
          }
          body.appendChild(top);
          if (opt.description) {
            const desc = document.createElement("span");
            desc.className = "qp-opt-desc";
            desc.textContent = opt.description;
            body.appendChild(desc);
          }
          btn.appendChild(mark);
          btn.appendChild(body);
          btn.onclick = () => {
            if (busy) return;
            errEl.style.display = "none";
            const cur = selections[q.id] || [];
            if (q.multi_select) {
              selections[q.id] = cur.includes(opt.label)
                ? cur.filter((x) => x !== opt.label)
                : [...cur, opt.label];
            } else {
              selections[q.id] = [opt.label];
              otherActive[q.id] = false;
            }
            refreshQ();
          };
          optButtons.push({ btn, mark, label: opt.label, isOther: false });
          qBox.appendChild(btn);
        }

        if (q.allow_other !== false || (q.options || []).length === 0) {
          if ((q.options || []).length > 0) {
            const btn = document.createElement("button");
            btn.type = "button";
            btn.className = "qp-opt";
            const mark = document.createElement("span");
            mark.className = `qp-mark ${q.multi_select ? "multi" : "single"}`;
            const lbl = document.createElement("span");
            lbl.className = "qp-opt-label";
            lbl.textContent = "Other (custom answer)";
            btn.appendChild(mark);
            btn.appendChild(lbl);
            btn.onclick = () => {
              if (busy) return;
              errEl.style.display = "none";
              if (!q.multi_select) {
                selections[q.id] = [];
                otherActive[q.id] = true;
              } else {
                otherActive[q.id] = !otherActive[q.id];
              }
              refreshQ();
              if (otherActive[q.id]) otherInput.focus();
            };
            optButtons.push({ btn, mark, label: "", isOther: true });
            qBox.appendChild(btn);
          }
          otherInput.oninput = () => {
            otherText[q.id] = otherInput.value;
            if (!q.multi_select && otherInput.value.length > 0) {
              selections[q.id] = [];
              otherActive[q.id] = true;
            }
            refreshQ();
          };
          qBox.appendChild(otherInput);
        }
        qContainers.push(refreshQ);
      } else {
        const chips = document.createElement("div");
        chips.className = "qp-chips";
        const ans = answersById.get(q.id);
        const vals = ans ? [...(ans.selected || []), ...(ans.other_text ? [ans.other_text] : [])] : [];
        if (prompt.status === "dismissed" || prompt.status === "expired" || vals.length === 0) {
          const muted = document.createElement("span");
          muted.style.cssText = "font-size:12px;color:var(--muted);font-style:italic;";
          muted.textContent = prompt.status === "dismissed" ? "Dismissed" : "Resolved";
          chips.appendChild(muted);
        } else {
          for (const v of vals) {
            const chip = document.createElement("span");
            chip.className = "qp-chip";
            chip.textContent = q.is_secret ? "••••••" : v;
            chips.appendChild(chip);
          }
        }
        qBox.appendChild(chips);
      }
      card.appendChild(qBox);
    }

    card.appendChild(errEl);

    if (isPending) {
      const actions = document.createElement("div");
      actions.className = "qp-actions";
      actions.appendChild(submitBtn);
      const discussBtn = document.createElement("button");
      discussBtn.type = "button";
      discussBtn.className = "qp-discuss-btn";
      discussBtn.textContent = "Discuss";
      discussBtn.onclick = () => openDirectDiscussForPrompt(prompt);
      actions.appendChild(discussBtn);
      const asideBtn = document.createElement("button");
      asideBtn.type = "button";
      asideBtn.className = "qp-aside-btn";
      asideBtn.textContent = "Aside";
      asideBtn.onclick = () =>
        openMobileAside({
          kind: "question",
          prompt_id: prompt.prompt_id,
          project_id: prompt.project_id || null,
          title: prompt.title || "Question Card",
          excerpt: [
            prompt.summary || "",
            ...(questions || []).map((q) => q.question + (q.options?.length ? " [" + q.options.map((o) => o.label).join(" / ") + "]" : "")),
          ].filter(Boolean).join("\n"),
        });
      actions.appendChild(asideBtn);
      actions.appendChild(dismissBtn);
      card.appendChild(actions);
      qContainers.forEach((fn) => fn());

      card.onsubmit = async (ev) => {
        ev.preventDefault();
        if (busy) return;
        const answers = questions.map((q) => {
          const sel = selections[q.id] || [];
          const txt = (otherText[q.id] || "").trim();
          const useOther = (q.options || []).length === 0 || !!otherActive[q.id] || txt.length > 0;
          return {
            question_id: q.id,
            selected: sel,
            other_text: useOther && txt.length > 0 ? txt : null,
          };
        });
        busy = true;
        submitBtn.textContent = "Submitting…";
        syncSubmitDisabled();
        try {
          const res = await fetch(
            state.baseUrl.replace(/\/$/, "") + `/v1/chat/questions/${encodeURIComponent(prompt.prompt_id)}/answer`,
            {
              method: "POST",
              headers: authHeaders(),
              body: JSON.stringify({ answers, destination: prompt.destination || "local_chat" }),
            }
          );
          const data = await res.json().catch(() => ({}));
          if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
          if (data.prompt) applyQuestionPromptUpdate(data.prompt);
          state.inboxAddressedCount += 1;
          showReelsToast("Answer submitted.");
          refreshExecutionInbox();
        } catch (err) {
          busy = false;
          submitBtn.textContent = prompt.source === "builder_harness" ? "Send to builder" : "Submit answer";
          errEl.textContent = String(err.message || err);
          errEl.style.display = "block";
          syncSubmitDisabled();
        }
      };

      dismissBtn.onclick = async () => {
        if (busy) return;
        busy = true;
        dismissBtn.textContent = "Dismissing…";
        syncSubmitDisabled();
        try {
          const res = await fetch(
            state.baseUrl.replace(/\/$/, "") + `/v1/chat/questions/${encodeURIComponent(prompt.prompt_id)}/dismiss`,
            {
              method: "POST",
              headers: authHeaders(),
              body: JSON.stringify({ reason: "Dismissed from mobile web" }),
            }
          );
          const data = await res.json().catch(() => ({}));
          if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
          if (data.prompt) applyQuestionPromptUpdate(data.prompt);
          state.inboxAddressedCount += 1;
          showReelsToast("Question dismissed.");
          refreshExecutionInbox();
        } catch (err) {
          busy = false;
          dismissBtn.textContent = "Dismiss";
          errEl.textContent = String(err.message || err);
          errEl.style.display = "block";
          syncSubmitDisabled();
        }
      };
    } else if (prompt.resolved_by) {
      const foot = document.createElement("div");
      foot.className = "qp-foot";
      foot.textContent = `Resolved by ${prompt.resolved_by}`;
      card.appendChild(foot);
    }

    return card;
  }

  function upsertEntry(entry) {
    // Reconcile optimistic send by idempotency_key or message_id
    if (entry.idempotency_key) {
      for (const [k, existing] of state.entries.entries()) {
        if (existing.idempotency_key === entry.idempotency_key && k !== entry.message_id) {
          state.entries.delete(k);
        }
      }
    }
    const key = entry.message_id || entry.localId;
    state.entries.set(key, entry);
  }

  function sortedEntries() {
    return Array.from(state.entries.values()).sort((a, b) => {
      const sa = a.seq > 0 ? a.seq : Number.MAX_SAFE_INTEGER;
      const sb = b.seq > 0 ? b.seq : Number.MAX_SAFE_INTEGER;
      if (sa !== sb) return sa - sb;
      return (a.createdMs || 0) - (b.createdMs || 0);
    });
  }

  function renderTimeline(stickToBottom) {
    const container = $("timeline");
    const wasNearBottom = stickToBottom || (container.scrollHeight - container.scrollTop - container.clientHeight < 110);
    const list = sortedEntries();
    $("load-older").classList.toggle("show", state.hasMore && list.length > 0);
    $("empty-state").style.display = list.length === 0 ? "block" : "none";

    // Rebuild message nodes cleanly while preserving load-older and empty-state
    Array.from(container.querySelectorAll(".msg-row")).forEach((n) => n.remove());

    for (const m of list) {
      const isUser = m.sender !== "assistant" && m.sender !== "system";
      const row = document.createElement("div");
      row.className = "msg-row " + (isUser ? "user" : "assistant");

      const bubble = document.createElement("div");
      bubble.className = "bubble" + (isUser ? "" : " md");
      if (isUser) {
        bubble.textContent = m.content;
      } else {
        const widgets = Array.isArray(m.widgets) ? m.widgets : [];
        bubble.innerHTML = renderMarkdown(m.content) + widgets.map(renderWidget).join("");
        for (const w of widgets) {
          if (w && w.widget === "question_prompt") {
            bubble.appendChild(renderQuestionPromptNode(w));
          } else if (w && w.widget === "goal_dispatch_notice") {
            bubble.appendChild(renderGoalDispatchNode(w));
          } else if (w && w.widget === "artifact_gallery") {
            bubble.appendChild(renderArtifactGalleryNode(w));
          }
        }
      }
      row.appendChild(bubble);

      const meta = document.createElement("div");
      meta.className = "msg-meta";
      const timeStr = m.created_at ? new Date(m.created_at).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" }) : "";
      if (m.delivery === "sending") {
        meta.textContent = "Sending…";
      } else if (m.delivery === "failed") {
        meta.innerHTML = `<span>Failed</span>`;
        const retry = document.createElement("button");
        retry.className = "retry-btn";
        retry.type = "button";
        retry.textContent = "Retry";
        retry.onclick = () => sendOptimistic(m.content, m.localId, m.idempotency_key);
        meta.appendChild(retry);
      } else if (m.processingError) {
        meta.innerHTML = `<span style="color:#fca5a5;">Failed (${escapeHtml(m.failedStage || "processing")}): ${escapeHtml(m.processingError)}</span>`;
        if (m.actionableHint) {
          const hint = document.createElement("div");
          hint.style.cssText = "font-size:11px;color:var(--muted);margin-top:2px;";
          hint.textContent = m.actionableHint;
          meta.appendChild(hint);
        }
        if (m.retryable !== false) {
          const retry = document.createElement("button");
          retry.className = "retry-btn";
          retry.type = "button";
          retry.textContent = "Retry";
          retry.onclick = () => retryProcessing(m.message_id);
          meta.appendChild(retry);
        }
      } else {
        const badges = [timeStr];
        if (!isUser && m.project_id) badges.push(m.project_id);
        const qWidgets = (Array.isArray(m.widgets) ? m.widgets : []).filter((w) => w && w.widget === "question_prompt");
        const allQuestionsResolved = qWidgets.length > 0 && qWidgets.every((w) => w.status && w.status !== "pending");
        if (m.requires_reply && !allQuestionsResolved) badges.push("awaiting reply");
        const metaText = document.createElement("span");
        metaText.textContent = badges.filter(Boolean).join(" · ");
        meta.appendChild(metaText);
        if (m.message_id) {
          const asideBtn = document.createElement("button");
          asideBtn.type = "button";
          asideBtn.className = "msg-aside-link";
          asideBtn.textContent = "Aside";
          asideBtn.onclick = () => {
            const qp = qWidgets[0] || null;
            openMobileAside({
              kind: qp ? "question" : "message",
              message_id: m.message_id,
              prompt_id: qp ? qp.prompt_id : null,
              project_id: m.project_id || (qp ? qp.project_id : null) || null,
              title: (qp && qp.title) || (m.project_id ? `${m.project_id} update` : isUser ? "Your message" : "Anvil message"),
              excerpt: String(m.content || "").slice(0, 700),
            });
          };
          meta.appendChild(asideBtn);
        }
      }
      row.appendChild(meta);
      container.appendChild(row);
    }

    if (wasNearBottom) {
      container.scrollTop = container.scrollHeight;
    }
  }

  function updateChatNoticesBarVisibility() {
    const bar = $("chat-notices-bar");
    if (!bar) return;
    const hasPending = $("chat-pending-pill")?.classList.contains("show");
    const hasInbox = $("chat-inbox-banner")?.classList.contains("show");
    bar.classList.toggle("show", Boolean(hasPending || hasInbox));
  }

  function renderPending() {
    const bar = $("pending-bar");
    const pill = $("chat-pending-pill");
    const pillText = $("chat-pending-pill-text");
    const sheetTitle = $("pending-sheet-title");
    const backdrop = $("pending-backdrop");
    bar.innerHTML = "";
    const inlineOpenIds = new Set();
    for (const entry of state.entries.values()) {
      for (const w of (entry.widgets || [])) {
        if (w && w.widget === "question_prompt" && w.status === "pending") {
          inlineOpenIds.add(w.prompt_id);
        }
      }
    }
    const waitingHandoffs = Array.from(state.handoffs.values()).filter(
      (s) => s && s.status === "waiting_for_user"
    );
    const isGenericBlockerQuestion = (q) => {
      const norm = String(q || "").trim().replace(/[?.!]+$/, "").toLowerCase();
      return (
        norm === "how would you like to proceed" ||
        norm === "what would you like to do" ||
        norm === "how should we proceed" ||
        norm === "how should i proceed" ||
        norm === "please confirm how to proceed"
      );
    };
    const isCoveredByHandoff = (p) => {
      if (p.kind !== "blocker" || p.question_prompt || (Array.isArray(p.choices) && p.choices.length > 0)) {
        return false;
      }
      const body = String(p.content || "");
      return waitingHandoffs.some(
        (h) =>
          (h.session_id && body.includes(h.session_id)) ||
          (h.project_id && p.project_id && String(h.project_id).toLowerCase() === String(p.project_id).toLowerCase())
      );
    };
    const open = state.pendingReplies.filter(
      (p) =>
        !p.resolved &&
        !(p.question_prompt && inlineOpenIds.has(p.question_prompt.prompt_id)) &&
        !isCoveredByHandoff(p)
    );
    if (pill && pillText) {
      if (open.length === 1) {
        const proj = open[0].project_id ? ` · ${open[0].project_id}` : "";
        pillText.textContent = `1 Question${proj}`;
      } else {
        pillText.textContent = `${open.length} Questions`;
      }
      pill.classList.toggle("show", open.length > 0);
    }
    if (sheetTitle) {
      sheetTitle.textContent = open.length === 1 ? "1 Question Waiting" : `${open.length} Questions Waiting`;
    }
    if (backdrop && open.length === 0) {
      backdrop.classList.remove("show");
    }
    updateChatNoticesBarVisibility();
    for (const p of open) {
      const card = document.createElement("div");
      card.className = "pending-card";
      if (p.question_prompt) {
        card.appendChild(renderQuestionPromptNode(p.question_prompt));
        bar.appendChild(card);
        continue;
      }
      const title = document.createElement("div");
      title.className = "pending-title";
      title.textContent = (p.project_id ? `[${p.project_id}] ` : "") + (p.title || p.kind || "Needs reply");
      card.appendChild(title);

      const q = document.createElement("div");
      q.className = "pending-q";
      const useContent =
        !p.question || (p.kind === "blocker" && isGenericBlockerQuestion(p.question));
      q.textContent = useContent ? (p.content || p.question || "") : p.question;
      card.appendChild(q);

      const row = document.createElement("div");
      row.className = "choice-row";
      if (Array.isArray(p.choices) && p.choices.length > 0) {
        for (const ch of p.choices) {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "choice-btn";
          btn.textContent = ch;
          btn.onclick = () => replyPending(p.message_id, ch);
          row.appendChild(btn);
        }
      }
      const pAsideBtn = document.createElement("button");
      pAsideBtn.type = "button";
      pAsideBtn.className = "msg-aside-link";
      pAsideBtn.textContent = "Aside";
      pAsideBtn.onclick = () => {
        if (backdrop) backdrop.classList.remove("show");
        openMobileAside({
          kind: p.question_prompt ? "question" : "message",
          message_id: p.message_id,
          prompt_id: p.question_prompt ? p.question_prompt.prompt_id : null,
          project_id: p.project_id || null,
          title: p.title || "Pending question",
          excerpt: String(p.content || p.question || "").slice(0, 700),
        });
      };
      row.appendChild(pAsideBtn);
      card.appendChild(row);
      bar.appendChild(card);
    }
  }

  function setActivity(activity) {
    const bar = $("activity-bar");
    const txt = $("activity-text");
    if (!activity || activity.state === "idle") {
      bar.classList.remove("show");
      return;
    }
    if (activity.state === "buffering") {
      txt.textContent = `Buffering burst (${activity.count || 1})…`;
    } else if (activity.state === "thinking") {
      txt.textContent = activity.summary ? `Thinking: ${activity.summary}` : "Thinking…";
    } else if (activity.state === "composing") {
      txt.textContent = "Composing reply…";
    } else {
      txt.textContent = "Working…";
    }
    bar.classList.add("show");
  }

  function renderHandoffs() {
    const bar = $("handoff-bar");
    if (!bar) return;
    const waiting = Array.from(state.handoffs.values()).filter((s) => s.status === "waiting_for_user");
    bar.classList.toggle("show", waiting.length > 0);
    bar.innerHTML = "";
    for (const s of waiting) {
      const card = document.createElement("div");
      card.className = "handoff-card";
      const projectPill = s.project_id
        ? `<span class="handoff-pill">${escapeHtml(s.project_id)}</span>`
        : "";
      card.innerHTML = `<div class="handoff-row"><strong>${escapeHtml(s.title)}</strong>${projectPill}<span class="handoff-pill">${escapeHtml(s.node_label)}</span><span class="handoff-pill">${escapeHtml(s.backend)}</span></div><div style="font-size:12px;color:var(--muted);">${escapeHtml(s.reason)}</div>`;
      const row = document.createElement("div");
      row.className = "handoff-row";
      const openBtn = document.createElement("button");
      openBtn.type = "button";
      openBtn.className = "handoff-btn";
      openBtn.textContent = s.interactive_stream ? "Open Live Browser" : "Open Handoff";
      openBtn.onclick = () => openHandoffModal(s.session_id);
      row.appendChild(openBtn);
      if (s.oauth_url) {
        const link = document.createElement("a");
        link.className = "handoff-btn ghost";
        link.href = s.oauth_url;
        link.target = "_blank";
        link.rel = "noreferrer";
        link.textContent = "OAuth URL ↗";
        row.appendChild(link);
      }
      const doneBtn = document.createElement("button");
      doneBtn.type = "button";
      doneBtn.className = "handoff-btn ghost";
      doneBtn.textContent = "Done";
      doneBtn.onclick = () => completeMobileHandoff(s.session_id);
      row.appendChild(doneBtn);
      card.appendChild(row);
      bar.appendChild(card);
    }
    if (typeof renderPendingReplies === "function") renderPendingReplies();
  }

  async function apiPostJson(path, body) {
    const headers = { "Content-Type": "application/json" };
    if (state.token) headers["Authorization"] = `Bearer ${state.token}`;
    const res = await fetch(`${state.baseUrl.replace(/\/$/, "")}${path}`, {
      method: "POST",
      headers,
      body: JSON.stringify(body || {}),
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
    return data;
  }

  async function refreshMobileHandoffFrame() {
    if (!state.activeHandoffId) return;
    try {
      const payload = await apiGet(`/v1/browser/handoffs/${encodeURIComponent(state.activeHandoffId)}/frame`);
      const frame = payload.frame || payload;
      if (frame && frame.image_base64) {
        state.activeHandoffFrame = frame;
        const img = $("hm-img");
        img.src = `data:${frame.mime_type || "image/jpeg"};base64,${frame.image_base64}`;
        img.style.display = "block";
        $("hm-empty").style.display = "none";
        $("hm-status").textContent = `${frame.page_title || ""} ${frame.current_url || ""}`.trim();
      }
    } catch (err) {
      const msg = String(err.message || err);
      if (msg.includes("unknown browser handoff session")) {
        clearInterval(state.handoffTimer);
        state.handoffTimer = null;
        if (state.activeHandoffId) state.handoffs.delete(state.activeHandoffId);
        renderHandoffs();
        $("hm-status").textContent = "This browser handoff session expired (for example after a daemon restart). Start a fresh handoff to continue.";
      } else {
        $("hm-status").textContent = msg;
      }
    }
  }

  function openHandoffModal(sessionId) {
    const s = state.handoffs.get(sessionId);
    if (!s) return;
    state.activeHandoffId = sessionId;
    state.activeHandoffFrame = null;
    $("hm-title").textContent = `${s.title} (${s.node_label})`;
    $("hm-reason").textContent = s.reason || "";
    $("hm-img").style.display = "none";
    $("hm-empty").style.display = "block";
    $("hm-status").textContent = "";
    const oauthLink = $("hm-oauth-link");
    if (s.oauth_url) {
      oauthLink.href = s.oauth_url;
      oauthLink.style.display = "inline-block";
    } else {
      oauthLink.style.display = "none";
    }
    $("handoff-backdrop").classList.add("show");
    clearInterval(state.handoffTimer);
    if (s.interactive_stream) {
      refreshMobileHandoffFrame();
      state.handoffTimer = setInterval(refreshMobileHandoffFrame, 1800);
    } else {
      $("hm-empty").textContent = "Use OAuth link or paste callback URL below.";
    }
  }

  function closeHandoffModal() {
    clearInterval(state.handoffTimer);
    state.handoffTimer = null;
    state.activeHandoffId = null;
    $("handoff-backdrop").classList.remove("show");
  }

  async function sendMobileHandoffInput(input) {
    if (!state.activeHandoffId) return;
    try {
      const payload = await apiPostJson(`/v1/browser/handoffs/${encodeURIComponent(state.activeHandoffId)}/input`, input);
      const frame = payload.frame || payload;
      if (frame && frame.image_base64) {
        state.activeHandoffFrame = frame;
        const img = $("hm-img");
        img.src = `data:${frame.mime_type || "image/jpeg"};base64,${frame.image_base64}`;
        img.style.display = "block";
        $("hm-empty").style.display = "none";
      }
    } catch (err) {
      $("hm-status").textContent = String(err.message || err);
    }
  }

  async function completeMobileHandoff(sessionId) {
    try {
      const payload = await apiPostJson(`/v1/browser/handoffs/${encodeURIComponent(sessionId)}/complete`, {
        note: "Completed from Mobile PWA",
      });
      if (payload && payload.session_id) state.handoffs.set(payload.session_id, payload);
      renderHandoffs();
      if (state.activeHandoffId === sessionId) closeHandoffModal();
    } catch (err) {
      const msg = String(err.message || err);
      if (msg.includes("unknown browser handoff session")) {
        state.handoffs.delete(sessionId);
        renderHandoffs();
        if (state.activeHandoffId === sessionId) closeHandoffModal();
      } else {
        $("hm-status").textContent = msg;
      }
    }
  }

  function renderOpsStreams() {
    const bar = $("ops-stream-bar");
    if (!bar) return;
    const all = Array.from(state.opsRuns.values()).filter(
      (r) => r.status === "running" || (r.updatedMs || 0) > state.opsDismissedBeforeMs
    );
    bar.classList.toggle("show", all.length > 0);
    if (all.length === 0) {
      bar.innerHTML = "";
      return;
    }
    const recent = all.slice(-4);
    const activeCount = recent.filter((r) => r.status === "running").length;
    bar.innerHTML = "";

    const head = document.createElement("div");
    head.className = "ops-bar-head";
    head.innerHTML = `<span>${activeCount > 0 ? `Live Ops Code Stream (${activeCount} running)` : `Recent Ops Output (${recent.length})`}</span>`;
    const actions = document.createElement("div");
    actions.className = "ops-bar-actions";
    if (activeCount === 0) {
      const hide = document.createElement("button");
      hide.type = "button";
      hide.className = "ops-mini-btn";
      hide.textContent = "Hide";
      hide.onclick = () => { state.opsDismissedBeforeMs = Date.now(); renderOpsStreams(); };
      actions.appendChild(hide);
    }
    head.appendChild(actions);
    bar.appendChild(head);

    for (const r of recent) {
      const card = document.createElement("div");
      card.className = `ops-run-card ${r.status}`;

      const rhead = document.createElement("div");
      rhead.className = "ops-run-head";
      const statusText = r.status === "running"
        ? "LIVE"
        : r.status === "ok"
          ? `exit 0${r.durationMs != null ? ` · ${r.durationMs}ms` : ""}`
          : r.status === "cancelled"
            ? "CANCELLED"
            : r.status === "timed_out"
              ? "TIMEOUT"
              : `exit ${r.exitCode ?? -1}`;
      rhead.innerHTML = `<div class="ops-run-meta"><span class="ops-run-node">${escapeHtml(r.nodeLabel)}</span><span class="ops-run-lang">${escapeHtml(r.language)}</span><span class="ops-run-status ${escapeHtml(r.status)}">${escapeHtml(statusText)}</span></div>`;
      if (r.status === "running") {
        const stop = document.createElement("button");
        stop.type = "button";
        stop.className = "ops-stop-btn";
        stop.textContent = "Stop";
        stop.onclick = () => { apiRpc({ op: "cancel_ops_code", exec_id: r.execId }).catch(() => {}); };
        rhead.appendChild(stop);
      }
      card.appendChild(rhead);

      const fullCmd = (r.code && r.code.trim()) ? r.code : (r.codePreview || "");
      const singleCmd = r.codePreview || (fullCmd.split(/\r?\n/)[0] || "");
      if (fullCmd) {
        const isExpanded = state.opsExpandedCmdKeys.has(r.key);
        const wrap = document.createElement("div");
        wrap.className = "ops-run-preview-wrap";
        const barRow = document.createElement("div");
        barRow.className = "ops-run-preview-bar";

        const prev = document.createElement("button");
        prev.type = "button";
        prev.className = "ops-run-preview";
        prev.textContent = isExpanded ? "$ Full command" : ("$ " + singleCmd);
        prev.onclick = () => {
          if (state.opsExpandedCmdKeys.has(r.key)) state.opsExpandedCmdKeys.delete(r.key);
          else state.opsExpandedCmdKeys.add(r.key);
          renderOpsStreams();
        };
        barRow.appendChild(prev);

        const acts = document.createElement("div");
        acts.className = "ops-run-preview-actions";
        const toggleBtn = document.createElement("button");
        toggleBtn.type = "button";
        toggleBtn.className = "ops-run-preview-btn";
        toggleBtn.textContent = isExpanded ? "Hide ▴" : "Full ▾";
        toggleBtn.onclick = prev.onclick;
        acts.appendChild(toggleBtn);

        const copyBtn = document.createElement("button");
        copyBtn.type = "button";
        copyBtn.className = "ops-run-preview-btn";
        copyBtn.textContent = "Copy";
        copyBtn.onclick = () => {
          if (navigator.clipboard && navigator.clipboard.writeText) {
            navigator.clipboard.writeText(fullCmd).then(() => {
              copyBtn.textContent = "Copied";
              setTimeout(() => { copyBtn.textContent = "Copy"; }, 1400);
            }).catch(() => {});
          }
        };
        acts.appendChild(copyBtn);
        barRow.appendChild(acts);
        wrap.appendChild(barRow);

        if (isExpanded) {
          const fullPre = document.createElement("pre");
          fullPre.className = "ops-run-preview-full";
          fullPre.textContent = fullCmd;
          wrap.appendChild(fullPre);
        }
        card.appendChild(wrap);
      }

      const out = document.createElement("pre");
      out.className = "ops-run-out";
      if (!r.chunks.length && !r.error) {
        out.textContent = r.status === "running" ? "Streaming output…" : "(no output)";
      } else {
        for (const ch of r.chunks) {
          const sp = document.createElement("span");
          if (ch.stream === "stderr") sp.className = "ops-run-err";
          sp.textContent = ch.data;
          out.appendChild(sp);
        }
        if (r.error) {
          const errSp = document.createElement("span");
          errSp.className = "ops-run-err";
          errSp.textContent = "\n[error] " + r.error;
          out.appendChild(errSp);
        }
      }
      card.appendChild(out);
      bar.appendChild(card);
      out.scrollTop = out.scrollHeight;
    }
    bar.scrollTop = bar.scrollHeight;
  }

  function handleEnvelope(env) {
    if (!env || !env.event) return;
    if (env.cursor && env.cursor.seq > state.headCursor.seq) {
      state.headCursor = env.cursor;
      renderTopology();
    }
    const ev = env.event;
    if (ev.event === "user_message_accepted") {
      upsertEntry({
        seq: env.cursor.seq,
        message_id: ev.message_id,
        idempotency_key: ev.idempotency_key || null,
        sender: ev.sender || "user",
        content: ev.content,
        widgets: [],
        requires_reply: false,
        created_at: env.timestamp,
        createdMs: Date.parse(env.timestamp) || Date.now(),
        delivery: "sent",
      });
      renderTimeline(true);
    } else if (ev.event === "outbound_delivered") {
      upsertEntry({
        seq: env.cursor.seq,
        message_id: ev.message_id,
        sender: "assistant",
        project_id: ev.project_id || null,
        content: ev.content,
        widgets: ev.widgets || [],
        requires_reply: !!ev.requires_reply,
        created_at: env.timestamp,
        createdMs: Date.parse(env.timestamp) || Date.now(),
        delivery: "sent",
      });
      setActivity({ state: "idle" });
      renderTimeline(true);
      if (ev.requires_reply) {
        refreshPending();
        scheduleInboxRefresh();
      }
    } else if (ev.event === "chat_activity_changed") {
      setActivity(ev.activity);
    } else if (ev.event === "message_processing_failed") {
      setActivity({ state: "idle" });
      const ids = Array.isArray(ev.message_ids) ? ev.message_ids : [];
      for (const mid of ids) {
        const entry = state.entries.get(mid);
        if (entry) {
          entry.processingError = ev.error || "Processing failed";
          entry.failedStage = ev.stage || "categorization";
          entry.actionableHint = ev.actionable_hint || "";
          entry.retryable = ev.retryable !== false;
        }
      }
      renderTimeline(false);
      scheduleInboxRefresh();
    } else if (ev.event === "message_processing_retrying") {
      const entry = state.entries.get(ev.message_id);
      if (entry) {
        entry.processingError = null;
        entry.failedStage = null;
        entry.actionableHint = null;
      }
      setActivity({ state: "buffering", count: 1 });
      renderTimeline(false);
    } else if (ev.event === "pending_reply_resolved") {
      state.pendingReplies = state.pendingReplies.filter((p) => p.message_id !== ev.message_id);
      renderPending();
      scheduleInboxRefresh();
    } else if (ev.event === "question_prompt_updated") {
      if (ev.prompt) applyQuestionPromptUpdate(ev.prompt);
      scheduleInboxRefresh();
    } else if (ev.event === "goal_dispatch_updated" && ev.dispatch && ev.dispatch.id) {
      state.goalDispatches.set(ev.dispatch.id, ev.dispatch);
      renderTimeline(false);
      scheduleInboxRefresh();
    } else if (
      ev.event === "work_item_changed" ||
      ev.event === "workspace_sync_conflict_detected" ||
      ev.event === "inbox_steward_config_updated"
    ) {
      scheduleInboxRefresh();
    } else if (ev.event === "runtime_state_loaded") {
      const inp = $("msg-input");
      if (inp) state.draftsByProfile.set(state.activeProfileId, inp.value || "");
      const nextProfile = ev.active_profile_id || "main";
      state.activeProfileId = nextProfile;
      if (inp) inp.value = state.draftsByProfile.get(nextProfile) || "";
      state.entries.clear();
      state.opsRuns.clear();
      state.opsExpandedCmdKeys.clear();
      state.handoffs.clear();
      state.goalDispatches.clear();
      state.pendingReplies = [];
      state.headCursor = { term: 0, seq: 0 };
      state.oldestSeq = null;
      state.hasMore = false;
      setActivity({ state: "idle" });
      closeHandoffModal();
      hydrateAndConnect();
    } else if (ev.event === "ops_code_started") {
      const key = `${ev.exec_id}:${ev.target_node_id}`;
      state.opsRuns.set(key, {
        key,
        execId: ev.exec_id,
        nodeId: ev.target_node_id,
        nodeLabel: ev.target_node_label || ev.target_node_id,
        language: ev.language || "python",
        codePreview: ev.code_preview || "",
        code: ev.code || "",
        status: "running",
        exitCode: null,
        durationMs: null,
        error: null,
        chunks: [],
        updatedMs: Date.now(),
      });
      if (state.opsRuns.size > 16) {
        const oldestKey = state.opsRuns.keys().next().value;
        if (oldestKey) state.opsRuns.delete(oldestKey);
      }
      renderOpsStreams();
    } else if (ev.event === "ops_code_chunk") {
      const key = `${ev.exec_id}:${ev.target_node_id}`;
      let run = state.opsRuns.get(key);
      if (!run) {
        run = {
          key,
          execId: ev.exec_id,
          nodeId: ev.target_node_id,
          nodeLabel: ev.target_node_label || ev.target_node_id,
          language: "python",
          codePreview: "",
          status: "running",
          exitCode: null,
          durationMs: null,
          error: null,
          chunks: [],
          updatedMs: Date.now(),
        };
        state.opsRuns.set(key, run);
      }
      if (run.chunks.length < 300) {
        run.chunks.push({ stream: ev.stream || "stdout", data: ev.data || "" });
      }
      run.updatedMs = Date.now();
      renderOpsStreams();
    } else if (ev.event === "ops_code_finished") {
      const key = `${ev.exec_id}:${ev.target_node_id}`;
      let run = state.opsRuns.get(key);
      if (!run) {
        run = {
          key,
          execId: ev.exec_id,
          nodeId: ev.target_node_id,
          nodeLabel: ev.target_node_label || ev.target_node_id,
          language: ev.language || "python",
          codePreview: "",
          status: "ok",
          exitCode: null,
          durationMs: null,
          error: null,
          chunks: [],
          updatedMs: Date.now(),
        };
        state.opsRuns.set(key, run);
      }
      run.status = ev.cancelled ? "cancelled" : ev.timed_out ? "timed_out" : ev.ok ? "ok" : "failed";
      run.exitCode = ev.exit_code;
      run.durationMs = ev.duration_ms;
      run.error = ev.error || null;
      if (!run.chunks.length && ev.output_excerpt) {
        run.chunks.push({ stream: ev.ok ? "stdout" : "stderr", data: ev.output_excerpt + "\n" });
      }
      run.updatedMs = Date.now();
      renderOpsStreams();
    } else if (ev.event === "browser_handoff_updated" && ev.session) {
      state.handoffs.set(ev.session.session_id, ev.session);
      renderHandoffs();
      scheduleInboxRefresh();
    } else if (ev.event === "peer_status_changed" || ev.event === "leadership_changed") {
      apiGet("/v1/cluster").then((c) => { state.cluster = c; renderTopology(); }).catch(() => {});
    } else if (ev.event === "runtime_reset") {
      state.entries.clear();
      state.opsRuns.clear();
      state.opsExpandedCmdKeys.clear();
      state.handoffs.clear();
      state.goalDispatches.clear();
      closeHandoffModal();
      state.pendingReplies = [];
      state.headCursor = { term: 0, seq: 0 };
      state.oldestSeq = null;
      state.hasMore = false;
      renderHandoffs();
      renderOpsStreams();
      renderPending();
      renderTimeline(true);
    }
  }

  async function retryProcessing(messageId) {
    const entry = state.entries.get(messageId);
    if (entry) {
      entry.processingError = null;
      entry.failedStage = null;
      entry.actionableHint = null;
    }
    setActivity({ state: "buffering", count: 1 });
    renderTimeline(false);
    try {
      await apiRpc({
        op: "retry_message_processing",
        message_id: messageId,
        destination: DEST,
      });
    } catch (err) {
      setActivity({ state: "idle" });
      if (entry) {
        entry.processingError = String(err.message || err);
        entry.failedStage = "categorization";
        entry.retryable = true;
      }
      renderTimeline(false);
    }
  }

  async function refreshPending() {
    try {
      const data = await apiGet(`/v1/chat/pending?destination=${encodeURIComponent(DEST)}`);
      state.pendingReplies = data.items || [];
      renderPending();
    } catch {}
  }

  async function hydrateAndConnect() {
    clearTimeout(state.reconnectTimer);
    if (state.ws) { try { state.ws.close(); } catch {} state.ws = null; }
    setView("chat");
    setPhase("connecting");

    try {
      const [health, cluster, page, pending, handoffsResp, goalsResp, inboxResp, artifactsResp] = await Promise.all([
        apiGet("/v1/health"),
        apiGet("/v1/cluster"),
        apiGet(`/v1/chat/timeline?destination=${encodeURIComponent(DEST)}&limit=50`),
        apiGet(`/v1/chat/pending?destination=${encodeURIComponent(DEST)}`),
        apiGet("/v1/browser/handoffs").catch(() => ({ sessions: [] })),
        apiGet("/v1/goals").catch(() => ({ dispatches: [] })),
        apiGet("/v1/inbox").catch(() => ({ inbox: null })),
        apiGet("/v1/artifacts?limit=120").catch(() => ({ artifacts: [] })),
      ]);
      state.health = health;
      state.cluster = cluster;
      if (health && health.active_profile_id) {
        const inp = $("msg-input");
        if (inp && health.active_profile_id !== state.activeProfileId) {
          state.draftsByProfile.set(state.activeProfileId, inp.value || "");
          state.activeProfileId = health.active_profile_id;
          inp.value = state.draftsByProfile.get(state.activeProfileId) || "";
        } else {
          state.activeProfileId = health.active_profile_id;
        }
      }
      state.headCursor = page.head_cursor || health.head_cursor || { term: 0, seq: 0 };
      state.hasMore = !!page.has_more;
      state.oldestSeq = page.oldest_seq || null;
      state.entries.clear();
      for (const e of page.entries || []) {
        upsertEntry({ ...e, createdMs: Date.parse(e.created_at) || 0, delivery: "sent" });
      }
      state.handoffs.clear();
      for (const s of handoffsResp.sessions || []) {
        state.handoffs.set(s.session_id, s);
      }
      state.goalDispatches.clear();
      for (const d of goalsResp.dispatches || []) {
        if (d && d.id) state.goalDispatches.set(d.id, d);
      }
      state.artifactReadState.clear();
      for (const a of (artifactsResp && artifactsResp.artifacts) || []) {
        if (a && a.project_id && a.id) {
          state.artifactReadState.set(`${a.project_id}/${a.id}`, {
            viewed_at: a.viewed_at || null,
            view_count: a.view_count || 0,
          });
        }
      }
      state.pendingReplies = pending.items || [];
      if (inboxResp && inboxResp.inbox) {
        applyExecutionInbox(inboxResp.inbox);
      }
      renderTopology();
      renderHandoffs();
      renderPending();
      renderTimeline(true);
      $("aside-btn").style.display = "inline-flex";
      loadMobileAsides();
      openWebSocket();
    } catch (err) {
      if (String(err.message) === "UNAUTHORIZED") {
        setPhase("disconnected");
        showError("Saved token was rejected (401). Please pair again.");
        setView("pair");
        return;
      }
      setPhase("reconnecting");
      scheduleReconnect();
    }
  }

  function openWebSocket() {
    const wsBase = state.baseUrl.replace(/\/$/, "").replace(/^https:/, "wss:").replace(/^http:/, "ws:");
    const wsUrl = `${wsBase}/v1/ws`;
    const ws = new WebSocket(wsUrl);
    state.ws = ws;

    ws.onopen = () => {
      state.reconnectDelay = 1000;
      ws.send(JSON.stringify({
        request_id: "hello-1",
        op: "hello",
        protocol_version: 1,
        client: { client_id: "pwa-" + uuid().slice(0, 8), surface: "mobile", label: state.deviceLabel },
        ...(state.token ? { token: state.token } : {}),
      }));
    };

    ws.onmessage = (ev) => {
      let frame;
      try { frame = JSON.parse(ev.data); } catch { return; }
      if (frame.frame === "hello_ack") {
        setPhase("connected");
        ws.send(JSON.stringify({
          request_id: "sub-1",
          op: "subscribe",
          topics: ["chat", "cluster", "projects"],
          since: state.headCursor,
          destination: DEST,
        }));
      } else if (frame.frame === "event") {
        handleEnvelope(frame.envelope);
      } else if (frame.frame === "replay_progress") {
        setActivity({
          state: "thinking",
          summary: `Syncing events (${frame.replayed_count || 0}/${frame.total_to_replay || "?"})…`,
        });
      } else if (frame.frame === "replay_complete" && frame.head_cursor) {
        if (frame.complete !== false && frame.head_cursor.seq > state.headCursor.seq) {
          state.headCursor = frame.head_cursor;
        }
        setActivity({ state: "idle" });
        renderTopology();
      } else if (frame.frame === "response" && frame.ok === false && frame.error?.code === "unauthorized") {
        setPhase("disconnected");
        showError("Device token revoked or unauthorized.");
        setView("pair");
      }
    };

    ws.onclose = () => {
      if (state.ws !== ws) return;
      state.ws = null;
      if (state.token || state.localOpenAuth) {
        setPhase("reconnecting");
        scheduleReconnect();
      }
    };
    ws.onerror = () => { try { ws.close(); } catch {} };
  }

  function scheduleReconnect() {
    clearTimeout(state.reconnectTimer);
    const delay = state.reconnectDelay;
    state.reconnectDelay = Math.min(delay * 1.7, 15000);
    state.reconnectTimer = setTimeout(() => {
      if (state.token || state.localOpenAuth) hydrateAndConnect();
    }, delay);
  }

  async function sendOptimistic(content, existingLocalId, existingIdem, replyContext) {
    const trimmed = content.trim();
    if (!trimmed) return;
    const localId = existingLocalId || ("local-" + uuid().slice(0, 10));
    const idem = existingIdem || ("mob-" + uuid());
    upsertEntry({
      seq: 0,
      localId,
      message_id: localId,
      idempotency_key: idem,
      sender: "user",
      content: trimmed,
      widgets: [],
      requires_reply: false,
      reply_context: replyContext || null,
      created_at: new Date().toISOString(),
      createdMs: Date.now(),
      delivery: "sending",
    });
    renderTimeline(true);

    try {
      const resp = await apiRpc({
        op: "send_message",
        content: trimmed,
        destination: DEST,
        source_surface: "mobile",
        ...(state.targetWorker ? { target_worker: state.targetWorker } : {}),
        ...(replyContext ? { reply_context: replyContext } : {}),
      }, idem);
      if (resp.ok && resp.payload?.kind === "message_accepted") {
        state.entries.delete(localId);
        upsertEntry({
          seq: resp.payload.cursor?.seq || 0,
          message_id: resp.payload.message_id,
          idempotency_key: idem,
          sender: "user",
          content: trimmed,
          widgets: [],
          requires_reply: false,
          reply_context: replyContext || null,
          created_at: new Date().toISOString(),
          createdMs: Date.now(),
          delivery: "sent",
        });
        renderTimeline(true);
      } else {
        throw new Error(resp.error?.message || "send rejected");
      }
    } catch {
      const cur = state.entries.get(localId);
      if (cur) { cur.delivery = "failed"; renderTimeline(false); }
    }
  }

  async function replyPending(pendingMessageId, choiceText) {
    const pending = state.pendingReplies.find((p) => p.message_id === pendingMessageId);
    const replyContext = {
      reply_to_message_id: pendingMessageId,
      ...(pending?.project_id ? { project_id: pending.project_id } : {}),
      ...(pending?.title ? { question_title: pending.title } : {}),
      ...(pending?.question || pending?.content
        ? { question_preview: String(pending.question || pending.content).slice(0, 180) }
        : {}),
    };
    await sendOptimistic(choiceText, null, null, replyContext);
    try {
      await apiRpc({ op: "resolve_pending_reply", message_id: pendingMessageId });
      state.pendingReplies = state.pendingReplies.filter((p) => p.message_id !== pendingMessageId);
      renderPending();
    } catch {}
  }

  // Event bindings
  $("pair-btn").onclick = async () => {
    showError("");
    const baseUrl = $("input-url").value.trim().replace(/\/$/, "");
    const code = $("input-code").value.trim().toUpperCase();
    const label = $("input-label").value.trim() || "iPhone";
    if (!baseUrl || !code) { showError("Enter both Daemon URL and Pairing Code."); return; }
    $("pair-btn").disabled = true;
    try {
      const res = await fetch(baseUrl + "/v1/pair/claim", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ code, label, surface: "mobile" }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok || !data.token) {
        throw new Error(data.error || `Pairing failed (HTTP ${res.status})`);
      }
      state.baseUrl = baseUrl;
      state.token = data.token;
      state.deviceLabel = data.device?.label || label;
      saveCreds();
      await hydrateAndConnect();
    } catch (err) {
      showError(err.message || "Could not reach daemon");
    } finally {
      $("pair-btn").disabled = false;
    }
  };

  $("token-btn").onclick = async () => {
    showError("");
    const baseUrl = $("input-url").value.trim().replace(/\/$/, "");
    const tok = $("input-token").value.trim();
    const label = $("input-label").value.trim() || "iPhone";
    if (!baseUrl || !tok) { showError("Enter both Daemon URL and Bearer Token."); return; }
    state.baseUrl = baseUrl;
    state.token = tok;
    state.deviceLabel = label;
    saveCreds();
    await hydrateAndConnect();
  };

  $("composer").onsubmit = (e) => {
    e.preventDefault();
    const input = $("msg-input");
    const text = input.value;
    if (!text.trim()) return;
    input.value = "";
    input.style.height = "auto";
    sendOptimistic(text);
  };

  $("msg-input").addEventListener("input", (e) => {
    const el = e.target;
    el.style.height = "auto";
    el.style.height = Math.min(el.scrollHeight, 130) + "px";
  });

  $("load-older").onclick = async () => {
    if (state.loadingOlder || !state.oldestSeq) return;
    state.loadingOlder = true;
    $("load-older").textContent = "Loading…";
    try {
      const page = await apiGet(`/v1/chat/timeline?destination=${encodeURIComponent(DEST)}&before_seq=${state.oldestSeq}&limit=50`);
      state.hasMore = !!page.has_more;
      if (page.oldest_seq) state.oldestSeq = page.oldest_seq;
      for (const e of page.entries || []) {
        upsertEntry({ ...e, createdMs: Date.parse(e.created_at) || 0, delivery: "sent" });
      }
      renderTimeline(false);
    } finally {
      state.loadingOlder = false;
      $("load-older").textContent = "Load earlier messages";
    }
  };

  $("hm-hide").onclick = () => closeHandoffModal();
  $("handoff-backdrop").onclick = (e) => { if (e.target === $("handoff-backdrop")) closeHandoffModal(); };
  $("hm-snap").onclick = () => refreshMobileHandoffFrame();
  $("hm-img").onclick = (e) => {
    const img = $("hm-img");
    const frame = state.activeHandoffFrame;
    if (!img || !frame) return;
    const rect = img.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    const x = Math.round(((e.clientX - rect.left) / rect.width) * (frame.width || 1280));
    const y = Math.round(((e.clientY - rect.top) / rect.height) * (frame.height || 800));
    sendMobileHandoffInput({ action: "click", x, y });
  };
  $("hm-type").onclick = () => {
    const el = $("hm-text");
    if (!el || !el.value) return;
    const text = el.value;
    el.value = "";
    sendMobileHandoffInput({ action: "type_text", text });
  };
  $("hm-enter").onclick = () => sendMobileHandoffInput({ action: "key_press", key: "Enter" });
  $("hm-relay").onclick = async () => {
    const el = $("hm-oauth");
    if (!el || !el.value.trim() || !state.activeHandoffId) return;
    try {
      const res = await apiPostJson(`/v1/browser/handoffs/${encodeURIComponent(state.activeHandoffId)}/relay-oauth`, {
        callback_url: el.value.trim(),
      });
      $("hm-status").textContent = res.message || "OAuth callback relayed";
      el.value = "";
    } catch (err) {
      const msg = String(err.message || err);
      if (msg.includes("unknown browser handoff session")) {
        clearInterval(state.handoffTimer);
        state.handoffTimer = null;
        if (state.activeHandoffId) state.handoffs.delete(state.activeHandoffId);
        renderHandoffs();
        $("hm-status").textContent = "This browser handoff session expired (for example after a daemon restart). Start a fresh handoff to continue.";
      } else {
        $("hm-status").textContent = msg;
      }
    }
  };
  $("hm-done").onclick = () => { if (state.activeHandoffId) completeMobileHandoff(state.activeHandoffId); };

  $("settings-btn").onclick = () => { renderTopology(); $("sheet-backdrop").classList.add("show"); };

  async function callMobileRpc(op, fields) {
    const payload = await apiRpc({ op, ...(fields || {}) });
    if (payload && payload.ok === false) {
      const err = new Error((payload.error && payload.error.message) || `RPC ${op} failed`);
      err.code = (payload.error && payload.error.code) || null;
      throw err;
    }
    return (payload && payload.payload && payload.payload.value) || (payload && payload.payload) || payload;
  }

  function updateOfflineBanner() {
    state.offline = typeof navigator !== "undefined" ? !navigator.onLine : false;
    const banner = $("offline-banner");
    if (banner) {
      banner.classList.toggle("show", state.offline);
    }
  }

  function registerServiceWorker() {
    if (!("serviceWorker" in navigator)) {
      state.swStatus = "unsupported";
      return;
    }
    state.swStatus = "registering";
    navigator.serviceWorker
      .register("/mobile/sw.js", { scope: "/mobile" })
      .then((reg) => {
        state.swStatus = reg.active ? "active" : reg.installing ? "installing" : "registered";
        const infoSw = $("info-sw");
        if (infoSw) infoSw.textContent = state.swStatus;
        reg.addEventListener("updatefound", () => {
          const installing = reg.installing;
          if (!installing) return;
          installing.addEventListener("statechange", () => {
            if (installing.state === "installed" && navigator.serviceWorker.controller) {
              installing.postMessage({ type: "SKIP_WAITING" });
            }
          });
        });
      })
      .catch(() => {
        state.swStatus = "unavailable";
        const infoSw = $("info-sw");
        if (infoSw) infoSw.textContent = state.swStatus;
      });
  }

  $("tab-inbox-btn").onclick = () => setView("inbox");
  $("tab-chat-btn").onclick = () => setView("chat");
  if ($("tab-guidelines-btn")) {
    $("tab-guidelines-btn").onclick = () => setView("guidelines");
  }
  $("chat-inbox-banner").onclick = () => setView("inbox");
  if ($("chat-pending-pill")) {
    $("chat-pending-pill").onclick = () => $("pending-backdrop")?.classList.add("show");
  }
  if ($("pending-close-btn")) {
    $("pending-close-btn").onclick = () => $("pending-backdrop")?.classList.remove("show");
  }
  if ($("pending-inbox-btn")) {
    $("pending-inbox-btn").onclick = () => {
      $("pending-backdrop")?.classList.remove("show");
      setView("inbox");
    };
  }
  if ($("pending-backdrop")) {
    $("pending-backdrop").onclick = (e) => {
      if (e.target === $("pending-backdrop")) $("pending-backdrop").classList.remove("show");
    };
  }
  $("msg-input").addEventListener("focus", () => {
    $("chat-view")?.classList.add("composer-focused");
  });
  $("msg-input").addEventListener("blur", () => {
    $("chat-view")?.classList.remove("composer-focused");
  });
  $("close-sheet").onclick = () => $("sheet-backdrop").classList.remove("show");
  $("sheet-backdrop").onclick = (e) => { if (e.target === $("sheet-backdrop")) $("sheet-backdrop").classList.remove("show"); };
  $("reconnect-btn").onclick = () => { $("sheet-backdrop").classList.remove("show"); hydrateAndConnect(); };
  $("unpair-btn").onclick = () => {
    $("sheet-backdrop").classList.remove("show");
    clearTimeout(state.reconnectTimer);
    if (state.ws) { try { state.ws.close(); } catch {} state.ws = null; }
    clearCreds();
    state.entries.clear();
    state.pendingReplies = [];
    state.inbox = null;
    state.discussTurnsByEntry.clear();
    state.inboxAddressedCount = 0;
    state.hasSeededInboxNotifs = false;
    state.notifiedInboxKeys.clear();
    if (hooks.onResetGuidelines) hooks.onResetGuidelines();
    setPhase("disconnected");
    setView("pair");
  };

  window.addEventListener("offline", () => {
    updateOfflineBanner();
    setPhase("reconnecting");
  });
  window.addEventListener("online", () => {
    updateOfflineBanner();
    if (state.token || state.localOpenAuth) {
      hydrateAndConnect();
    }
  });

  // Boot: register PWA Service Worker and auto-connect in `--auth-mode local` or saved credentials.
  async function boot() {
    updateOfflineBanner();
    registerServiceWorker();
    const hasCodeInHash = loadCreds();
    if (state.token && !hasCodeInHash) {
      await hydrateAndConnect();
      return;
    }
    if (!hasCodeInHash) {
      try {
        const res = await fetch(state.baseUrl.replace(/\/$/, "") + "/v1/health");
        if (res.ok) {
          const h = await res.json();
          if (h && h.local_open_auth === true) {
            state.localOpenAuth = true;
            await hydrateAndConnect();
            return;
          }
        }
      } catch {}
    }
    setView("pair");
  }

  window.__anvilMobile = {
    $,
    DEST,
    state,
    hooks,
    getAuthScopes,
    hasScope,
    isAdmin,
    clearCreds,
    setView,
    setPhase,
    apiGet,
    apiPostJson,
    apiRpc,
    callMobileRpc,
    escapeHtml,
    renderMarkdown,
    inlineMd,
    renderQuestionPromptNode,
    updateChatNoticesBarVisibility,
    openHandoffModal,
    hydrateAndConnect,
    sendOptimistic,
    renderTopology,
    boot,
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", () => { boot(); });
  } else {
    setTimeout(() => { boot(); }, 0);
  }

})();
