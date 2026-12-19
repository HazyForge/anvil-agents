(() => {
  const app = window.__anvilMobile;
  if (!app) return;
  const { $, state, hooks, isAdmin, callMobileRpc, escapeHtml, renderMarkdown } = app;

  const gd = {
    section: "contexts", // "contexts" | "prompts" | "composition" | "skills" | "policies"
    selectedProjectId: "", // "" = All / Global
    projects: [],
    // Contexts
    contextsCatalog: null,
    contextsLoading: false,
    contextsError: null,
    contextsQuery: "",
    contextsFilter: "all", // all | guardrail | law | guidance | capability | builtin | templates | playbooks
    // Prompts
    promptsCatalog: null,
    promptsLoading: false,
    promptsError: null,
    promptsQuery: "",
    promptsFilter: "all",
    // Composition
    compMode: "preview", // preview | transparency | building
    compTarget: "builders",
    compHarness: "codex",
    compBuilding: "belt",
    compPreview: null,
    compReport: null,
    compBuildingSnap: null,
    compLoading: false,
    compError: null,
    // Skills
    skillsList: null,
    skillsProjectId: null,
    skillsLoading: false,
    skillsError: null,
    skillsQuery: "",
    skillsSource: "all",
    // Policies
    policies: null,
    policiesProjectId: null,
    policiesLoading: false,
    policiesError: null,
    // Reader sheet
    detail: null, // { title, sub, metaBadges, text, altText, altLabel, rawMode, showAlt }
    // Admin context editor
    editingContextId: null,
    toastTimer: null,
  };

  const COMP_TARGETS = [
    { id: "builders", role: "builder", label: "Builders" },
    { id: "project_manager", role: "project_manager", label: "Project Mgr" },
    { id: "system_ops", role: "system_ops", label: "System Ops" },
    { id: "specialists", role: "specialist", label: "Specialists" },
    { id: "human_trier", role: "human_trier", label: "Human Trier" },
    { id: "artifact_producer", role: "artifact_producer", label: "Artifact Prod" },
    { id: "master_driver", role: "master_driver", label: "Master Driver" },
    { id: "inbox_steward", role: "inbox_steward", label: "Inbox Steward" },
  ];

  const COMP_HARNESSES = [
    { id: "codex", label: "Codex" },
    { id: "claude", label: "Claude" },
    { id: "pi", label: "Pi" },
    { id: "agy", label: "Agy" },
    { id: "master", label: "Master" },
  ];

  function showGuidelinesToast(msg, isError) {
    const el = $("guidelines-toast");
    if (!el) return;
    el.textContent = String(msg || "");
    el.className = "gd-toast show" + (isError ? " err" : "");
    clearTimeout(gd.toastTimer);
    gd.toastTimer = setTimeout(() => el.classList.remove("show"), 3200);
  }

  function updateScopeBadge() {
    const pill = $("gd-scope-pill");
    const newBtn = $("gd-new-ctx-btn");
    const admin = isAdmin();
    if (pill) {
      pill.textContent = admin ? "Admin" : "Read-Only";
      pill.className = "gd-scope-pill " + (admin ? "admin" : "readonly");
    }
    if (newBtn) {
      newBtn.style.display = admin && gd.section === "contexts" ? "inline-flex" : "none";
    }
  }

  function fmtNum(n) {
    const num = Number(n || 0);
    return Number.isFinite(num) ? num.toLocaleString() : "0";
  }

  function fmtBytes(bytes) {
    const n = Number(bytes || 0);
    if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MiB`;
    if (n >= 1024) return `${Math.round(n / 1024)} KiB`;
    return `${n} B`;
  }

  function fmtError(err) {
    if (!err) return "Request failed.";
    if (err.code === "unauthorized") {
      return "Read-only token: this action requires Admin scope.";
    }
    if (String(err.message) === "UNAUTHORIZED") {
      return "Authentication failed (401). Please reconnect or pair again.";
    }
    return String(err.message || err);
  }

  function makeBadge(text, extraClass) {
    const sp = document.createElement("span");
    sp.className = "gd-badge" + (extraClass ? " " + extraClass : "");
    sp.textContent = String(text);
    return sp;
  }

  function renderProjectChips() {
    const row = $("gd-project-chips");
    if (!row) return;
    row.innerHTML = "";
    const items = [{ id: "", name: "All Projects" }, ...gd.projects];
    for (const p of items) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "gd-chip" + (gd.selectedProjectId === p.id ? " active" : "");
      btn.textContent = p.name || p.id;
      btn.onclick = () => {
        if (gd.selectedProjectId === p.id) return;
        gd.selectedProjectId = p.id;
        renderProjectChips();
        if (gd.section === "composition") loadComposition(true);
        else if (gd.section === "skills") loadSkills(true);
        else if (gd.section === "policies") loadPolicies(true);
        else renderSection();
      };
      row.appendChild(btn);
    }
  }

  async function ensureProjectsLoaded() {
    if (gd.projects.length > 0) return;
    try {
      const res = await callMobileRpc("list_projects", {});
      const list = Array.isArray(res?.projects) ? res.projects : [];
      gd.projects = list.map((p) => ({
        id: String(p.project_id || p.id || ""),
        name: String(p.name || p.project_id || ""),
      })).filter((p) => p.id);
      renderProjectChips();
    } catch {}
  }

  function setSection(sec) {
    gd.section = sec;
    document.querySelectorAll("#gd-subtabs .gd-subtab").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.section === sec);
    });
    updateScopeBadge();
    renderSection();
    loadActiveSection(false);
  }

  function loadActiveSection(force) {
    ensureProjectsLoaded();
    if (gd.section === "contexts") loadContexts(force);
    else if (gd.section === "prompts") loadPrompts(force);
    else if (gd.section === "composition") loadComposition(force);
    else if (gd.section === "skills") loadSkills(force);
    else if (gd.section === "policies") loadPolicies(force);
  }

  // ---- RPC Loaders ----

  async function loadContexts(force) {
    if (gd.contextsLoading) return;
    if (!force && gd.contextsCatalog) { renderSection(); return; }
    gd.contextsLoading = true;
    gd.contextsError = null;
    renderSection();
    try {
      gd.contextsCatalog = await callMobileRpc("list_composable_contexts", {});
    } catch (err) {
      gd.contextsError = fmtError(err);
    } finally {
      gd.contextsLoading = false;
      if (gd.section === "contexts") renderSection();
    }
  }

  async function loadPrompts(force) {
    if (gd.promptsLoading) return;
    if (!force && gd.promptsCatalog) { renderSection(); return; }
    gd.promptsLoading = true;
    gd.promptsError = null;
    renderSection();
    try {
      gd.promptsCatalog = await callMobileRpc("list_system_prompts", {});
    } catch (err) {
      gd.promptsError = fmtError(err);
    } finally {
      gd.promptsLoading = false;
      if (gd.section === "prompts") renderSection();
    }
  }

  async function loadComposition(force) {
    if (gd.compLoading) return;
    if (!force) {
      if (gd.compMode === "preview" && gd.compPreview) { renderSection(); return; }
      if (gd.compMode === "transparency" && gd.compReport) { renderSection(); return; }
      if (gd.compMode === "building" && gd.compBuildingSnap) { renderSection(); return; }
    }
    gd.compLoading = true;
    gd.compError = null;
    renderSection();
    const pid = gd.selectedProjectId || null;
    const targetMeta = COMP_TARGETS.find((t) => t.id === gd.compTarget) || COMP_TARGETS[0];
    const useHarness = gd.compTarget === "builders" || gd.compTarget === "master_driver";
    try {
      if (gd.compMode === "preview") {
        gd.compPreview = await callMobileRpc("preview_composed_contexts", {
          project_id: pid,
          target: gd.compTarget,
          harness: useHarness ? gd.compHarness : null,
          model: null,
          profile_id: null,
        });
      } else if (gd.compMode === "transparency") {
        gd.compReport = await callMobileRpc("inspect_context_composition", {
          project_id: pid,
          target_role: targetMeta.role,
          harness: useHarness ? gd.compHarness : null,
        });
      } else {
        gd.compBuildingSnap = await callMobileRpc("inspect_building_execution", {
          building_id: gd.compBuilding,
          limit: 12,
        });
      }
    } catch (err) {
      gd.compError = fmtError(err);
    } finally {
      gd.compLoading = false;
      if (gd.section === "composition") renderSection();
    }
  }

  async function loadSkills(force) {
    if (gd.skillsLoading) return;
    const pid = gd.selectedProjectId || null;
    if (!force && gd.skillsList && gd.skillsProjectId === pid) { renderSection(); return; }
    gd.skillsLoading = true;
    gd.skillsError = null;
    renderSection();
    try {
      const res = await callMobileRpc("list_available_skills", { project_id: pid });
      gd.skillsList = Array.isArray(res?.skills) ? res.skills : [];
      gd.skillsProjectId = pid;
    } catch (err) {
      gd.skillsError = fmtError(err);
    } finally {
      gd.skillsLoading = false;
      if (gd.section === "skills") renderSection();
    }
  }

  async function loadPolicies(force) {
    if (gd.policiesLoading) return;
    const pid = gd.selectedProjectId || null;
    if (!force && gd.policies && gd.policiesProjectId === pid) { renderSection(); return; }
    gd.policiesLoading = true;
    gd.policiesError = null;
    renderSection();
    try {
      gd.policies = await callMobileRpc("get_runtime_policies", { project_id: pid });
      gd.policiesProjectId = pid;
      if (!pid && Array.isArray(gd.policies?.projects) && gd.policies.projects.length > 0 && gd.projects.length === 0) {
        gd.projects = gd.policies.projects.map((p) => ({ id: p.project_id, name: p.project_name || p.project_id }));
        renderProjectChips();
      }
    } catch (err) {
      gd.policiesError = fmtError(err);
    } finally {
      gd.policiesLoading = false;
      if (gd.section === "policies") renderSection();
    }
  }

  // ---- Document Reader Bottom Sheet (SKILL.md, System Prompts, Directives) ----

  function openDetailSheet(opts) {
    gd.detail = {
      title: opts.title || "Document",
      sub: opts.sub || "",
      metaBadges: opts.metaBadges || [],
      text: opts.text || "",
      altText: opts.altText || null,
      altLabel: opts.altLabel || "Baseline",
      primaryLabel: opts.primaryLabel || "Active",
      rawMode: !!opts.defaultRaw,
      showAlt: false,
      loading: !!opts.loading,
      error: opts.error || null,
    };
    renderDetailSheet();
    $("guideline-detail-backdrop").classList.add("show");
  }

  function renderDetailSheet() {
    const d = gd.detail;
    if (!d) return;
    $("gd-detail-title").textContent = d.title;
    $("gd-detail-sub").textContent = d.sub || "";

    const modeBtn = $("gd-detail-mode-btn");
    if (d.altText) {
      modeBtn.style.display = "inline-block";
      modeBtn.textContent = d.showAlt ? d.primaryLabel : d.altLabel;
    } else if (!d.loading && !d.error && d.text) {
      modeBtn.style.display = "inline-block";
      modeBtn.textContent = d.rawMode ? "Formatted" : "Raw";
    } else {
      modeBtn.style.display = "none";
    }

    const meta = $("gd-detail-meta");
    meta.innerHTML = "";
    for (const b of d.metaBadges) {
      meta.appendChild(makeBadge(b.label, b.cls || ""));
    }
    meta.style.display = d.metaBadges.length ? "flex" : "none";

    const body = $("gd-detail-body");
    body.innerHTML = "";
    if (d.loading) {
      const empty = document.createElement("div");
      empty.className = "gd-empty";
      empty.textContent = "Loading from Leader…";
      body.appendChild(empty);
      return;
    }
    if (d.error) {
      const err = document.createElement("div");
      err.className = "gd-banner err";
      err.textContent = d.error;
      body.appendChild(err);
      return;
    }
    const content = d.showAlt && d.altText ? d.altText : d.text;
    if (!content) {
      const empty = document.createElement("div");
      empty.className = "gd-empty";
      empty.textContent = "No content available.";
      body.appendChild(empty);
      return;
    }
    if (d.rawMode || d.showAlt) {
      const pre = document.createElement("pre");
      pre.className = "gd-raw-pre";
      pre.textContent = content;
      body.appendChild(pre);
    } else {
      const md = document.createElement("div");
      md.className = "md";
      md.innerHTML = renderMarkdown(content);
      body.appendChild(md);
    }
  }

  async function openSkillViewer(skillName, sourceHint) {
    const pid = gd.selectedProjectId || null;
    openDetailSheet({
      title: skillName,
      sub: sourceHint ? `Leader FS · ${sourceHint}` : "Leader filesystem skill",
      metaBadges: [{ label: "SKILL.md", cls: "mono" }],
      loading: true,
    });
    try {
      const res = await callMobileRpc("get_skill_content", {
        skill_name: skillName,
        project_id: pid,
        source: sourceHint || null,
      });
      const badges = [
        { label: res.source || sourceHint || "skill", cls: "guidance" },
        { label: `~${fmtNum(res.estimated_tokens)} tok`, cls: "mono" },
        { label: `${fmtNum(res.chars)} chars`, cls: "mono" },
      ];
      if (res.truncated) badges.push({ label: "Truncated", cls: "warn" });
      if (res.path) badges.push({ label: res.path, cls: "mono" });
      gd.detail = {
        ...gd.detail,
        title: res.name || skillName,
        sub: res.description || "Leader filesystem SKILL.md",
        metaBadges: badges,
        text: res.content_md || "",
        loading: false,
        error: null,
        rawMode: false,
      };
      renderDetailSheet();
    } catch (err) {
      gd.detail = {
        ...gd.detail,
        loading: false,
        error: fmtError(err),
      };
      renderDetailSheet();
    }
  }

  // ---- Admin Context Editor (strictly gated on AuthScope::Admin) ----

  function openContextEditor(existing) {
    if (!isAdmin()) {
      showGuidelinesToast("Editing contexts requires Admin scope.", true);
      return;
    }
    gd.editingContextId = existing ? existing.id : null;
    $("gd-edit-title").textContent = existing ? `Edit · ${existing.name || existing.id}` : "New Composable Context";
    $("gd-edit-error").classList.remove("show");
    $("gd-edit-error").textContent = "";
    $("gd-edit-name").value = existing?.name || "";
    $("gd-edit-id").value = existing?.id || "";
    $("gd-edit-id").readOnly = !!existing;
    $("gd-edit-kind").value = existing?.kind || "law";
    $("gd-edit-scope").value = existing?.scope || "global";
    $("gd-edit-priority").value = existing?.priority != null ? String(existing.priority) : "70";
    $("gd-edit-desc").value = existing?.description || "";
    $("gd-edit-targets").value = Array.isArray(existing?.targets) && existing.targets.length
      ? existing.targets.join(", ")
      : "auto";
    $("gd-edit-projects").value = Array.isArray(existing?.bound_projects)
      ? existing.bound_projects.join(", ")
      : (gd.selectedProjectId || "");
    $("gd-edit-skills").value = Array.isArray(existing?.skills) ? existing.skills.join(", ") : "";
    $("gd-edit-directive").value = existing?.directive || "";
    $("gd-edit-enabled").checked = existing ? existing.enabled !== false : true;
    $("gd-edit-delete-btn").style.display = existing && !existing.builtin ? "inline-block" : "none";
    $("guideline-edit-backdrop").classList.add("show");
  }

  async function saveContextFromEditor(ev) {
    ev.preventDefault();
    if (!isAdmin()) {
      showGuidelinesToast("Read-only token: editing requires Admin scope.", true);
      return;
    }
    const splitCsv = (s) => String(s || "").split(",").map((x) => x.trim()).filter(Boolean);
    const name = $("gd-edit-name").value.trim();
    const directive = $("gd-edit-directive").value.trim();
    if (!name || !directive) {
      $("gd-edit-error").textContent = "Name and directive are required.";
      $("gd-edit-error").classList.add("show");
      return;
    }
    const rawId = $("gd-edit-id").value.trim();
    const id = rawId || name.toLowerCase().replace(/[^a-z0-9_]+/g, "-").replace(/^-+|-+$/g, "") || "context";
    const targets = splitCsv($("gd-edit-targets").value);
    const contextPayload = {
      id,
      name,
      description: $("gd-edit-desc").value.trim(),
      kind: $("gd-edit-kind").value,
      scope: $("gd-edit-scope").value,
      targets: targets.length ? targets : ["auto"],
      priority: Number($("gd-edit-priority").value || 70),
      directive,
      skills: splitCsv($("gd-edit-skills").value),
      bound_projects: splitCsv($("gd-edit-projects").value),
      enabled: $("gd-edit-enabled").checked,
    };
    const saveBtn = $("gd-edit-save-btn");
    saveBtn.disabled = true;
    try {
      await callMobileRpc("upsert_composable_context", { context: contextPayload });
      $("guideline-edit-backdrop").classList.remove("show");
      showGuidelinesToast(`Saved context "${name}".`);
      gd.contextsCatalog = null;
      gd.compPreview = null;
      loadContexts(true);
    } catch (err) {
      $("gd-edit-error").textContent = fmtError(err);
      $("gd-edit-error").classList.add("show");
    } finally {
      saveBtn.disabled = false;
    }
  }

  async function toggleContextEnabled(ctx) {
    if (!isAdmin()) {
      showGuidelinesToast("Read-only token: toggling contexts requires Admin scope.", true);
      return;
    }
    try {
      await callMobileRpc("upsert_composable_context", {
        context: { ...ctx, enabled: !ctx.enabled },
      });
      showGuidelinesToast(`${ctx.name || ctx.id} ${ctx.enabled ? "disabled" : "enabled"}.`);
      gd.contextsCatalog = null;
      gd.compPreview = null;
      loadContexts(true);
    } catch (err) {
      showGuidelinesToast(fmtError(err), true);
    }
  }

  async function deleteContextById(ctx) {
    if (!isAdmin()) {
      showGuidelinesToast("Read-only token: deleting contexts requires Admin scope.", true);
      return;
    }
    if (!window.confirm(`Delete context "${ctx.name || ctx.id}"?`)) return;
    try {
      await callMobileRpc("delete_composable_context", { context_id: ctx.id });
      $("guideline-edit-backdrop").classList.remove("show");
      showGuidelinesToast(`Deleted "${ctx.name || ctx.id}".`);
      gd.contextsCatalog = null;
      gd.compPreview = null;
      loadContexts(true);
    } catch (err) {
      showGuidelinesToast(fmtError(err), true);
    }
  }

  // ---- Section Renderers ----

  function renderLoadingOrError(body, loading, error, retryFn, emptyMsg) {
    if (error) {
      const box = document.createElement("div");
      box.className = "gd-banner err";
      const txt = document.createElement("span");
      txt.textContent = error;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "gd-mini-btn";
      btn.textContent = "Retry";
      btn.onclick = retryFn;
      box.appendChild(txt);
      box.appendChild(btn);
      body.appendChild(box);
      return true;
    }
    if (loading) {
      const el = document.createElement("div");
      el.className = "gd-empty";
      el.textContent = emptyMsg || "Loading from Leader via /v1/rpc…";
      body.appendChild(el);
      return true;
    }
    return false;
  }

  function renderContextsSection(body) {
    const admin = isAdmin();
    if (!admin) {
      const ro = document.createElement("div");
      ro.className = "gd-banner";
      ro.textContent = "Read-only mode (view/execute scope). Editing or toggling contexts requires an Admin token.";
      body.appendChild(ro);
    }
    if (renderLoadingOrError(body, gd.contextsLoading && !gd.contextsCatalog, gd.contextsError, () => loadContexts(true), "Loading contexts from Leader…")) {
      return;
    }
    const cat = gd.contextsCatalog || {};
    const contexts = Array.isArray(cat.contexts) ? cat.contexts : [];
    const builtins = Array.isArray(cat.process_contexts) ? cat.process_contexts : [];
    const templates = Array.isArray(cat.templates) ? cat.templates : [];
    const playbooks = Array.isArray(cat.driving_playbooks) ? cat.driving_playbooks : [];

    // Summary stats
    const strip = document.createElement("div");
    strip.className = "gd-summary-strip";
    const enabledCount = contexts.filter((c) => c.enabled !== false).length;
    for (const [val, lbl] of [
      [`${enabledCount}/${contexts.length}`, "Active Contexts"],
      [String(builtins.length), "Built-in Caps"],
      [String(playbooks.length), "Playbooks"],
    ]) {
      const st = document.createElement("div");
      st.className = "gd-stat";
      st.innerHTML = `<span class="gd-stat-val">${escapeHtml(val)}</span><span class="gd-stat-lbl">${escapeHtml(lbl)}</span>`;
      strip.appendChild(st);
    }
    body.appendChild(strip);

    // Search + live-updating list container (keeps mobile keyboard focus while typing)
    const search = document.createElement("input");
    search.type = "search";
    search.className = "gd-search";
    search.placeholder = "Filter contexts by name, id, directive, skill…";
    search.value = gd.contextsQuery;
    body.appendChild(search);

    // Filter chips
    const filters = [
      ["all", "All"],
      ["guardrail", "Guardrails"],
      ["law", "Laws"],
      ["guidance", "Guidance"],
      ["capability", "Capabilities"],
      ["builtin", `Built-in (${builtins.length})`],
      ["playbooks", `Playbooks (${playbooks.length})`],
      ["templates", `Templates (${templates.length})`],
    ];
    const chipRow = document.createElement("div");
    chipRow.className = "gd-chip-row";
    body.appendChild(chipRow);

    const listEl = document.createElement("div");
    listEl.style.cssText = "display:flex;flex-direction:column;gap:10px;";
    body.appendChild(listEl);

    const renderList = () => {
      chipRow.innerHTML = "";
      for (const [id, label] of filters) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "gd-chip" + (gd.contextsFilter === id ? " active" : "");
        b.textContent = label;
        b.onclick = () => { gd.contextsFilter = id; renderList(); };
        chipRow.appendChild(b);
      }

      listEl.innerHTML = "";
      const q = gd.contextsQuery.trim().toLowerCase();
      const pid = gd.selectedProjectId;
      const matchesQuery = (c) => {
        if (!q) return true;
        const hay = [c.id, c.name, c.description, c.directive, ...(c.skills || []), ...(c.targets || [])]
          .filter(Boolean).join(" ").toLowerCase();
        return hay.includes(q);
      };
      const matchesProject = (c) => {
        if (!pid) return true;
        if (c.scope === "global") return !(c.excluded_projects || []).includes(pid);
        if (c.scope === "projects") return (c.bound_projects || []).includes(pid);
        return true;
      };

      const showUserList = ["all", "guardrail", "law", "guidance", "capability"].includes(gd.contextsFilter);
      const list = gd.contextsFilter === "builtin"
        ? builtins.map((b) => ({ ...b, kind: "capability", scope: "builtin", priority: 0, enabled: true, builtin: true, origin: "builtin" }))
        : gd.contextsFilter === "playbooks"
          ? playbooks
          : gd.contextsFilter === "templates"
            ? templates
            : contexts.filter((c) => {
                if (!showUserList) return false;
                if (gd.contextsFilter !== "all" && String(c.kind || "").toLowerCase() !== gd.contextsFilter) return false;
                return matchesProject(c);
              });

      const filtered = list.filter(matchesQuery);
      if (!filtered.length) {
        const empty = document.createElement("div");
        empty.className = "gd-empty";
        empty.textContent = "No contexts match this filter.";
        listEl.appendChild(empty);
        return;
      }

      for (const c of filtered) {
        const card = document.createElement("div");
        card.className = "gd-card clickable" + (c.enabled === false ? " disabled-item" : "");
        const kind = String(c.kind || "law").toLowerCase();

        const badges = document.createElement("div");
        badges.className = "gd-badges";
        badges.appendChild(makeBadge(kind.toUpperCase(), kind));
        if (c.priority != null && c.scope !== "builtin") {
          badges.appendChild(makeBadge(`p=${c.priority}`, "mono"));
        }
        if (c.scope) badges.appendChild(makeBadge(c.scope));
        if (c.enabled === false) badges.appendChild(makeBadge("disabled", "warn"));
        if (c.origin) badges.appendChild(makeBadge(c.origin));
        card.appendChild(badges);

        const head = document.createElement("div");
        head.className = "gd-card-head";
        const title = document.createElement("div");
        title.className = "gd-card-title";
        title.textContent = c.name || c.id;
        head.appendChild(title);
        card.appendChild(head);

        if (c.description) {
          const desc = document.createElement("div");
          desc.className = "gd-card-sub";
          desc.textContent = c.description;
          card.appendChild(desc);
        }

        const metaRow = document.createElement("div");
        metaRow.className = "gd-badges";
        if (c.id) metaRow.appendChild(makeBadge(c.id, "mono"));
        for (const t of (c.targets || []).slice(0, 4)) {
          metaRow.appendChild(makeBadge(`target:${t}`, "mono"));
        }
        for (const bp of (c.bound_projects || []).slice(0, 3)) {
          metaRow.appendChild(makeBadge(`proj:${bp}`, "mono"));
        }
        if (metaRow.childNodes.length) card.appendChild(metaRow);

        if (Array.isArray(c.skills) && c.skills.length) {
          const skRow = document.createElement("div");
          skRow.className = "gd-badges";
          for (const sk of c.skills) {
            const skBtn = document.createElement("button");
            skBtn.type = "button";
            skBtn.className = "gd-skill-link";
            skBtn.textContent = `skill:${sk}`;
            skBtn.onclick = (ev) => {
              ev.stopPropagation();
              openSkillViewer(sk, null);
            };
            skRow.appendChild(skBtn);
          }
          card.appendChild(skRow);
        }

        if (c.directive) {
          const prev = document.createElement("div");
          prev.className = "gd-card-preview";
          prev.textContent = c.directive.length > 260 ? c.directive.slice(0, 260) + "…" : c.directive;
          card.appendChild(prev);
        }

        if (admin && showUserList && !c.builtin) {
          const acts = document.createElement("div");
          acts.className = "gd-card-actions";
          const editBtn = document.createElement("button");
          editBtn.type = "button";
          editBtn.className = "gd-mini-btn";
          editBtn.textContent = "Edit";
          editBtn.onclick = (ev) => { ev.stopPropagation(); openContextEditor(c); };
          const toggleBtn = document.createElement("button");
          toggleBtn.type = "button";
          toggleBtn.className = "gd-mini-btn";
          toggleBtn.textContent = c.enabled === false ? "Enable" : "Disable";
          toggleBtn.onclick = (ev) => { ev.stopPropagation(); toggleContextEnabled(c); };
          const delBtn = document.createElement("button");
          delBtn.type = "button";
          delBtn.className = "gd-mini-btn danger";
          delBtn.textContent = "Delete";
          delBtn.onclick = (ev) => { ev.stopPropagation(); deleteContextById(c); };
          acts.appendChild(editBtn);
          acts.appendChild(toggleBtn);
          acts.appendChild(delBtn);
          card.appendChild(acts);
        }

        card.onclick = () => {
          openDetailSheet({
            title: c.name || c.id,
            sub: `${kind.toUpperCase()} · ${c.scope || "global"} · ${c.id}`,
            metaBadges: [
              { label: kind.toUpperCase(), cls: kind },
              ...(c.priority != null ? [{ label: `p=${c.priority}`, cls: "mono" }] : []),
              ...(c.origin ? [{ label: c.origin }] : []),
              ...(c.targets || []).map((t) => ({ label: `target:${t}`, cls: "mono" })),
            ],
            text: c.directive || c.description || "",
          });
        };
        listEl.appendChild(card);
      }
    };

    search.oninput = () => { gd.contextsQuery = search.value; renderList(); };
    renderList();
  }

  function renderPromptsSection(body) {
    if (renderLoadingOrError(body, gd.promptsLoading && !gd.promptsCatalog, gd.promptsError, () => loadPrompts(true), "Loading system prompts from Leader…")) {
      return;
    }
    const cat = gd.promptsCatalog || {};
    const entries = Array.isArray(cat.entries) ? cat.entries : [];
    const overriddenCount = entries.filter((e) => e.is_overridden).length;

    const strip = document.createElement("div");
    strip.className = "gd-summary-strip";
    for (const [val, lbl] of [
      [fmtNum(cat.total_prompts || entries.length), "Prompts"],
      [`~${fmtNum(cat.total_estimated_tokens)}`, "Est. Tokens"],
      [String(overriddenCount), "Overrides"],
    ]) {
      const st = document.createElement("div");
      st.className = "gd-stat";
      st.innerHTML = `<span class="gd-stat-val">${escapeHtml(val)}</span><span class="gd-stat-lbl">${escapeHtml(lbl)}</span>`;
      strip.appendChild(st);
    }
    body.appendChild(strip);

    const search = document.createElement("input");
    search.type = "search";
    search.className = "gd-search";
    search.placeholder = "Search system prompts by title, building, crate, text…";
    search.value = gd.promptsQuery;
    body.appendChild(search);

    const categories = Array.from(new Set(entries.map((e) => e.category).filter(Boolean))).sort();
    const chipRow = document.createElement("div");
    chipRow.className = "gd-chip-row";
    body.appendChild(chipRow);

    const listEl = document.createElement("div");
    listEl.style.cssText = "display:flex;flex-direction:column;gap:10px;";
    body.appendChild(listEl);

    const filterOpts = [
      ["all", `All (${entries.length})`],
      ...(overriddenCount > 0 ? [["overridden", `Overridden (${overriddenCount})`]] : []),
      ...categories.map((catName) => [catName, catName]),
    ];

    const renderList = () => {
      chipRow.innerHTML = "";
      for (const [id, label] of filterOpts) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "gd-chip" + (gd.promptsFilter === id ? " active" : "");
        b.textContent = label;
        b.onclick = () => { gd.promptsFilter = id; renderList(); };
        chipRow.appendChild(b);
      }

      listEl.innerHTML = "";
      const q = gd.promptsQuery.trim().toLowerCase();
      const filtered = entries.filter((e) => {
        if (gd.promptsFilter === "overridden" && !e.is_overridden) return false;
        if (gd.promptsFilter !== "all" && gd.promptsFilter !== "overridden" && e.category !== gd.promptsFilter) return false;
        if (!q) return true;
        const hay = [e.id, e.title, e.building_label, e.role_id, e.category, e.source_crate, e.source_file, e.summary, e.prompt_text]
          .filter(Boolean).join(" ").toLowerCase();
        return hay.includes(q);
      });

      if (!filtered.length) {
        const empty = document.createElement("div");
        empty.className = "gd-empty";
        empty.textContent = "No system prompts match this filter.";
        listEl.appendChild(empty);
        return;
      }

      for (const p of filtered) {
        const card = document.createElement("div");
        card.className = "gd-card clickable";
        const badges = document.createElement("div");
        badges.className = "gd-badges";
        badges.appendChild(makeBadge(p.building_label || p.building_id || "system", "guidance"));
        if (p.category) badges.appendChild(makeBadge(p.category));
        badges.appendChild(makeBadge(`~${fmtNum(p.estimated_tokens)} tok`, "mono"));
        if (p.is_overridden) badges.appendChild(makeBadge(`Override v${p.override_version || 1}`, "law"));
        if (p.pinned_by_operator) badges.appendChild(makeBadge("Pinned", "warn"));
        card.appendChild(badges);

        const title = document.createElement("div");
        title.className = "gd-card-title";
        title.textContent = p.title || p.id;
        card.appendChild(title);

        if (p.summary) {
          const sub = document.createElement("div");
          sub.className = "gd-card-sub";
          sub.textContent = p.summary;
          card.appendChild(sub);
        }

        const loc = document.createElement("div");
        loc.className = "gd-badges";
        loc.appendChild(makeBadge(`${p.source_crate}/${p.source_file}`, "mono"));
        if (p.injection_channel) loc.appendChild(makeBadge(p.injection_channel, "mono"));
        card.appendChild(loc);

        card.onclick = () => {
          const metaBadges = [
            { label: p.building_label || p.building_id, cls: "guidance" },
            { label: `~${fmtNum(p.estimated_tokens)} tok · ${fmtNum(p.chars)} chars`, cls: "mono" },
            { label: `${p.source_crate}/${p.source_file} :: ${p.source_symbol}`, cls: "mono" },
            { label: p.injection_channel || "system_prompt", cls: "mono" },
          ];
          if (p.is_overridden) {
            metaBadges.push({ label: `Override v${p.override_version || 1}`, cls: "law" });
          }
          openDetailSheet({
            title: p.title || p.id,
            sub: p.override_rationale ? `Override rationale: ${p.override_rationale}` : (p.summary || p.id),
            metaBadges,
            text: p.prompt_text || "",
            altText: p.is_overridden ? (p.canonical_baseline || null) : null,
            altLabel: "Canonical Baseline",
            primaryLabel: "Active Override",
          });
        };
        listEl.appendChild(card);
      }
    };

    search.oninput = () => { gd.promptsQuery = search.value; renderList(); };
    renderList();
  }

  function renderCompositionSection(body) {
    // Interactive mode chips
    const modeRow = document.createElement("div");
    modeRow.className = "gd-chip-row";
    for (const [id, label] of [
      ["preview", "Composed Preview"],
      ["transparency", "Token Transparency"],
      ["building", "Building Exec"],
    ]) {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "gd-chip cyan" + (gd.compMode === id ? " active" : "");
      b.textContent = label;
      b.onclick = () => {
        gd.compMode = id;
        loadComposition(true);
      };
      modeRow.appendChild(b);
    }
    body.appendChild(modeRow);

    if (gd.compMode !== "building") {
      // Role / Target tap chips
      const tGroup = document.createElement("div");
      tGroup.className = "gd-picker-group";
      const tLbl = document.createElement("div");
      tLbl.className = "gd-picker-label";
      tLbl.textContent = "Target Role";
      const tRow = document.createElement("div");
      tRow.className = "gd-chip-row";
      for (const t of COMP_TARGETS) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "gd-chip" + (gd.compTarget === t.id ? " active" : "");
        b.textContent = t.label;
        b.onclick = () => {
          gd.compTarget = t.id;
          loadComposition(true);
        };
        tRow.appendChild(b);
      }
      tGroup.appendChild(tLbl);
      tGroup.appendChild(tRow);
      body.appendChild(tGroup);

      if (gd.compTarget === "builders" || gd.compTarget === "master_driver") {
        const hGroup = document.createElement("div");
        hGroup.className = "gd-picker-group";
        const hLbl = document.createElement("div");
        hLbl.className = "gd-picker-label";
        hLbl.textContent = "Harness";
        const hRow = document.createElement("div");
        hRow.className = "gd-chip-row";
        for (const h of COMP_HARNESSES) {
          const b = document.createElement("button");
          b.type = "button";
          b.className = "gd-chip" + (gd.compHarness === h.id ? " active" : "");
          b.textContent = h.label;
          b.onclick = () => {
            gd.compHarness = h.id;
            loadComposition(true);
          };
          hRow.appendChild(b);
        }
        hGroup.appendChild(hLbl);
        hGroup.appendChild(hRow);
        body.appendChild(hGroup);
      }
    } else {
      // Building tap chips for InspectBuildingExecution
      const buildings = [
        { id: "belt", label: "Categorizer" },
        { id: "outbound_bus", label: "Outbound" },
        { id: "lane_ops", label: "System Ops" },
        { id: "goal_director", label: "Goal Director" },
        { id: "human_trier", label: "Human Trier" },
      ];
      if (gd.selectedProjectId) {
        buildings.push({ id: `project:${gd.selectedProjectId}`, label: `PM: ${gd.selectedProjectId}` });
        buildings.push({ id: `builder:${gd.selectedProjectId}`, label: `Builder: ${gd.selectedProjectId}` });
      }
      const bGroup = document.createElement("div");
      bGroup.className = "gd-picker-group";
      const bLbl = document.createElement("div");
      bLbl.className = "gd-picker-label";
      bLbl.textContent = "Building";
      const bRow = document.createElement("div");
      bRow.className = "gd-chip-row";
      for (const bld of buildings) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "gd-chip" + (gd.compBuilding === bld.id ? " active" : "");
        b.textContent = bld.label;
        b.onclick = () => {
          gd.compBuilding = bld.id;
          loadComposition(true);
        };
        bRow.appendChild(b);
      }
      bGroup.appendChild(bLbl);
      bGroup.appendChild(bRow);
      body.appendChild(bGroup);
    }

    if (renderLoadingOrError(body, gd.compLoading, gd.compError, () => loadComposition(true), "Computing composition on Leader…")) {
      return;
    }

    if (gd.compMode === "preview") {
      renderCompositionPreviewBody(body, gd.compPreview);
    } else if (gd.compMode === "transparency") {
      renderCompositionReportBody(body, gd.compReport);
    } else {
      renderBuildingExecutionBody(body, gd.compBuildingSnap);
    }
  }

  function renderCompositionPreviewBody(body, data) {
    if (!data || !data.bundle) {
      const el = document.createElement("div");
      el.className = "gd-empty";
      el.textContent = "Tap a role or project chip to preview composed contexts.";
      body.appendChild(el);
      return;
    }
    const bundle = data.bundle;
    const active = Array.isArray(bundle.active) ? bundle.active : [];
    const skipped = Array.isArray(bundle.skipped) ? bundle.skipped : [];
    const skills = Array.isArray(bundle.composed_skills) ? bundle.composed_skills : [];

    // Policy & isolation card
    const isoCard = document.createElement("div");
    isoCard.className = "gd-card";
    const badges = document.createElement("div");
    badges.className = "gd-badges";
    badges.appendChild(makeBadge(`Policy: ${data.context_policy || "strict"}`, data.context_policy === "strict" ? "ok" : "warn"));
    if (bundle.has_guardrails) badges.appendChild(makeBadge("Guardrails Active", "guardrail"));
    if (bundle.has_laws) badges.appendChild(makeBadge("Laws Active", "law"));
    if (data.repo_root_instructions_present) badges.appendChild(makeBadge("Repo Root AGENTS.md", "guidance"));
    isoCard.appendChild(badges);
    if (data.isolation_summary) {
      const sub = document.createElement("div");
      sub.className = "gd-card-sub";
      sub.textContent = data.isolation_summary;
      isoCard.appendChild(sub);
    }
    body.appendChild(isoCard);

    // Active contexts
    const actLbl = document.createElement("div");
    actLbl.className = "gd-section-label";
    actLbl.textContent = `Active Contexts (${active.length})`;
    body.appendChild(actLbl);
    if (!active.length) {
      const empty = document.createElement("div");
      empty.className = "gd-card-sub";
      empty.textContent = "No composable contexts active for this target.";
      body.appendChild(empty);
    } else {
      for (const c of active) {
        const card = document.createElement("div");
        card.className = "gd-card clickable";
        const kind = String(c.kind || "law").toLowerCase();
        const b = document.createElement("div");
        b.className = "gd-badges";
        b.appendChild(makeBadge(kind.toUpperCase(), kind));
        b.appendChild(makeBadge(`p=${c.priority}`, "mono"));
        if (c.activation_source) b.appendChild(makeBadge(c.activation_source));
        card.appendChild(b);
        const t = document.createElement("div");
        t.className = "gd-card-title";
        t.textContent = c.name || c.id;
        card.appendChild(t);
        if (c.directive) {
          const p = document.createElement("div");
          p.className = "gd-card-preview";
          p.textContent = c.directive.length > 220 ? c.directive.slice(0, 220) + "…" : c.directive;
          card.appendChild(p);
        }
        card.onclick = () => openDetailSheet({
          title: c.name || c.id,
          sub: `${kind.toUpperCase()} · ${c.activation_source || c.scope} · p=${c.priority}`,
          metaBadges: [{ label: kind.toUpperCase(), cls: kind }, { label: c.id, cls: "mono" }],
          text: c.directive || "",
        });
        body.appendChild(card);
      }
    }

    // Composed skills
    const skLbl = document.createElement("div");
    skLbl.className = "gd-section-label";
    skLbl.textContent = `Composed Skills (${skills.length})`;
    body.appendChild(skLbl);
    if (!skills.length) {
      const none = document.createElement("div");
      none.className = "gd-card-sub";
      none.textContent = "No skills explicitly composed for this target.";
      body.appendChild(none);
    } else {
      const skCard = document.createElement("div");
      skCard.className = "gd-card";
      const row = document.createElement("div");
      row.className = "gd-badges";
      for (const s of skills) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "gd-skill-link";
        btn.textContent = `${s.skill} (${(s.sources || []).join(", ") || "composed"})`;
        btn.onclick = () => openSkillViewer(s.skill, null);
        row.appendChild(btn);
      }
      skCard.appendChild(row);
      body.appendChild(skCard);
    }

    // Skipped contexts
    if (skipped.length) {
      const det = document.createElement("details");
      det.className = "gd-details";
      const sum = document.createElement("summary");
      sum.textContent = `Skipped Contexts (${skipped.length})`;
      det.appendChild(sum);
      const list = document.createElement("div");
      list.className = "gd-kv-list";
      list.style.marginTop = "8px";
      for (const s of skipped) {
        const kv = document.createElement("div");
        kv.className = "gd-kv";
        kv.innerHTML = `<span class="gd-kv-k">${escapeHtml(s.name || s.id)}</span><span class="gd-kv-v">${escapeHtml(s.reason || "")}</span>`;
        list.appendChild(kv);
      }
      det.appendChild(list);
      body.appendChild(det);
    }

    // Repo root instructions preview
    if (data.repo_root_instructions_preview) {
      const rBtn = document.createElement("button");
      rBtn.type = "button";
      rBtn.className = "gd-mini-btn";
      rBtn.textContent = "Inspect Repo Root AGENTS.md / CLAUDE.md";
      rBtn.onclick = () => openDetailSheet({
        title: "Repo Root Instructions",
        sub: `Injected under ContextPolicy::${data.context_policy}`,
        text: data.repo_root_instructions_preview,
      });
      body.appendChild(rBtn);
    }

    // Rendered composed prompt markdown
    if (bundle.prompt_markdown) {
      const pBtn = document.createElement("button");
      pBtn.type = "button";
      pBtn.className = "primary-btn";
      pBtn.textContent = `View Rendered Composed Prompt (${fmtNum(bundle.prompt_markdown.length)} chars)`;
      pBtn.onclick = () => openDetailSheet({
        title: "Rendered Composed Contexts",
        sub: `${bundle.target_role || gd.compTarget}${bundle.project_id ? ` · ${bundle.project_id}` : ""}`,
        metaBadges: [
          { label: `Policy: ${data.context_policy || "strict"}` },
          { label: `${fmtNum(bundle.prompt_markdown.length)} chars`, cls: "mono" },
        ],
        text: bundle.prompt_markdown,
      });
      body.appendChild(pBtn);
    }
  }

  function renderCompositionReportBody(body, rep) {
    if (!rep) {
      const el = document.createElement("div");
      el.className = "gd-empty";
      el.textContent = "No context composition report loaded.";
      body.appendChild(el);
      return;
    }
    const tb = rep.token_breakdown || {};
    const total = Math.max(Number(tb.total_estimated_tokens || 0), 1);

    const card = document.createElement("div");
    card.className = "gd-card";
    const badges = document.createElement("div");
    badges.className = "gd-badges";
    badges.appendChild(makeBadge(`Policy: ${rep.context_policy || "strict"}`, "ok"));
    badges.appendChild(makeBadge(`Total ~${fmtNum(tb.total_estimated_tokens)} tok`, "mono"));
    badges.appendChild(makeBadge(`Excluded ~${fmtNum(tb.excluded_estimated_tokens)} tok`, "mono"));
    if (rep.stable_prefix_estimated_tokens) {
      badges.appendChild(makeBadge(`Prefix ~${fmtNum(rep.stable_prefix_estimated_tokens)} tok`, "mono"));
    }
    card.appendChild(badges);

    const bar = document.createElement("div");
    bar.className = "gd-token-bar";
    for (const [val, cls] of [
      [tb.instructions_tokens, "gd-tok-inst"],
      [tb.skills_tokens, "gd-tok-skill"],
      [tb.kb_tokens, "gd-tok-kb"],
      [tb.project_history_tokens, "gd-tok-hist"],
      [tb.conversations_tokens, "gd-tok-conv"],
    ]) {
      const pct = Math.max(0, (Number(val || 0) / total) * 100);
      if (pct > 0) {
        const seg = document.createElement("div");
        seg.className = `gd-tok-seg ${cls}`;
        seg.style.width = `${pct.toFixed(1)}%`;
        bar.appendChild(seg);
      }
    }
    card.appendChild(bar);

    const legend = document.createElement("div");
    legend.className = "gd-badges";
    legend.appendChild(makeBadge(`Instructions: ${fmtNum(tb.instructions_tokens)}`, "law"));
    legend.appendChild(makeBadge(`Skills: ${fmtNum(tb.skills_tokens)}`, "guidance"));
    legend.appendChild(makeBadge(`KB: ${fmtNum(tb.kb_tokens)}`, "ok"));
    legend.appendChild(makeBadge(`History: ${fmtNum(tb.project_history_tokens)}`, "capability"));
    legend.appendChild(makeBadge(`Chats: ${fmtNum(tb.conversations_tokens)}`, "warn"));
    card.appendChild(legend);
    body.appendChild(card);

    const buckets = [
      ["Active Instructions", rep.active_instructions || []],
      ["Selected Skills", rep.selected_skills || []],
      ["Included KB Docs", rep.included_kb_docs || []],
      ["Project History", rep.project_history || []],
      ["Relevant Conversations", rep.relevant_conversations || []],
    ];
    for (const [title, items] of buckets) {
      if (!items.length) continue;
      const det = document.createElement("details");
      det.className = "gd-details";
      det.open = title === "Active Instructions" || title === "Selected Skills";
      const sum = document.createElement("summary");
      sum.textContent = `${title} (${items.length})`;
      det.appendChild(sum);
      const wrap = document.createElement("div");
      wrap.style.cssText = "display:flex;flex-direction:column;gap:8px;margin-top:8px;";
      for (const it of items) {
        const c = document.createElement("div");
        c.className = "gd-card clickable";
        c.style.padding = "10px";
        const b = document.createElement("div");
        b.className = "gd-badges";
        b.appendChild(makeBadge(`~${fmtNum(it.estimated_tokens)} tok`, "mono"));
        if (it.origin_label) b.appendChild(makeBadge(it.origin_label, "guidance"));
        if (it.injection_channel) b.appendChild(makeBadge(it.injection_channel, "mono"));
        c.appendChild(b);
        const tt = document.createElement("div");
        tt.className = "gd-card-title";
        tt.textContent = it.title || it.id;
        c.appendChild(tt);
        if (it.selection_reason) {
          const rs = document.createElement("div");
          rs.className = "gd-card-sub";
          rs.textContent = it.selection_reason;
          c.appendChild(rs);
        }
        c.onclick = () => openDetailSheet({
          title: it.title || it.id,
          sub: it.origin_location || it.source || it.selection_reason || "",
          metaBadges: [
            { label: `~${fmtNum(it.estimated_tokens)} tok · ${fmtNum(it.chars)} chars`, cls: "mono" },
            ...(it.origin_label ? [{ label: it.origin_label, cls: "guidance" }] : []),
            ...(it.injection_channel ? [{ label: it.injection_channel, cls: "mono" }] : []),
          ],
          text: it.full_content || it.preview || it.selection_reason || "",
        });
        wrap.appendChild(c);
      }
      det.appendChild(wrap);
      body.appendChild(det);
    }

    const excluded = rep.excluded_context || [];
    if (excluded.length) {
      const det = document.createElement("details");
      det.className = "gd-details";
      const sum = document.createElement("summary");
      sum.textContent = `Excluded Context (${excluded.length})`;
      det.appendChild(sum);
      const list = document.createElement("div");
      list.className = "gd-kv-list";
      list.style.marginTop = "8px";
      for (const ex of excluded) {
        const kv = document.createElement("div");
        kv.className = "gd-kv";
        kv.innerHTML = `<span class="gd-kv-k">${escapeHtml(ex.title || ex.id)}</span><span class="gd-kv-v">${escapeHtml(ex.exclusion_reason || "")}</span>`;
        list.appendChild(kv);
      }
      det.appendChild(list);
      body.appendChild(det);
    }

    if (rep.composed_prompt_preview) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "primary-btn";
      btn.textContent = "View Full Composed Prompt Preview";
      btn.onclick = () => openDetailSheet({
        title: `Composed Prompt · ${rep.target_role}`,
        sub: `${rep.project_id || "global"} · Policy: ${rep.context_policy}`,
        text: rep.composed_prompt_preview,
      });
      body.appendChild(btn);
    }
  }

  function renderBuildingExecutionBody(body, snap) {
    if (!snap) {
      const el = document.createElement("div");
      el.className = "gd-empty";
      el.textContent = "Tap a building chip to inspect live & recent execution spans.";
      body.appendChild(el);
      return;
    }
    const headCard = document.createElement("div");
    headCard.className = "gd-card";
    const badges = document.createElement("div");
    badges.className = "gd-badges";
    badges.appendChild(makeBadge(snap.building_label || snap.building_id, "guidance"));
    if (snap.current_model) badges.appendChild(makeBadge(snap.current_model, "mono"));
    badges.appendChild(makeBadge(`In: ${fmtNum(snap.total_input_tokens)}`, "mono"));
    badges.appendChild(makeBadge(`Out: ${fmtNum(snap.total_output_tokens)}`, "mono"));
    badges.appendChild(makeBadge(`Cached: ${fmtNum(snap.total_cached_input_tokens)}`, "ok"));
    headCard.appendChild(badges);
    body.appendChild(headCard);

    const spans = [
      ...(snap.active_span ? [{ ...snap.active_span, _live: true }] : []),
      ...(snap.recent_spans || []),
    ];
    if (!spans.length) {
      const empty = document.createElement("div");
      empty.className = "gd-empty";
      empty.textContent = `No recorded execution spans for ${snap.building_label || snap.building_id} yet.`;
      body.appendChild(empty);
      return;
    }
    for (const sp of spans) {
      const card = document.createElement("div");
      card.className = "gd-card clickable";
      const b = document.createElement("div");
      b.className = "gd-badges";
      b.appendChild(makeBadge(sp._live ? "RUNNING" : (sp.status || "done"), sp.status === "failed" ? "guardrail" : sp._live ? "law" : "ok"));
      if (sp.model) b.appendChild(makeBadge(sp.model, "mono"));
      b.appendChild(makeBadge(`${fmtNum(sp.duration_ms)} ms`, "mono"));
      b.appendChild(makeBadge(`${fmtNum(sp.input_tokens)}→${fmtNum(sp.output_tokens)} tok`, "mono"));
      card.appendChild(b);

      const title = document.createElement("div");
      title.className = "gd-card-title";
      title.textContent = sp.kind || sp.span_id;
      card.appendChild(title);

      if (sp.failure_detail || sp.output_text || sp.input_text) {
        const prev = document.createElement("div");
        prev.className = "gd-card-preview";
        const snippet = sp.failure_detail || sp.output_text || sp.input_text || "";
        prev.textContent = snippet.length > 220 ? snippet.slice(0, 220) + "…" : snippet;
        card.appendChild(prev);
      }

      card.onclick = () => openDetailSheet({
        title: `${snap.building_label || snap.building_id} · ${sp.kind || sp.span_id}`,
        sub: `${sp.model || ""} · ${sp.status || ""}`,
        metaBadges: [
          { label: sp.status || "span", cls: sp.status === "failed" ? "guardrail" : "ok" },
          { label: `${fmtNum(sp.duration_ms)} ms`, cls: "mono" },
        ],
        text: [
          sp.failure_detail ? `## Failure\n${sp.failure_detail}` : "",
          sp.input_text ? `## Input\n${sp.input_text}` : "",
          sp.output_text ? `## Output\n${sp.output_text}` : "",
          sp.actual_prompt ? `## Actual Prompt\n${sp.actual_prompt}` : "",
        ].filter(Boolean).join("\n\n"),
      });
      body.appendChild(card);
    }
  }

  function renderSkillsSection(body) {
    const notice = document.createElement("div");
    notice.className = "gd-banner";
    notice.textContent = gd.selectedProjectId
      ? `Discovering skills from Leader filesystem + project "${gd.selectedProjectId}" workspace.`
      : "Discovering skills from Leader filesystem (~/.local/share/anvil-agentd/skills, ~/.agents/skills, ~/.claude/skills).";
    body.appendChild(notice);

    if (renderLoadingOrError(body, gd.skillsLoading && !gd.skillsList, gd.skillsError, () => loadSkills(true), "Loading available skills from Leader…")) {
      return;
    }
    const skills = gd.skillsList || [];

    const search = document.createElement("input");
    search.type = "search";
    search.className = "gd-search";
    search.placeholder = "Search skills by name or description…";
    search.value = gd.skillsQuery;
    body.appendChild(search);

    const sources = Array.from(new Set(skills.map((s) => s.source).filter(Boolean)));
    const chipRow = document.createElement("div");
    chipRow.className = "gd-chip-row";
    body.appendChild(chipRow);

    const listEl = document.createElement("div");
    listEl.style.cssText = "display:flex;flex-direction:column;gap:10px;";
    body.appendChild(listEl);

    const sourceOpts = [
      ["all", `All (${skills.length})`],
      ...sources.map((src) => [src, `${src} (${skills.filter((x) => x.source === src).length})`]),
    ];

    const renderList = () => {
      chipRow.innerHTML = "";
      for (const [id, label] of sourceOpts) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "gd-chip" + (gd.skillsSource === id ? " active" : "");
        b.textContent = label;
        b.onclick = () => { gd.skillsSource = id; renderList(); };
        chipRow.appendChild(b);
      }

      listEl.innerHTML = "";
      const q = gd.skillsQuery.trim().toLowerCase();
      const filtered = skills.filter((s) => {
        if (gd.skillsSource !== "all" && s.source !== gd.skillsSource) return false;
        if (!q) return true;
        return `${s.name || ""} ${s.description || ""} ${s.source || ""}`.toLowerCase().includes(q);
      });

      if (!filtered.length) {
        const empty = document.createElement("div");
        empty.className = "gd-empty";
        empty.textContent = skills.length ? "No skills match this filter." : "No skills discovered on the Leader filesystem.";
        listEl.appendChild(empty);
        return;
      }

      for (const sk of filtered) {
        const card = document.createElement("div");
        card.className = "gd-card clickable";
        const badges = document.createElement("div");
        badges.className = "gd-badges";
        badges.appendChild(makeBadge(sk.source || "skill", "guidance"));
        badges.appendChild(makeBadge("SKILL.md", "mono"));
        card.appendChild(badges);

        const title = document.createElement("div");
        title.className = "gd-card-title";
        title.style.fontFamily = "ui-monospace, SFMono-Regular, Menlo, monospace";
        title.textContent = sk.name;
        card.appendChild(title);

        if (sk.description) {
          const desc = document.createElement("div");
          desc.className = "gd-card-sub";
          desc.textContent = sk.description;
          card.appendChild(desc);
        }

        card.onclick = () => openSkillViewer(sk.name, sk.source);
        listEl.appendChild(card);
      }
    };

    search.oninput = () => { gd.skillsQuery = search.value; renderList(); };
    renderList();
  }

  function renderPolicyKvCard(title, badgeText, badgeCls, rows, extraNode) {
    const card = document.createElement("div");
    card.className = "gd-card";
    const head = document.createElement("div");
    head.className = "gd-card-head";
    const t = document.createElement("div");
    t.className = "gd-card-title";
    t.textContent = title;
    head.appendChild(t);
    if (badgeText) head.appendChild(makeBadge(badgeText, badgeCls || ""));
    card.appendChild(head);

    const list = document.createElement("div");
    list.className = "gd-kv-list";
    for (const [k, v] of rows) {
      const row = document.createElement("div");
      row.className = "gd-kv";
      const kk = document.createElement("span");
      kk.className = "gd-kv-k";
      kk.textContent = k;
      const vv = document.createElement("span");
      vv.className = "gd-kv-v";
      vv.textContent = String(v);
      row.appendChild(kk);
      row.appendChild(vv);
      list.appendChild(row);
    }
    card.appendChild(list);
    if (extraNode) card.appendChild(extraNode);
    return card;
  }

  function renderPoliciesSection(body) {
    if (renderLoadingOrError(body, gd.policiesLoading && !gd.policies, gd.policiesError, () => loadPolicies(true), "Loading Leader policies via /v1/rpc…")) {
      return;
    }
    const pol = gd.policies;
    if (!pol) {
      const empty = document.createElement("div");
      empty.className = "gd-empty";
      empty.textContent = "Policy snapshot unavailable.";
      body.appendChild(empty);
      return;
    }

    // Leader / Cluster overview
    body.appendChild(renderPolicyKvCard(
      "Cluster & Failover Policy",
      pol.cluster_health || "healthy",
      pol.cluster_health === "healthy" ? "ok" : "warn",
      [
        ["Authoritative Leader", pol.leader_node_label || pol.leader_node_id || "-"],
        ["Failover Policy", pol.failover_policy || "-"],
        ["Cluster Health", pol.cluster_health || "-"],
      ],
    ));

    // Ops Code Execution policy
    const ops = pol.ops_policy || {};
    const opsExtra = document.createElement("div");
    opsExtra.className = "gd-badges";
    for (const lang of ops.available_interpreters || []) {
      opsExtra.appendChild(makeBadge(lang, "ok"));
    }
    body.appendChild(renderPolicyKvCard(
      "Ops Code Execution Policy",
      ops.mode || "cluster",
      ops.mode === "disabled" ? "guardrail" : ops.mode === "local_only" ? "warn" : "ok",
      [
        ["Remote Cluster Token Required", ops.require_cluster_token_for_remote ? "yes" : "no"],
        ["Default / Max Timeout", `${ops.default_timeout_secs || 0}s / ${ops.max_timeout_secs || 0}s`],
        ["Max Output Bytes", fmtBytes(ops.max_output_bytes || 0)],
        ["Max Concurrent", String(ops.max_concurrent || 0)],
        ["Allowed Languages", (ops.allowed_languages || []).join(", ") || "none"],
        ["Custom Authorizer", ops.custom_authorizer_attached ? "attached" : "default"],
      ],
      opsExtra.childNodes.length ? opsExtra : null,
    ));

    // Cluster Auto-Update policy
    if (pol.cluster_update_policy) {
      const cu = pol.cluster_update_policy;
      body.appendChild(renderPolicyKvCard(
        "Cluster Auto-Update Policy",
        cu.auto_update_enabled ? "enabled" : "disabled",
        cu.auto_update_enabled ? "ok" : "warn",
        [
          ["Drain Timeout", `${cu.drain_timeout_secs}s`],
          ["Health Verify Timeout", `${cu.health_verify_timeout_secs}s`],
          ["Max Concurrent Peers", String(cu.max_concurrent_peers)],
          ["Failure Cooldown", `${cu.cooldown_after_failure_secs}s`],
          ["Allow Downgrade", cu.allow_downgrade ? "yes" : "no"],
        ],
      ));
    }

    // Goal Director & Quota Pacing
    const gdc = pol.goal_director || {};
    body.appendChild(renderPolicyKvCard(
      "Goal Director & Quota Pacing",
      gdc.enabled ? "enabled" : "disabled",
      gdc.enabled ? "ok" : "warn",
      [
        ["Pacing Mode", gdc.pacing_mode || "-"],
        ["Entropy Ceiling", gdc.entropy_ceiling || "-"],
        ["Reserve Floor / Final", `${gdc.reserve_floor_percent ?? "-"}% / ${gdc.final_reserve_floor_percent ?? "-"}%`],
        ["Veto / Eval / Idle", `${gdc.veto_window_secs}s / ${gdc.evaluation_interval_secs}s / ${gdc.idle_grace_secs}s`],
        ["Max Concurrent Runs", String(gdc.max_concurrent_goal_runs ?? "-")],
        ["Ramp Speed Multiplier", String(gdc.ramp_speed_multiplier ?? "1.0")],
        ["Allow Busy Projects", gdc.allow_busy_projects ? "yes" : "no"],
      ],
    ));

    // Inbox Steward policy
    const stw = pol.inbox_steward || {};
    body.appendChild(renderPolicyKvCard(
      "Inbox Steward Curation Policy",
      stw.enabled ? "enabled" : "disabled",
      stw.enabled ? "ok" : "warn",
      [
        ["Auto-Approve Reviews", stw.allow_auto_approve_reviews ? "yes" : "no"],
        ["Min Sweep Interval", `${stw.min_sweep_interval_secs}s`],
        ["Coalesce Window", `${stw.coalesce_window_ms}ms`],
        ["Max Entries / Pass", String(stw.max_entries_per_pass)],
        ["Re-Ask Cooldown", `${stw.topic_reask_cooldown_hours}h`],
        ["Pre-Triage Model", stw.pre_triage_model || "auto"],
      ],
    ));

    // Burst & Checkpoint policy
    const burst = pol.burst_config || {};
    body.appendChild(renderPolicyKvCard(
      "Message Burst & Checkpoint Policy",
      "active",
      "guidance",
      [
        ["Quiet Window", `${burst.quiet_window_ms}ms`],
        ["Max Window", `${burst.max_window_ms}ms`],
        ["Max Messages / Burst", String(burst.max_messages)],
        ["Checkpoint Interval", `${burst.checkpoint_interval_secs}s`],
      ],
    ));

    // Telemetry Watch thresholds
    const tw = pol.telemetry_watch || {};
    body.appendChild(renderPolicyKvCard(
      "Telemetry Watchdog Thresholds",
      tw.enabled ? "enabled" : "disabled",
      tw.enabled ? "ok" : "warn",
      [
        ["Resource / Quota Poll", `${tw.resource_poll_secs}s / ${tw.quota_poll_secs}s`],
        ["Quota Warn Remaining", `< ${tw.quota_remaining_warn_percent}%`],
        ["Disk Free Warn", `< ${tw.disk_free_warn_percent}%`],
        ["RAM / CPU Warn", `> ${tw.mem_used_warn_percent}% / > ${tw.cpu_used_warn_percent}%`],
        ["Consecutive Samples", String(tw.consecutive_samples_required)],
        ["Alert Cooldown", `${tw.cooldown_secs}s`],
        ["Auto Disk Cleanup", tw.disk_cleanup_on_low_disk ? "authorized" : "advisory only"],
      ],
    ));

    // Per-project policies
    const projs = Array.isArray(pol.projects) ? pol.projects : [];
    const pLbl = document.createElement("div");
    pLbl.className = "gd-section-label";
    pLbl.textContent = `Per-Project Policies (${projs.length})`;
    body.appendChild(pLbl);

    if (!projs.length) {
      const none = document.createElement("div");
      none.className = "gd-card-sub";
      none.textContent = "No tracked projects registered on the Leader.";
      body.appendChild(none);
    } else {
      for (const p of projs) {
        const extra = document.createElement("div");
        extra.style.cssText = "display:flex;flex-direction:column;gap:6px;";
        if (p.isolation_summary) {
          const iso = document.createElement("div");
          iso.className = "gd-card-sub";
          iso.textContent = p.isolation_summary;
          extra.appendChild(iso);
        }
        if (Array.isArray(p.default_skills) && p.default_skills.length) {
          const row = document.createElement("div");
          row.className = "gd-badges";
          for (const sk of p.default_skills) {
            const btn = document.createElement("button");
            btn.type = "button";
            btn.className = "gd-skill-link";
            btn.textContent = `skill:${sk}`;
            btn.onclick = () => openSkillViewer(sk, null);
            row.appendChild(btn);
          }
          extra.appendChild(row);
        }
        body.appendChild(renderPolicyKvCard(
          p.project_name || p.project_id,
          p.context_policy || "strict",
          p.context_policy === "strict" ? "ok" : p.context_policy === "project_only" ? "guidance" : "warn",
          [
            ["Project ID", p.project_id],
            ["Harness / Model", `${p.preferred_harness} / ${p.preferred_model}`],
            ["Strict Model Lock", p.strict_model_lock ? "locked" : (p.coding_min_tier ? `min:${p.coding_min_tier}` : "flexible")],
            ["Machine Lock / Paused", `${p.machine_locked ? "locked" : "unlocked"} / ${p.builder_paused ? "paused" : "running"}`],
            ["Worktree Budget", `<= ${p.desired_worktree_limit}`],
            ...(p.focus_rank != null ? [["Focus Rank", `#${p.focus_rank}`]] : []),
            ...((p.attached_contexts || []).length ? [["Attached Contexts", p.attached_contexts.join(", ")]] : []),
            ...((p.disabled_contexts || []).length ? [["Disabled Contexts", p.disabled_contexts.join(", ")]] : []),
          ],
          extra.childNodes.length ? extra : null,
        ));
      }
    }
  }

  function renderSection() {
    const body = $("guidelines-body");
    if (!body) return;
    updateScopeBadge();
    body.innerHTML = "";
    if (gd.section === "contexts") renderContextsSection(body);
    else if (gd.section === "prompts") renderPromptsSection(body);
    else if (gd.section === "composition") renderCompositionSection(body);
    else if (gd.section === "skills") renderSkillsSection(body);
    else if (gd.section === "policies") renderPoliciesSection(body);
  }

  // ---- Event Wiring ----

  document.querySelectorAll("#gd-subtabs .gd-subtab").forEach((btn) => {
    btn.onclick = () => setSection(btn.dataset.section || "contexts");
  });

  if ($("gd-refresh-btn")) {
    $("gd-refresh-btn").onclick = () => {
      gd.projects = [];
      loadActiveSection(true);
    };
  }
  if ($("gd-new-ctx-btn")) {
    $("gd-new-ctx-btn").onclick = () => openContextEditor(null);
  }

  if ($("gd-detail-close-btn")) {
    $("gd-detail-close-btn").onclick = () => $("guideline-detail-backdrop").classList.remove("show");
  }
  if ($("guideline-detail-backdrop")) {
    $("guideline-detail-backdrop").onclick = (e) => {
      if (e.target === $("guideline-detail-backdrop")) $("guideline-detail-backdrop").classList.remove("show");
    };
  }
  if ($("gd-detail-mode-btn")) {
    $("gd-detail-mode-btn").onclick = () => {
      if (!gd.detail) return;
      if (gd.detail.altText) {
        gd.detail.showAlt = !gd.detail.showAlt;
      } else {
        gd.detail.rawMode = !gd.detail.rawMode;
      }
      renderDetailSheet();
    };
  }
  if ($("gd-detail-copy-btn")) {
    $("gd-detail-copy-btn").onclick = async () => {
      if (!gd.detail) return;
      const content = gd.detail.showAlt && gd.detail.altText ? gd.detail.altText : gd.detail.text;
      try {
        if (navigator.clipboard && navigator.clipboard.writeText) {
          await navigator.clipboard.writeText(content || "");
          showGuidelinesToast("Copied to clipboard.");
        } else {
          showGuidelinesToast("Clipboard unavailable in this browser context.", true);
        }
      } catch {
        showGuidelinesToast("Could not copy text.", true);
      }
    };
  }

  if ($("gd-edit-close-btn")) {
    $("gd-edit-close-btn").onclick = () => $("guideline-edit-backdrop").classList.remove("show");
  }
  if ($("guideline-edit-backdrop")) {
    $("guideline-edit-backdrop").onclick = (e) => {
      if (e.target === $("guideline-edit-backdrop")) $("guideline-edit-backdrop").classList.remove("show");
    };
  }
  if ($("gd-edit-form")) {
    $("gd-edit-form").onsubmit = saveContextFromEditor;
  }
  if ($("gd-edit-delete-btn")) {
    $("gd-edit-delete-btn").onclick = () => {
      if (!gd.editingContextId) return;
      const existing = (gd.contextsCatalog?.contexts || []).find((c) => c.id === gd.editingContextId);
      if (existing) deleteContextById(existing);
    };
  }

  // Register lifecycle hooks with core app.js
  Object.assign(hooks, {
    onOpenGuidelines: () => {
      updateScopeBadge();
      renderProjectChips();
      loadActiveSection(false);
    },
    onTopologyUpdated: () => {
      updateScopeBadge();
      if (state.activeSurface === "guidelines") renderSection();
    },
    onResetGuidelines: () => {
      gd.projects = [];
      gd.selectedProjectId = "";
      gd.contextsCatalog = null;
      gd.promptsCatalog = null;
      gd.compPreview = null;
      gd.compReport = null;
      gd.compBuildingSnap = null;
      gd.skillsList = null;
      gd.skillsProjectId = null;
      gd.policies = null;
      gd.policiesProjectId = null;
    },
  });
})();
