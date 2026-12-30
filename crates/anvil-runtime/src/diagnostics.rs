//! Canonical live runtime & database diagnostics, periodic limbo reconciliation, and
//! hourly Project Manager settlement watchdogs.
//!
//! Keeps ONE authoritative implementation shared across:
//! - Deterministic periodic limbo watchdog (releases orphaned dead `Active` leases, checkpoints
//!   progress, re-queues stranded `Active` work items, and wakes the PM immediately — 0 LLM when clean)
//! - Hourly Project Manager settlement & health-check sweep (durable per-project 1h cooldown in
//!   `watcher_cooldowns` for any non-paused project with active/queued/unsettled state)
//! - Chat Aside Advisor (`inspect_cluster_state`, `inspect_project_context`, `inspect_runtime_database`)
//! - Main Chat `StatusCheck`, `RoutedProjectQuestion`, and `GeneralQ` deep investigation

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use anvil_projects::{
    HarnessKind, LeaseState, ProjectId, ProjectSignalPacket, ProjectSignalSourceKind,
    ThreadStatus, WorkItemId, WorkItemStatus,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::event_log::StoredDaemonEventRow;
use crate::runtime::AnvilRuntime;

/// Minimum age of an open `Active` lease or `Active` work item before the periodic limbo
/// watchdog treats a missing live builder process as dead (avoids racing with startup/dispatch).
pub const DEFAULT_LIMBO_LEASE_GRACE_SECS: i64 = 120;

/// Interval between deterministic 0-LLM limbo watchdog passes on the leader.
pub const DEFAULT_LIMBO_WATCHDOG_INTERVAL_SECS: u64 = 60;

/// Duration of complete harness-event silence on a live busy builder before flagging a stall warning.
pub const DEFAULT_STALLED_BUILDER_SILENCE_SECS: i64 = 1_800;

/// Hourly Project Manager settlement & health-check cadence (durable in `watcher_cooldowns`).
pub const DEFAULT_PM_HOURLY_SETTLEMENT_INTERVAL_SECS: u64 = 3_600;

/// Tick cadence for checking which projects are due for their hourly PM settlement check.
pub const DEFAULT_PM_HOURLY_POLL_INTERVAL_SECS: u64 = 300;

/// Watcher ID recorded in `watcher_cooldowns` for hourly PM settlement checks.
pub const WATCHER_ID_PM_HOURLY_SETTLEMENT: &str = "pm_hourly_settlement";

/// Live busy worker process snapshot collected from local and online peer adapters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveBuilderSummary {
    pub project_id: String,
    pub worker_id: String,
    pub harness: String,
    pub thread_id: String,
    pub model: String,
    pub is_busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tool: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rolling_summary: String,
}

/// Result of one deterministic periodic limbo reconciliation pass.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LimboReconciliationReport {
    pub projects_checked: usize,
    pub leases_released: usize,
    pub work_items_requeued: usize,
    pub stale_threads_cleared: usize,
    pub pms_woken: Vec<String>,
    pub skipped_probe_failed_nodes: Vec<String>,
}

/// Authoritative live + database diagnostic report for one tracked project.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectLiveDiagnostics {
    pub inspected_at: DateTime<Utc>,
    pub project_id: String,
    pub name: String,
    pub builder_paused: bool,
    pub preferred_harness: String,
    pub preferred_model: String,
    pub effective_harness: String,
    pub effective_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<String>,
    pub live_busy_builders: Vec<LiveBuilderSummary>,
    pub probe_failed_nodes: Vec<String>,
    pub open_leases: Vec<Value>,
    pub recent_closed_leases: Vec<Value>,
    pub threads: Vec<Value>,
    pub active_work_items: Vec<Value>,
    pub queued_work_items: Vec<Value>,
    pub recent_harness_events: Vec<Value>,
    pub total_harness_events: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_harness_event_age_secs: Option<i64>,
    pub recent_spans: Vec<Value>,
    pub recent_daemon_events: Vec<Value>,
    pub recent_checkpoints: Vec<Value>,
    pub pending_questions_count: usize,
    pub sync_conflicts_count: usize,
    pub anomalies: Vec<String>,
}

impl ProjectLiveDiagnostics {
    pub fn has_anomalies(&self) -> bool {
        !self.anomalies.is_empty()
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }

    /// Compact, high-signal Markdown summary for `StatusCheck`, hourly PM wakeups, and prompts.
    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "### Live Runtime & Database Diagnostics for `{}` (verified at {})\n",
            self.project_id,
            self.inspected_at.format("%Y-%m-%d %H:%M:%S UTC")
        ));
        out.push_str(&format!(
            "- **Builder target:** `{}/{}` (preferred `{}/{}`), `builder_paused={}`\n",
            self.effective_harness,
            self.effective_model,
            self.preferred_harness,
            self.preferred_model,
            self.builder_paused
        ));
        if self.live_busy_builders.is_empty() {
            out.push_str("- **Live running builder processes:** **0** (NO builder subprocess is actively executing right now)\n");
        } else {
            let desc = self
                .live_busy_builders
                .iter()
                .map(|b| {
                    let tool = b
                        .active_tool
                        .as_deref()
                        .map(|t| format!(", tool={t}"))
                        .unwrap_or_default();
                    format!("`{}` on `{}` (model=`{}`, thread=`{}`{tool})", b.harness, b.worker_id, b.model, b.thread_id)
                })
                .collect::<Vec<_>>()
                .join("; ");
            out.push_str(&format!(
                "- **Live running builder processes:** {} ({desc})\n",
                self.live_busy_builders.len()
            ));
        }
        if !self.probe_failed_nodes.is_empty() {
            out.push_str(&format!(
                "- **Note:** live worker probe failed for peer(s): {}\n",
                self.probe_failed_nodes.join(", ")
            ));
        }
        if let Some(age) = self.last_harness_event_age_secs {
            let latest_summary = self
                .recent_harness_events
                .first()
                .and_then(|e| e.get("summary"))
                .and_then(Value::as_str)
                .unwrap_or("");
            out.push_str(&format!(
                "- **Last builder harness event:** {} ago (`{}`)\n",
                format_age_secs(age),
                truncate_inline(latest_summary, 140)
            ));
        } else {
            out.push_str("- **Last builder harness event:** none recorded\n");
        }

        if !self.anomalies.is_empty() {
            out.push_str("\n**LIMBO / ANOMALY ALERTS:**\n");
            for a in &self.anomalies {
                out.push_str(&format!("- [ALERT] {a}\n"));
            }
        }

        if !self.open_leases.is_empty() {
            out.push_str(&format!("\n**Open Leases ({}):**\n", self.open_leases.len()));
            for l in &self.open_leases {
                let lid = l.get("lease_id").and_then(Value::as_str).unwrap_or("?");
                let st = l.get("state").and_then(Value::as_str).unwrap_or("?");
                let hk = l.get("harness").and_then(Value::as_str).unwrap_or("?");
                let wid = l.get("worker_id").and_then(Value::as_str).unwrap_or("?");
                let age = l.get("age_secs").and_then(Value::as_i64).unwrap_or(0);
                let items = l
                    .get("claimed_work_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                let note = l.get("note").and_then(Value::as_str).unwrap_or("");
                out.push_str(&format!(
                    "- `{lid}` state=`{st}` harness=`{hk}` worker=`{wid}` work=`[{items}]` age={}{}\n",
                    format_age_secs(age),
                    if note.is_empty() {
                        String::new()
                    } else {
                        format!(" note=\"{}\"", truncate_inline(note, 100))
                    }
                ));
            }
        }

        if !self.active_work_items.is_empty() {
            out.push_str(&format!(
                "\n**Active Work Items in DB ({}):**\n",
                self.active_work_items.len()
            ));
            for w in &self.active_work_items {
                let id = w.get("id").and_then(Value::as_str).unwrap_or("?");
                let title = w.get("title").and_then(Value::as_str).unwrap_or("");
                let age = w.get("updated_age_secs").and_then(Value::as_i64).unwrap_or(0);
                let pnote = w.get("progress_note").and_then(Value::as_str).unwrap_or("");
                out.push_str(&format!(
                    "- `{id}` (updated {} ago): {}{}\n",
                    format_age_secs(age),
                    truncate_inline(title, 100),
                    if pnote.is_empty() {
                        String::new()
                    } else {
                        format!(" — note: {}", truncate_inline(pnote, 100))
                    }
                ));
            }
        }

        if !self.queued_work_items.is_empty() {
            out.push_str(&format!(
                "\n**Queued Work Items ({}):**\n",
                self.queued_work_items.len()
            ));
            for w in self.queued_work_items.iter().take(6) {
                let id = w.get("id").and_then(Value::as_str).unwrap_or("?");
                let prio = w.get("priority").and_then(Value::as_i64).unwrap_or(0);
                let agent = w.get("agent_name").and_then(Value::as_str).unwrap_or("?");
                let title = w.get("title").and_then(Value::as_str).unwrap_or("");
                out.push_str(&format!(
                    "- `{id}` [p={prio}, agent={agent}]: {}\n",
                    truncate_inline(title, 100)
                ));
            }
            if self.queued_work_items.len() > 6 {
                out.push_str(&format!(
                    "- …plus {} more queued item(s)\n",
                    self.queued_work_items.len() - 6
                ));
            }
        }

        let notable_spans: Vec<&Value> = self
            .recent_spans
            .iter()
            .filter(|s| {
                let kind = s.get("kind").and_then(Value::as_str).unwrap_or("");
                let st = s.get("status").and_then(Value::as_str).unwrap_or("");
                kind == "builder" || st == "aborted" || st == "failed" || st == "error"
            })
            .take(4)
            .collect();
        if !notable_spans.is_empty() {
            out.push_str("\n**Recent Builder / Notable Execution Spans:**\n");
            for s in notable_spans {
                let sid = s.get("span_id").and_then(Value::as_str).unwrap_or("?");
                let st = s.get("status").and_then(Value::as_str).unwrap_or("?");
                let wi = s.get("work_item_id").and_then(Value::as_str).unwrap_or("-");
                let model = s.get("model").and_then(Value::as_str).unwrap_or("?");
                let started = s.get("started_at").and_then(Value::as_str).unwrap_or("?");
                let dur = s.get("duration_ms").and_then(Value::as_u64).unwrap_or(0);
                let fail = s
                    .get("failure_detail")
                    .and_then(Value::as_str)
                    .filter(|f| !f.is_empty());
                let out_txt = s
                    .get("output_preview")
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty());
                out.push_str(&format!(
                    "- `{sid}` work=`{wi}` status=`{st}` model=`{model}` started={started} dur={}s{}{}\n",
                    dur / 1000,
                    fail.map(|f| format!(" failure=\"{}\"", truncate_inline(f, 100)))
                        .unwrap_or_default(),
                    out_txt
                        .map(|t| format!(" output=\"{}\"", truncate_inline(t, 120)))
                        .unwrap_or_default(),
                ));
            }
        }

        if self.pending_questions_count > 0 || self.sync_conflicts_count > 0 {
            out.push_str(&format!(
                "\n- **Blockers:** {} pending operator question(s), {} workspace sync conflict(s)\n",
                self.pending_questions_count, self.sync_conflicts_count
            ));
        }

        out
    }
}

pub fn format_age_secs(secs: i64) -> String {
    let s = secs.max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{}s", s / 60, s % 60)
    } else if s < 86_400 {
        format!("{}h{}m", s / 3600, (s % 3600) / 60)
    } else {
        format!("{}d{}h", s / 86_400, (s % 86_400) / 3600)
    }
}

fn truncate_inline(s: &str, max_chars: usize) -> String {
    let cleaned = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= max_chars {
        cleaned
    } else {
        let mut out: String = cleaned.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn canonicalize_worker_id(raw: &str, self_nid: &str) -> String {
    if raw.trim().is_empty() || raw.eq_ignore_ascii_case(anvil_projects::LOCAL_WORKER_ID) {
        self_nid.to_string()
    } else {
        raw.to_string()
    }
}

/// Probe live running builder snapshots locally and across all online peer nodes (bounded with a
/// short timeout so diagnostic reads never stall).
///
/// Returns `(live_busy_map, live_busy_list, online_node_ids, probe_failed_nodes)`.
pub async fn collect_live_busy_builders(
    rt: &AnvilRuntime,
) -> (
    HashMap<(ProjectId, String, HarnessKind), anvil_workers::ThreadSnapshot>,
    Vec<LiveBuilderSummary>,
    HashSet<String>,
    HashSet<String>,
) {
    let self_nid = rt.node_id().as_str().to_string();
    let peers = rt.cached_cluster_peers();
    let mut online_node_ids: HashSet<String> = HashSet::new();
    online_node_ids.insert(self_nid.clone());
    for p in &peers {
        if p.online {
            online_node_ids.insert(p.node_id.as_str().to_string());
        }
    }

    let mut live_busy: HashMap<(ProjectId, String, HarnessKind), anvil_workers::ThreadSnapshot> =
        HashMap::new();
    let mut probe_failed_nodes: HashSet<String> = HashSet::new();

    for mut snap in rt.workers().list_local_active_snapshots().await {
        if snap.worker_id.is_local() || snap.worker_id.as_str().is_empty() {
            snap.worker_id = anvil_projects::WorkerId::new(&self_nid);
        }
        if snap.is_busy {
            live_busy.insert(
                (
                    snap.project_id.clone(),
                    snap.worker_id.as_str().to_string(),
                    snap.harness_kind,
                ),
                snap,
            );
        }
    }

    if let Some(peer_ops) = rt.peer_ops() {
        for p in &peers {
            if !p.online {
                continue;
            }
            let probe_res = tokio::time::timeout(
                Duration::from_secs(3),
                peer_ops.list_peer_running_processes(p.node_id.as_str()),
            )
            .await;
            match probe_res {
                Ok(Ok(remote_snaps)) => {
                    for mut snap in remote_snaps {
                        if snap.worker_id.is_local() || snap.worker_id.as_str().is_empty() {
                            snap.worker_id = anvil_projects::WorkerId::new(p.node_id.as_str());
                        }
                        if snap.is_busy {
                            live_busy.insert(
                                (
                                    snap.project_id.clone(),
                                    snap.worker_id.as_str().to_string(),
                                    snap.harness_kind,
                                ),
                                snap,
                            );
                        }
                    }
                }
                Ok(Err(_)) | Err(_) => {
                    probe_failed_nodes.insert(p.node_id.as_str().to_string());
                }
            }
        }
    }

    let mut list: Vec<LiveBuilderSummary> = live_busy
        .values()
        .map(|s| LiveBuilderSummary {
            project_id: s.project_id.to_string(),
            worker_id: s.worker_id.to_string(),
            harness: s.harness_kind.to_string(),
            thread_id: s.thread_id.clone(),
            model: s.model.clone(),
            is_busy: s.is_busy,
            active_tool: s.active_tool.clone(),
            rolling_summary: truncate_inline(&s.rolling_summary, 200),
        })
        .collect();
    list.sort_by(|a, b| a.project_id.cmp(&b.project_id).then(a.harness.cmp(&b.harness)));

    (live_busy, list, online_node_ids, probe_failed_nodes)
}

/// Summarize one `StoredDaemonEventRow` into compact JSON without dumping oversized KB blobs.
pub fn summarize_daemon_event_row(row: &StoredDaemonEventRow) -> Value {
    let parsed = serde_json::from_str::<Value>(&row.envelope_json).ok();
    let event = parsed.as_ref().and_then(|v| v.get("event"));
    let summary = match row.event_kind.as_str() {
        "model_expertise_kb_updated" => event
            .and_then(|e| e.get("kb"))
            .and_then(|kb| kb.get("changes").or_else(|| kb.get("change_log")))
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .map(|c| {
                let target = c.get("target_id").and_then(Value::as_str).unwrap_or("?");
                let prev = c.get("previous_model").and_then(Value::as_str).unwrap_or("?");
                let next = c.get("new_model").and_then(Value::as_str).unwrap_or("?");
                let rat = c.get("rationale").and_then(Value::as_str).unwrap_or("");
                format!("KB change {target}: {prev} -> {next} ({})", truncate_inline(rat, 180))
            })
            .unwrap_or_else(|| "model_expertise_kb_updated".to_string()),
        "execution_span_recorded" => event
            .and_then(|e| e.get("span"))
            .map(|s| {
                let sid = s.get("span_id").and_then(Value::as_str).unwrap_or("?");
                let pid = s.get("project_id").and_then(Value::as_str).unwrap_or("-");
                let wi = s.get("work_item_id").and_then(Value::as_str).unwrap_or("-");
                let st = s.get("status").and_then(Value::as_str).unwrap_or("?");
                let model = s.get("model").and_then(Value::as_str).unwrap_or("?");
                let dur = s.get("duration_ms").and_then(Value::as_u64).unwrap_or(0);
                let fail = s
                    .get("failure_detail")
                    .and_then(Value::as_str)
                    .filter(|x| !x.is_empty())
                    .map(|x| format!(" fail={}", truncate_inline(x, 120)))
                    .unwrap_or_default();
                format!("span `{sid}` project={pid} work={wi} status={st} model={model} dur={}s{fail}", dur / 1000)
            })
            .unwrap_or_else(|| "execution_span_recorded".to_string()),
        "builder_thread_changed" => event
            .map(|e| {
                let pid = e.get("project_id").and_then(Value::as_str).unwrap_or("?");
                let hk = e.get("harness").and_then(Value::as_str).unwrap_or("?");
                let st = e.get("status").and_then(Value::as_str).unwrap_or("?");
                let model = e.get("model").and_then(Value::as_str).unwrap_or("?");
                let roll = e
                    .get("rolling_summary")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                format!(
                    "thread {pid}/{hk} ({model}) -> status={st}{}",
                    if roll.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", truncate_inline(roll, 140))
                    }
                )
            })
            .unwrap_or_else(|| "builder_thread_changed".to_string()),
        "goal_director_run_status" => event
            .map(|e| {
                let rid = e.get("run_id").and_then(Value::as_str).unwrap_or("?");
                let st = e.get("status").and_then(Value::as_str).unwrap_or("?");
                let sum = e.get("summary").and_then(Value::as_str).unwrap_or("");
                format!("run `{rid}` status={st}: {}", truncate_inline(sum, 240))
            })
            .unwrap_or_else(|| "goal_director_run_status".to_string()),
        "work_item_changed" => event
            .map(|e| {
                let pid = e.get("project_id").and_then(Value::as_str).unwrap_or("?");
                let wi = e.get("work_item_id").and_then(Value::as_str).unwrap_or("?");
                let st = e.get("status").and_then(Value::as_str).unwrap_or("?");
                let title = e.get("title").and_then(Value::as_str).unwrap_or("");
                let sum = e.get("summary").and_then(Value::as_str).unwrap_or("");
                format!(
                    "{pid}/{wi} status={st} \"{}\" ({})",
                    truncate_inline(title, 80),
                    truncate_inline(sum, 140)
                )
            })
            .unwrap_or_else(|| "work_item_changed".to_string()),
        "project_upserted" => event
            .map(|e| {
                let pid = e.get("project_id").and_then(Value::as_str).unwrap_or("?");
                let hk = e.get("preferred_harness").and_then(Value::as_str).unwrap_or("?");
                let model = e.get("preferred_model").and_then(Value::as_str).unwrap_or("?");
                let paused = e
                    .get("builder_paused")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                format!("project `{pid}` upserted (preferred={hk}/{model}, paused={paused})")
            })
            .unwrap_or_else(|| "project_upserted".to_string()),
        _ => event
            .map(|e| truncate_inline(&e.to_string(), 240))
            .unwrap_or_else(|| truncate_inline(&row.envelope_json, 240)),
    };

    json!({
        "seq": row.seq,
        "topic": row.topic,
        "event_kind": row.event_kind,
        "created_at": row.created_at,
        "summary": summary,
    })
}

/// Collect full ground-truth live + database diagnostics for one tracked project.
pub async fn collect_project_live_diagnostics(
    rt: &AnvilRuntime,
    project_id: &ProjectId,
) -> Option<ProjectLiveDiagnostics> {
    let proj = rt.registry().get_project(project_id).await.ok().flatten()?;
    let (live_busy_map, live_busy_list, online_nodes, probe_failed_nodes) =
        collect_live_busy_builders(rt).await;
    Some(
        build_project_diagnostics_with_probe(
            rt,
            &proj,
            &live_busy_map,
            &live_busy_list,
            &online_nodes,
            &probe_failed_nodes,
            true,
        )
        .await,
    )
}

async fn build_project_diagnostics_with_probe(
    rt: &AnvilRuntime,
    proj: &anvil_projects::Project,
    live_busy_map: &HashMap<(ProjectId, String, HarnessKind), anvil_workers::ThreadSnapshot>,
    live_busy_list: &[LiveBuilderSummary],
    online_nodes: &HashSet<String>,
    probe_failed_nodes: &HashSet<String>,
    include_daemon_events: bool,
) -> ProjectLiveDiagnostics {
    let now = Utc::now();
    let self_nid = rt.node_id().as_str().to_string();
    let pid = &proj.id;
    let (eff_harness, eff_model) = proj.properties.effective_coding_builder(now);

    let proj_live_builders: Vec<LiveBuilderSummary> = live_busy_list
        .iter()
        .filter(|b| b.project_id == pid.as_str())
        .cloned()
        .collect();

    let all_leases = rt.registry().list_leases(pid, 16).await.unwrap_or_default();
    let mut open_leases_json = Vec::new();
    let mut recent_closed_leases_json = Vec::new();
    let mut open_leases_raw = Vec::new();
    for l in &all_leases {
        let age_secs = now.signed_duration_since(l.updated_at).num_seconds().max(0);
        let entry = json!({
            "lease_id": l.lease_id,
            "state": l.state.as_str(),
            "harness": l.harness_kind.as_str(),
            "worker_id": canonicalize_worker_id(l.worker_id.as_str(), &self_nid),
            "thread_id": l.thread_id,
            "claimed_work_ids": l.claimed_work_ids.iter().map(WorkItemId::as_str).collect::<Vec<_>>(),
            "role": l.role,
            "access": format!("{:?}", l.access),
            "created_at": l.created_at.to_rfc3339(),
            "updated_at": l.updated_at.to_rfc3339(),
            "age_secs": age_secs,
            "note": l.note,
        });
        if l.state.is_open() {
            open_leases_raw.push(l.clone());
            open_leases_json.push(entry);
        } else if recent_closed_leases_json.len() < 6 {
            recent_closed_leases_json.push(entry);
        }
    }

    let mut threads = rt.registry().list_threads(pid).await.unwrap_or_default();
    threads.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let threads_json: Vec<Value> = threads
        .iter()
        .take(8)
        .map(|t| {
            let age_secs = now.signed_duration_since(t.updated_at).num_seconds().max(0);
            json!({
                "thread_id": t.thread_id,
                "harness": t.harness_kind.as_str(),
                "worker_id": canonicalize_worker_id(t.worker_id.as_str(), &self_nid),
                "model": t.model,
                "status": format!("{:?}", t.status).to_ascii_lowercase(),
                "active_turn_id": t.active_turn_id,
                "active_work_ids": t.active_work_ids.iter().map(WorkItemId::as_str).collect::<Vec<_>>(),
                "updated_at": t.updated_at.to_rfc3339(),
                "age_secs": age_secs,
                "rolling_summary": truncate_inline(&t.rolling_summary, 220),
            })
        })
        .collect();

    let all_items = rt
        .registry()
        .store()
        .list_work_items(pid)
        .await
        .unwrap_or_default();
    let mut active_items_raw = Vec::new();
    let mut active_work_json = Vec::new();
    let mut queued_work_json = Vec::new();
    for wi in &all_items {
        let updated_age = now.signed_duration_since(wi.updated_at).num_seconds().max(0);
        match wi.status {
            WorkItemStatus::Active => {
                active_items_raw.push(wi.clone());
                active_work_json.push(json!({
                    "id": wi.id.as_str(),
                    "title": wi.title,
                    "priority": wi.priority,
                    "agent_name": wi.agent_name,
                    "origin": wi.origin,
                    "created_at": wi.created_at.to_rfc3339(),
                    "updated_at": wi.updated_at.to_rfc3339(),
                    "updated_age_secs": updated_age,
                    "progress_note": wi.progress_note,
                    "steering_notes_count": wi.steering_notes.len(),
                }));
            }
            WorkItemStatus::Queued => {
                queued_work_json.push(json!({
                    "id": wi.id.as_str(),
                    "title": wi.title,
                    "priority": wi.priority,
                    "agent_name": wi.agent_name,
                    "origin": wi.origin,
                    "created_at": wi.created_at.to_rfc3339(),
                    "updated_at": wi.updated_at.to_rfc3339(),
                    "updated_age_secs": updated_age,
                    "progress_note": wi.progress_note,
                }));
            }
            _ => {}
        }
    }
    queued_work_json.sort_by(|a, b| {
        let pa = a.get("priority").and_then(Value::as_i64).unwrap_or(0);
        let pb = b.get("priority").and_then(Value::as_i64).unwrap_or(0);
        pb.cmp(&pa)
    });

    let (mut harness_events, total_harness_events) = rt
        .registry()
        .list_recent_harness_events(pid, 12)
        .await
        .unwrap_or_default();
    harness_events.reverse(); // newest first
    let last_harness_event_age_secs = harness_events
        .first()
        .map(|ev| now.signed_duration_since(ev.timestamp).num_seconds().max(0));
    let recent_harness_events_json: Vec<Value> = harness_events
        .iter()
        .map(|ev| {
            let age_secs = now.signed_duration_since(ev.timestamp).num_seconds().max(0);
            json!({
                "seq": ev.seq,
                "event_type": ev.event_type,
                "harness": ev.harness_kind.as_str(),
                "lease_id": ev.lease_id,
                "thread_id": ev.thread_id,
                "timestamp": ev.timestamp.to_rfc3339(),
                "age_secs": age_secs,
                "summary": truncate_inline(&ev.summary, 200),
            })
        })
        .collect();

    let mut project_spans = rt
        .store()
        .list_execution_spans_for_project(pid.as_str(), 12)
        .unwrap_or_default();
    project_spans.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    let recent_spans_json: Vec<Value> = project_spans
        .iter()
        .map(|s| {
            json!({
                "span_id": s.span_id,
                "building_id": s.building_id,
                "kind": s.kind,
                "work_item_id": s.work_item_id,
                "status": s.status,
                "model": s.model,
                "started_at": s.started_at.to_rfc3339(),
                "finished_at": s.finished_at.map(|t| t.to_rfc3339()),
                "duration_ms": s.duration_ms,
                "failure_detail": s.failure_detail,
                "output_preview": truncate_inline(&s.output_text, 240),
            })
        })
        .collect();

    let recent_daemon_events_json = if include_daemon_events {
        let exclude = vec![
            "model_expertise_kb_updated".to_string(),
            "builder_token_usage".to_string(),
            "builder_tool_activity".to_string(),
        ];
        rt.store()
            .query_daemon_events_filtered(Some(pid.as_str()), &[], &exclude, None, None, 15)
            .unwrap_or_default()
            .iter()
            .map(summarize_daemon_event_row)
            .collect()
    } else {
        Vec::new()
    };

    let recent_checkpoints_json: Vec<Value> = rt
        .store()
        .list_execution_checkpoints(Some(pid.as_str()))
        .unwrap_or_default()
        .into_iter()
        .take(6)
        .map(|c| {
            json!({
                "checkpoint_id": c.checkpoint_id,
                "status": c.status,
                "trigger_reason": c.trigger_reason,
                "harness": c.harness_kind,
                "model": c.model,
                "work_item_ids": c.work_item_ids,
                "created_at": c.created_at.to_rfc3339(),
                "progress_summary": truncate_inline(&c.progress_summary, 200),
            })
        })
        .collect();

    let pending_questions_count = rt
        .store()
        .list_question_prompts(None, false)
        .unwrap_or_default()
        .into_iter()
        .filter(|q| {
            q.project_id
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(pid.as_str()))
        })
        .count();
    let sync_conflicts_count = rt
        .store()
        .list_workspace_sync_conflicts(Some(pid.as_str()))
        .unwrap_or_default()
        .len();

    // Compute ground-truth limbo & stall anomalies.
    let mut anomalies: Vec<String> = Vec::new();
    for lease in &open_leases_raw {
        if lease.state != LeaseState::Active {
            continue;
        }
        let age_secs = now.signed_duration_since(lease.updated_at).num_seconds().max(0);
        let owner_wid = canonicalize_worker_id(lease.worker_id.as_str(), &self_nid);
        let key = (pid.clone(), owner_wid.clone(), lease.harness_kind);
        let is_live = live_busy_map.contains_key(&key);
        let owner_online = online_nodes.contains(&owner_wid);
        let probe_failed = probe_failed_nodes.contains(&owner_wid);
        if !is_live && !probe_failed && age_secs >= DEFAULT_LIMBO_LEASE_GRACE_SECS {
            let matched_thread = threads.iter().find(|t| t.thread_id == lease.thread_id);
            let thread_status = matched_thread
                .map(|t| format!("{:?}", t.status).to_ascii_lowercase())
                .unwrap_or_else(|| "missing".to_string());
            let work_csv = lease
                .claimed_work_ids
                .iter()
                .map(WorkItemId::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let owner_note = if owner_online {
                "0 live busy builder processes on host"
            } else {
                "owning host is offline"
            };
            anomalies.push(format!(
                "ORPHANED_ACTIVE_LEASE: lease `{}` ({}@{}, work=[{}]) has been `active` for {} with thread status `{}` and {} — work is stranded in limbo.",
                lease.lease_id,
                lease.harness_kind,
                owner_wid,
                work_csv,
                format_age_secs(age_secs),
                thread_status,
                owner_note
            ));
        }
    }

    for wi in &active_items_raw {
        let age_secs = now.signed_duration_since(wi.updated_at).num_seconds().max(0);
        let claimed_by_live = open_leases_raw.iter().any(|l| {
            (l.claimed_work_ids.is_empty() || l.claimed_work_ids.contains(&wi.id))
                && live_busy_map.contains_key(&(
                    pid.clone(),
                    canonicalize_worker_id(l.worker_id.as_str(), &self_nid),
                    l.harness_kind,
                ))
        });
        let claimed_by_waiting_within_grace = open_leases_raw.iter().any(|l| {
            matches!(l.state, LeaseState::WaitingForUser | LeaseState::Negotiating)
                && (l.claimed_work_ids.is_empty() || l.claimed_work_ids.contains(&wi.id))
                && now.signed_duration_since(l.updated_at).num_seconds().max(0)
                    < DEFAULT_LIMBO_LEASE_GRACE_SECS
        });
        if !claimed_by_live
            && !claimed_by_waiting_within_grace
            && proj_live_builders.is_empty()
            && probe_failed_nodes.is_empty()
            && age_secs >= DEFAULT_LIMBO_LEASE_GRACE_SECS
        {
            // Check if a recent builder span for this exact work item ended aborted/failed.
            let recent_abort = project_spans.iter().find(|s| {
                s.work_item_id.as_deref() == Some(wi.id.as_str())
                    && matches!(s.status.as_str(), "aborted" | "failed" | "error")
            });
            let span_note = recent_abort
                .map(|s| {
                    format!(
                        " (builder span `{}` ended `{}` at {})",
                        s.span_id,
                        s.status,
                        s.finished_at
                            .unwrap_or(s.started_at)
                            .format("%Y-%m-%d %H:%M UTC")
                    )
                })
                .unwrap_or_default();
            anomalies.push(format!(
                "ORPHANED_ACTIVE_WORK: `{}` (\"{}\") is marked `active` (last updated {} ago) with 0 live busy builders{}.",
                wi.id,
                truncate_inline(&wi.title, 70),
                format_age_secs(age_secs),
                span_note
            ));
        }
    }

    if !proj_live_builders.is_empty()
        && let Some(age) = last_harness_event_age_secs
        && age >= DEFAULT_STALLED_BUILDER_SILENCE_SECS
    {
        anomalies.push(format!(
            "STALLED_LIVE_BUILDER: {} live builder(s) marked busy, but last harness event was {} ago.",
            proj_live_builders.len(),
            format_age_secs(age)
        ));
    }

    let mut failed_vec: Vec<String> = probe_failed_nodes.iter().cloned().collect();
    failed_vec.sort();

    ProjectLiveDiagnostics {
        inspected_at: now,
        project_id: pid.to_string(),
        name: proj.name.clone(),
        builder_paused: proj.properties.builder_paused,
        preferred_harness: proj.properties.preferred_harness.to_string(),
        preferred_model: proj.properties.preferred_model.clone(),
        effective_harness: eff_harness.to_string(),
        effective_model: eff_model.to_string(),
        workspace_host: proj
            .properties
            .git_repo
            .as_acquired()
            .map(|b| canonicalize_worker_id(b.worker_id.as_str(), &self_nid)),
        workspace_path: proj
            .properties
            .git_repo
            .as_acquired()
            .map(|b| b.path.clone()),
        live_busy_builders: proj_live_builders,
        probe_failed_nodes: failed_vec,
        open_leases: open_leases_json,
        recent_closed_leases: recent_closed_leases_json,
        threads: threads_json,
        active_work_items: active_work_json,
        queued_work_items: queued_work_json,
        recent_harness_events: recent_harness_events_json,
        total_harness_events,
        last_harness_event_age_secs,
        recent_spans: recent_spans_json,
        recent_daemon_events: recent_daemon_events_json,
        recent_checkpoints: recent_checkpoints_json,
        pending_questions_count,
        sync_conflicts_count,
        anomalies,
    }
}

/// Audit EVERY tracked project in the cluster for live builders vs DB open leases & Active work items.
pub async fn collect_cluster_limbo_audit(rt: &AnvilRuntime) -> Value {
    let (live_busy_map, live_busy_list, online_nodes, probe_failed_nodes) =
        collect_live_busy_builders(rt).await;
    let projects = rt.registry().list_projects().await.unwrap_or_default();
    let mut rows = Vec::new();
    let mut all_anomalies = Vec::new();
    for proj in &projects {
        let diag = build_project_diagnostics_with_probe(
            rt,
            proj,
            &live_busy_map,
            &live_busy_list,
            &online_nodes,
            &probe_failed_nodes,
            false,
        )
        .await;
        for a in &diag.anomalies {
            all_anomalies.push(json!({
                "project_id": diag.project_id,
                "alert": a,
            }));
        }
        rows.push(json!({
            "project_id": diag.project_id,
            "builder_paused": diag.builder_paused,
            "effective_target": format!("{}/{}", diag.effective_harness, diag.effective_model),
            "live_busy_builders": diag.live_busy_builders.len(),
            "open_leases": diag.open_leases.len(),
            "active_work_items": diag.active_work_items.len(),
            "queued_work_items": diag.queued_work_items.len(),
            "last_harness_event_age": diag.last_harness_event_age_secs.map(format_age_secs),
            "pending_questions": diag.pending_questions_count,
            "sync_conflicts": diag.sync_conflicts_count,
            "anomalies": diag.anomalies,
        }));
    }
    json!({
        "inspected_at": Utc::now().to_rfc3339(),
        "total_live_busy_builders": live_busy_list.len(),
        "live_busy_builders": live_busy_list,
        "probe_failed_nodes": probe_failed_nodes.into_iter().collect::<Vec<_>>(),
        "anomaly_count": all_anomalies.len(),
        "anomalies": all_anomalies,
        "projects": rows,
    })
}

/// Strictly read-only control-plane database inspector shared by Chat Aside Advisor and Main Chat
/// diagnostic question investigators. Works identically on PostgreSQL prod and SQLite tests.
pub async fn query_runtime_database_view(
    rt: &AnvilRuntime,
    args: &Value,
) -> std::result::Result<Value, String> {
    let view = args
        .get("view")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("limbo_audit");
    let project_id = args
        .get("project_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let work_item_id = args
        .get("work_item_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let status_filter = args
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let search = args
        .get("search")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let event_kind = args
        .get("event_kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let since_hours = args.get("since_hours").and_then(Value::as_f64);
    let since_iso = since_hours
        .filter(|h| *h > 0.0 && h.is_finite())
        .map(|h| (Utc::now() - chrono::Duration::seconds((h * 3600.0) as i64)).to_rfc3339());
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(25)
        .clamp(1, 100) as usize;

    match view {
        "limbo_audit" => Ok(collect_cluster_limbo_audit(rt).await),
        "project_diagnostics" => {
            let Some(pid_raw) = project_id else {
                return Err("`project_id` is required for view='project_diagnostics'".to_string());
            };
            let Some(diag) = collect_project_live_diagnostics(rt, &ProjectId::new(pid_raw)).await
            else {
                return Err(format!("project `{pid_raw}` not found"));
            };
            Ok(diag.to_json())
        }
        "daemon_events" => {
            let kinds: Vec<String> = event_kind
                .map(|k| {
                    k.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let exclude = if kinds.is_empty() && search.is_none() {
                vec![
                    "builder_token_usage".to_string(),
                    "builder_tool_activity".to_string(),
                ]
            } else {
                Vec::new()
            };
            let rows = rt
                .store()
                .query_daemon_events_filtered(
                    project_id,
                    &kinds,
                    &exclude,
                    search,
                    since_iso.as_deref(),
                    limit,
                )
                .map_err(|e| format!("daemon_events query failed: {e}"))?;
            let summarized: Vec<Value> = rows.iter().map(summarize_daemon_event_row).collect();
            Ok(json!({
                "view": "daemon_events",
                "count": summarized.len(),
                "events": summarized,
            }))
        }
        "harness_events" => {
            let Some(pid_raw) = project_id else {
                return Err("`project_id` is required for view='harness_events'".to_string());
            };
            let pid = ProjectId::new(pid_raw);
            let (mut rows, total) = rt
                .registry()
                .list_recent_harness_events(&pid, limit.max(40))
                .await
                .map_err(|e| format!("harness_events query failed: {e}"))?;
            rows.reverse();
            let now = Utc::now();
            let q_lower = search.map(str::to_ascii_lowercase);
            let filtered: Vec<Value> = rows
                .into_iter()
                .filter(|r| {
                    q_lower.as_deref().is_none_or(|q| {
                        r.summary.to_ascii_lowercase().contains(q)
                            || r.event_type.to_ascii_lowercase().contains(q)
                            || r.lease_id
                                .as_deref()
                                .is_some_and(|l| l.to_ascii_lowercase().contains(q))
                    })
                })
                .take(limit)
                .map(|r| {
                    let age = now.signed_duration_since(r.timestamp).num_seconds().max(0);
                    json!({
                        "seq": r.seq,
                        "event_type": r.event_type,
                        "harness": r.harness_kind.as_str(),
                        "lease_id": r.lease_id,
                        "thread_id": r.thread_id,
                        "timestamp": r.timestamp.to_rfc3339(),
                        "age": format_age_secs(age),
                        "summary": truncate_inline(&r.summary, 280),
                    })
                })
                .collect();
            Ok(json!({
                "view": "harness_events",
                "project_id": pid_raw,
                "total_for_project": total,
                "count": filtered.len(),
                "events": filtered,
            }))
        }
        "execution_spans" => {
            let mut spans = if let (Some(pid_raw), Some(wid_raw)) = (project_id, work_item_id) {
                rt.store()
                    .list_execution_spans_for_work_item(pid_raw, wid_raw, limit)
                    .unwrap_or_default()
            } else if let Some(pid_raw) = project_id {
                rt.store()
                    .list_execution_spans_for_project(pid_raw, limit.max(40))
                    .unwrap_or_default()
            } else {
                let since = since_iso
                    .clone()
                    .unwrap_or_else(|| (Utc::now() - chrono::Duration::days(7)).to_rfc3339());
                rt.store()
                    .list_recent_execution_spans(&since, limit.max(40))
                    .unwrap_or_default()
            };
            spans.sort_by(|a, b| b.started_at.cmp(&a.started_at));
            let q_lower = search.map(str::to_ascii_lowercase);
            let st_lower = status_filter.map(str::to_ascii_lowercase);
            let rows: Vec<Value> = spans
                .into_iter()
                .filter(|s| {
                    st_lower
                        .as_deref()
                        .is_none_or(|st| s.status.eq_ignore_ascii_case(st))
                })
                .filter(|s| {
                    q_lower.as_deref().is_none_or(|q| {
                        s.span_id.to_ascii_lowercase().contains(q)
                            || s.building_id.to_ascii_lowercase().contains(q)
                            || s.output_text.to_ascii_lowercase().contains(q)
                            || s.input_text.to_ascii_lowercase().contains(q)
                            || s.failure_detail
                                .as_deref()
                                .is_some_and(|f| f.to_ascii_lowercase().contains(q))
                    })
                })
                .take(limit)
                .map(|s| {
                    json!({
                        "span_id": s.span_id,
                        "building_id": s.building_id,
                        "kind": s.kind,
                        "project_id": s.project_id,
                        "work_item_id": s.work_item_id,
                        "status": s.status,
                        "model": s.model,
                        "started_at": s.started_at.to_rfc3339(),
                        "finished_at": s.finished_at.map(|t| t.to_rfc3339()),
                        "duration_ms": s.duration_ms,
                        "failure_detail": s.failure_detail,
                        "output_preview": truncate_inline(&s.output_text, 300),
                    })
                })
                .collect();
            Ok(json!({
                "view": "execution_spans",
                "count": rows.len(),
                "spans": rows,
            }))
        }
        "leases" => {
            let now = Utc::now();
            let self_nid = rt.node_id().as_str().to_string();
            let projects = if let Some(pid_raw) = project_id {
                vec![ProjectId::new(pid_raw)]
            } else {
                rt.registry()
                    .list_projects()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| p.id)
                    .collect()
            };
            let mut rows = Vec::new();
            for pid in projects {
                let leases = if project_id.is_some() {
                    rt.registry().list_leases(&pid, limit).await.unwrap_or_default()
                } else {
                    rt.registry().list_active_leases(&pid).await.unwrap_or_default()
                };
                for l in leases {
                    if let Some(st) = status_filter
                        && !l.state.as_str().eq_ignore_ascii_case(st)
                    {
                        continue;
                    }
                    let age = now.signed_duration_since(l.updated_at).num_seconds().max(0);
                    rows.push(json!({
                        "project_id": pid.as_str(),
                        "lease_id": l.lease_id,
                        "state": l.state.as_str(),
                        "harness": l.harness_kind.as_str(),
                        "worker_id": canonicalize_worker_id(l.worker_id.as_str(), &self_nid),
                        "thread_id": l.thread_id,
                        "claimed_work_ids": l.claimed_work_ids.iter().map(WorkItemId::as_str).collect::<Vec<_>>(),
                        "role": l.role,
                        "created_at": l.created_at.to_rfc3339(),
                        "updated_at": l.updated_at.to_rfc3339(),
                        "age": format_age_secs(age),
                        "note": l.note,
                    }));
                }
            }
            rows.truncate(limit);
            Ok(json!({
                "view": "leases",
                "count": rows.len(),
                "leases": rows,
            }))
        }
        "threads" => {
            let Some(pid_raw) = project_id else {
                return Err("`project_id` is required for view='threads'".to_string());
            };
            let now = Utc::now();
            let self_nid = rt.node_id().as_str().to_string();
            let mut threads = rt
                .registry()
                .list_threads(&ProjectId::new(pid_raw))
                .await
                .unwrap_or_default();
            threads.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            let rows: Vec<Value> = threads
                .into_iter()
                .take(limit)
                .map(|t| {
                    let age = now.signed_duration_since(t.updated_at).num_seconds().max(0);
                    json!({
                        "thread_id": t.thread_id,
                        "harness": t.harness_kind.as_str(),
                        "worker_id": canonicalize_worker_id(t.worker_id.as_str(), &self_nid),
                        "model": t.model,
                        "status": format!("{:?}", t.status).to_ascii_lowercase(),
                        "active_turn_id": t.active_turn_id,
                        "active_work_ids": t.active_work_ids.iter().map(WorkItemId::as_str).collect::<Vec<_>>(),
                        "updated_at": t.updated_at.to_rfc3339(),
                        "age": format_age_secs(age),
                        "rolling_summary": truncate_inline(&t.rolling_summary, 280),
                    })
                })
                .collect();
            Ok(json!({
                "view": "threads",
                "project_id": pid_raw,
                "count": rows.len(),
                "threads": rows,
            }))
        }
        "work_items" => {
            let Some(pid_raw) = project_id else {
                return Err("`project_id` is required for view='work_items'".to_string());
            };
            let now = Utc::now();
            let mut items = rt
                .registry()
                .store()
                .list_work_items(&ProjectId::new(pid_raw))
                .await
                .unwrap_or_default();
            items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            let q_lower = search.map(str::to_ascii_lowercase);
            let rows: Vec<Value> = items
                .into_iter()
                .filter(|w| {
                    work_item_id
                        .is_none_or(|id| w.id.as_str().eq_ignore_ascii_case(id))
                })
                .filter(|w| {
                    status_filter
                        .is_none_or(|st| w.status.as_str().eq_ignore_ascii_case(st))
                })
                .filter(|w| {
                    q_lower.as_deref().is_none_or(|q| {
                        w.title.to_ascii_lowercase().contains(q)
                            || w.prompt.to_ascii_lowercase().contains(q)
                            || w.progress_note
                                .as_deref()
                                .is_some_and(|p| p.to_ascii_lowercase().contains(q))
                    })
                })
                .take(limit)
                .map(|w| {
                    let age = now.signed_duration_since(w.updated_at).num_seconds().max(0);
                    json!({
                        "id": w.id.as_str(),
                        "status": w.status.as_str(),
                        "priority": w.priority,
                        "agent_name": w.agent_name,
                        "origin": w.origin,
                        "title": w.title,
                        "created_at": w.created_at.to_rfc3339(),
                        "updated_at": w.updated_at.to_rfc3339(),
                        "updated_age": format_age_secs(age),
                        "progress_note": w.progress_note,
                        "result_summary": w.outcome_summary().map(|s| {
                            if w.status == WorkItemStatus::Failed {
                                crate::runtime::diagnostic_preview(s)
                            } else {
                                truncate_inline(s, 220)
                            }
                        }),
                        "steering_notes": w.steering_notes.iter().map(|s| json!({
                            "created_at": s.created_at.to_rfc3339(),
                            "directive": truncate_inline(&s.directive, 200),
                        })).collect::<Vec<_>>(),
                        "lifecycle_tail": w.lifecycle_history.iter().rev().take(5).map(|e| json!({
                            "kind": e.kind,
                            "actor": e.actor,
                            "at": e.timestamp.to_rfc3339(),
                            "summary": truncate_inline(&e.summary, 140),
                            "detail": e.detail.as_deref().map(|d| truncate_inline(d, 140)),
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect();
            Ok(json!({
                "view": "work_items",
                "project_id": pid_raw,
                "count": rows.len(),
                "work_items": rows,
            }))
        }
        "checkpoints" => {
            let cps: Vec<Value> = rt
                .store()
                .list_execution_checkpoints(project_id)
                .unwrap_or_default()
                .into_iter()
                .take(limit)
                .map(|c| {
                    json!({
                        "checkpoint_id": c.checkpoint_id,
                        "project_id": c.project_id,
                        "status": c.status,
                        "trigger_reason": c.trigger_reason,
                        "harness": c.harness_kind,
                        "model": c.model,
                        "work_item_ids": c.work_item_ids,
                        "created_at": c.created_at.to_rfc3339(),
                        "progress_summary": truncate_inline(&c.progress_summary, 240),
                    })
                })
                .collect();
            Ok(json!({
                "view": "checkpoints",
                "count": cps.len(),
                "checkpoints": cps,
            }))
        }
        "placements" => {
            let mut rows = rt
                .store()
                .list_recent_placement_decisions(limit.max(40))
                .unwrap_or_default();
            if let Some(pid_raw) = project_id {
                rows.retain(|r| {
                    r.project_id
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case(pid_raw))
                });
            }
            rows.truncate(limit);
            Ok(json!({
                "view": "placements",
                "count": rows.len(),
                "placements": rows,
            }))
        }
        "interventions" => {
            let rows = rt
                .store()
                .list_interventions(project_id, limit)
                .unwrap_or_default();
            Ok(json!({
                "view": "interventions",
                "count": rows.len(),
                "interventions": rows,
            }))
        }
        "history_messages" => {
            let msgs = rt
                .history()
                .recent_for_destination("local_chat", limit.max(30))
                .await
                .unwrap_or_default();
            let q_lower = search.map(str::to_ascii_lowercase);
            let rows: Vec<Value> = msgs
                .into_iter()
                .rev()
                .filter(|m| {
                    q_lower
                        .as_deref()
                        .is_none_or(|q| m.content.to_ascii_lowercase().contains(q))
                })
                .take(limit)
                .map(|m| {
                    json!({
                        "seq": m.seq,
                        "sender": format!("{:?}", m.sender),
                        "destination": m.destination(),
                        "created_at": m.created_at.to_rfc3339(),
                        "content": truncate_inline(&m.content, 300),
                    })
                })
                .collect();
            Ok(json!({
                "view": "history_messages",
                "count": rows.len(),
                "messages": rows,
            }))
        }
        "table_counts" => {
            let mut counts: BTreeMap<String, i64> =
                rt.store().query_table_row_counts().unwrap_or_default();
            let projects = rt.registry().list_projects().await.unwrap_or_default();
            counts.insert("projects".to_string(), projects.len() as i64);
            let mut open_lease_total = 0i64;
            let mut active_work_total = 0i64;
            let mut queued_work_total = 0i64;
            for p in &projects {
                open_lease_total += rt
                    .registry()
                    .list_active_leases(&p.id)
                    .await
                    .map(|v| v.len() as i64)
                    .unwrap_or(0);
                if let Ok(items) = rt.registry().store().list_work_items(&p.id).await {
                    active_work_total += items
                        .iter()
                        .filter(|w| w.status == WorkItemStatus::Active)
                        .count() as i64;
                    queued_work_total += items
                        .iter()
                        .filter(|w| w.status == WorkItemStatus::Queued)
                        .count() as i64;
                }
            }
            counts.insert("open_leases_total".to_string(), open_lease_total);
            counts.insert("active_work_items_total".to_string(), active_work_total);
            counts.insert("queued_work_items_total".to_string(), queued_work_total);
            Ok(json!({
                "view": "table_counts",
                "counts": counts,
            }))
        }
        other => Err(format!(
            "unsupported view `{other}`; use one of: limbo_audit, project_diagnostics, daemon_events, harness_events, execution_spans, leases, threads, work_items, checkpoints, placements, interventions, history_messages, table_counts"
        )),
    }
}

/// Deterministic 0-LLM periodic limbo watchdog pass (Leader-only).
///
/// Reconciles any open `Active` lease or orphaned `Active` work item whose age exceeds `grace_secs`
/// and whose executing host has positively confirmed NO matching live busy builder process.
/// Safely preserves `WaitingForUser` / `Negotiating` leases, paused projects, and peers whose
/// process probe failed transiently.
pub async fn reconcile_limbo_projects_once(
    rt: &AnvilRuntime,
    grace_secs: i64,
) -> LimboReconciliationReport {
    let mut report = LimboReconciliationReport::default();
    // H12: Serialize limbo watchdog against leadership takeover reconciliation so the two never
    // race and double-release/double-requeue leases, and fence every mutation batch on
    // `(is_writable_leader(), start_term)`.
    let _reconcile_guard = rt.lock_takeover_reconciliation().await;
    if !rt.is_writable_leader() {
        return report;
    }
    let start_term = rt.leadership().current_term();
    let still_valid_leader =
        || rt.is_writable_leader() && rt.leadership().current_term() == start_term;

    let now = Utc::now();
    let self_nid = rt.node_id().as_str().to_string();
    let (live_busy, _, online_nodes, probe_failed_nodes) = collect_live_busy_builders(rt).await;
    if !still_valid_leader() {
        return report;
    }
    report.skipped_probe_failed_nodes = probe_failed_nodes.iter().cloned().collect();
    report.skipped_probe_failed_nodes.sort();

    let Ok(projects) = rt.registry().list_projects().await else {
        return report;
    };

    for proj in projects {
        if !still_valid_leader() {
            return report;
        }
        report.projects_checked += 1;
        let pid = &proj.id;
        let Ok(active_leases) = rt.registry().list_active_leases(pid).await else {
            continue;
        };
        let paused = proj.properties.builder_paused;
        if paused && !active_leases.iter().any(|l| l.state.is_fenced()) {
            continue;
        }
        let readers: HashSet<_> = active_leases
            .iter()
            .filter(|l| l.access.is_read_only())
            .map(|l| {
                (
                    canonicalize_worker_id(l.worker_id.as_str(), &self_nid),
                    l.harness_kind,
                )
            })
            .collect();
        let mut released_work_ids: Vec<WorkItemId> = Vec::new();
        let mut released_thread_ids: HashSet<String> = HashSet::new();
        let mut released_slots: HashSet<(String, HarnessKind)> = HashSet::new();
        let mut project_leases_released = 0usize;
        let mut project_had_probe_failure = false;

        for mut lease in active_leases {
            if paused && !lease.state.is_fenced() {
                continue;
            }
            let owner_wid = canonicalize_worker_id(lease.worker_id.as_str(), &self_nid);
            let owner_online = online_nodes.contains(&owner_wid);
            let probe_failed = probe_failed_nodes.contains(&owner_wid);
            let key = (pid.clone(), owner_wid.clone(), lease.harness_kind);
            let is_live = live_busy.contains_key(&key);
            let age_secs = now.signed_duration_since(lease.updated_at).num_seconds().max(0);

            if (probe_failed && owner_online)
                || rt.is_deferred_startup_remote_owner(&owner_wid).await
            {
                project_had_probe_failure |= !lease.access.is_read_only();
                continue;
            }

            // H6: A `Fenced` lease was explicitly retained because worker termination could not
            // be confirmed. Keep it fenced while the owner is offline or probe failed; once the
            // owner is online and probed cleanly, confirm termination (killing any still-live
            // process on that slot) before releasing.
            if lease.state == LeaseState::Fenced {
                if !owner_online || probe_failed {
                    continue;
                }
                {
                    let target_wid = if owner_wid == self_nid {
                        anvil_projects::WorkerId::local()
                    } else {
                        anvil_projects::WorkerId::new(&owner_wid)
                    };
                    let term = rt
                        .workers()
                        .shutdown_for_project_confirmed(pid, &target_wid, lease.harness_kind)
                        .await;
                    if !term.confirmed {
                        continue;
                    }
                }
            } else {
                // H5: Only preserve `WaitingForUser` leases when BOTH `is_live` and a matching open
                // `BuilderHarness` question exist (or still within startup grace), and reap dead
                // `Negotiating` leases once past `grace_secs` so dead non-Active leases never wedge
                // a project forever.
                let keep = match lease.state {
                    LeaseState::Active | LeaseState::Negotiating => {
                        is_live || age_secs < grace_secs
                    }
                    LeaseState::WaitingForUser => {
                        let has_open_slot_question = rt
                            .has_open_builder_question_for_slot(pid, lease.harness_kind)
                            .await;
                        (is_live && has_open_slot_question) || age_secs < grace_secs
                    }
                    _ => false,
                };
                if keep {
                    continue;
                }
            }

            let reason = if !owner_online {
                format!(
                    "Released by limbo watchdog (owner `{owner_wid}` offline for {})",
                    format_age_secs(age_secs)
                )
            } else {
                format!(
                    "Released by limbo watchdog (builder {}@{owner_wid} not running for {})",
                    lease.harness_kind,
                    format_age_secs(age_secs)
                )
            };
            let tid_opt = if lease.thread_id.trim().is_empty() {
                None
            } else {
                Some(lease.thread_id.clone())
            };
            let released_hk = lease.harness_kind;
            let lease_claimed_work_ids = lease.claimed_work_ids.clone();
            if !still_valid_leader() {
                return report;
            }
            let _ = rt
                .capture_execution_checkpoint(
                    pid.as_str(),
                    tid_opt.as_deref(),
                    "limbo_watchdog_recovered",
                )
                .await;
            if !still_valid_leader() {
                return report;
            }
            lease.state = LeaseState::Released;
            lease.note = Some(reason.clone());
            lease.updated_at = now;
            // H6: Requeue work & clear thread state ONLY after the durable lease transition succeeds.
            if rt.registry().release_terminated_lease(lease).await.is_ok() {
                project_leases_released += 1;
                report.leases_released += 1;
                if let Some(ref tid) = tid_opt {
                    released_thread_ids.insert(tid.clone());
                }
                released_slots.insert((owner_wid.clone(), released_hk));
                for wid in lease_claimed_work_ids {
                    if !released_work_ids.contains(&wid) {
                        released_work_ids.push(wid);
                    }
                }
                // H5: Expire any orphaned interactive builder prompts bound to this released lease.
                rt.prune_pending_builder_questions(pid, Some(released_hk))
                    .await;
                rt.finish_builder_span(
                    pid.as_str(),
                    released_hk.as_str(),
                    "",
                    None,
                    "aborted",
                    String::new(),
                    Some(reason),
                );
            }
        }

        // Re-read after releases, including any concurrent acquisition or failed release.
        let Ok(open) = rt.registry().list_active_leases(pid).await else {
            continue;
        };
        let writers = open.iter().filter(|l| !l.access.is_read_only());
        let surviving_unscoped_lease = writers.clone().any(|l| l.claimed_work_ids.is_empty());
        let surviving_work_ids: HashSet<_> = writers
            .flat_map(|l| l.claimed_work_ids.iter().cloned())
            .collect();

        // Reconcile stale Busy thread rows that belonged to a just-released dead lease OR
        // have no live busy builder past the grace window.
        if let Ok(threads) = rt.registry().list_threads(pid).await {
            for mut t in threads {
                let t_wid = canonicalize_worker_id(t.worker_id.as_str(), &self_nid);
                let age_secs = now.signed_duration_since(t.updated_at).num_seconds().max(0);
                let belongs_to_released = released_thread_ids.contains(&t.thread_id)
                    || released_slots.contains(&(t_wid.clone(), t.harness_kind));
                if t.status.is_active_turn()
                    && (belongs_to_released || (!paused && age_secs >= grace_secs))
                    && !probe_failed_nodes.contains(&t_wid)
                    && (belongs_to_released
                        || !live_busy.contains_key(&(pid.clone(), t_wid, t.harness_kind)))
                {
                    t.status = ThreadStatus::Idle;
                    t.active_work_ids.clear();
                    t.active_tool = None;
                    t.active_turn_id = None;
                    t.provider_backoff = None;
                    t.updated_at = now;
                    if rt.registry().upsert_thread(t).await.is_ok() {
                        report.stale_threads_cleared += 1;
                    }
                }
            }
        }

        // Also re-queue orphaned Active work items whose lease was just released OR that have
        // no surviving open lease and no live busy builder on this project past the grace window.
        let project_has_any_live_busy = live_busy.keys().any(|(p, w, h)| {
            p == pid
                && !readers.contains(&(w.clone(), *h))
                && !released_slots.contains(&(w.clone(), *h))
        });
        let mut candidate_work_ids: Vec<WorkItemId> = released_work_ids;
        if (!paused || project_leases_released > 0)
            && !project_had_probe_failure
            && !project_has_any_live_busy
            && !surviving_unscoped_lease
        {
            if let Ok(all_items) = rt.registry().store().list_work_items(pid).await {
                for wi in all_items {
                    if wi.status == WorkItemStatus::Active
                        && !surviving_work_ids.contains(&wi.id)
                        && !candidate_work_ids.contains(&wi.id)
                        && now.signed_duration_since(wi.updated_at).num_seconds() >= grace_secs
                    {
                        candidate_work_ids.push(wi.id);
                    }
                }
            }
        }

        let mut requeued_for_proj: Vec<WorkItemId> = Vec::new();
        for wid in candidate_work_ids {
            if !still_valid_leader() {
                return report;
            }
            if surviving_work_ids.contains(&wid) {
                continue;
            }
            if rt
                .requeue_interrupted_active_work_item(
                    pid,
                    &wid,
                    "requeued_limbo_watchdog",
                    "limbo_watchdog",
                    "Recovered from limbo (builder no longer running); re-queued for PM settlement/resumption",
                )
                .await
            {
                requeued_for_proj.push(wid);
                report.work_items_requeued += 1;
            }
        }

        if !paused && (project_leases_released > 0 || !requeued_for_proj.is_empty()) {
            let ids_csv = if requeued_for_proj.is_empty() {
                "(none)".to_string()
            } else {
                requeued_for_proj
                    .iter()
                    .map(WorkItemId::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let body = format!(
                "Limbo Watchdog recovered stranded state on `{pid}`:\n\
                 - Released dead active lease(s): {project_leases_released}\n\
                 - Re-queued orphaned active work item(s): {ids_csv}\n\n\
                 Inspect workspace progress (`inspect_workspace_diff` + existing progress notes & steering notes) and immediately settle completed edits or re-dispatch the recovered work item(s)."
            );
            let packet = ProjectSignalPacket::new(
                format!(
                    "limbo-{}-{}",
                    pid.as_str(),
                    &uuid::Uuid::new_v4().simple().to_string()[..8]
                ),
                pid.clone(),
                ProjectSignalSourceKind::Timer,
                "limbo_watchdog".to_string(),
                format!("Limbo Recovery Watchdog ({})", pid.as_str()),
                "limbo_watchdog_recovered".to_string(),
                body,
            );
            rt.dock_project_signal(packet);
            report.pms_woken.push(pid.to_string());
        }
    }

    report
}

/// Hourly Project Manager settlement & health-check sweep (Leader-only).
///
/// Tracks per-project 1-hour durable cooldowns in `watcher_cooldowns` under
/// [`WATCHER_ID_PM_HOURLY_SETTLEMENT`]. Wakes a project's PM once per hour whenever the
/// non-paused project has ANY active work, queued work, open lease, live busy builder, sync
/// conflict, or detected anomaly, delivering a full ground-truth diagnostic packet so nothing
/// can ever silently drift or sit unsettled for hours.
pub async fn run_hourly_pm_settlement_sweep(rt: &AnvilRuntime, interval_secs: u64) -> usize {
    if !rt.is_writable_leader() {
        return 0;
    }
    let now = Utc::now();
    let (live_busy_map, live_busy_list, online_nodes, probe_failed_nodes) =
        collect_live_busy_builders(rt).await;
    let Ok(projects) = rt.registry().list_projects().await else {
        return 0;
    };

    let mut woken = 0usize;
    for proj in &projects {
        if proj.properties.builder_paused {
            continue;
        }
        let diag = build_project_diagnostics_with_probe(
            rt,
            proj,
            &live_busy_map,
            &live_busy_list,
            &online_nodes,
            &probe_failed_nodes,
            true,
        )
        .await;

        let needs_hourly_check = !diag.active_work_items.is_empty()
            || !diag.queued_work_items.is_empty()
            || !diag.open_leases.is_empty()
            || !diag.live_busy_builders.is_empty()
            || diag.sync_conflicts_count > 0
            || diag.has_anomalies();
        if !needs_hourly_check {
            continue;
        }

        let on_cooldown = rt
            .store()
            .is_watcher_on_cooldown(
                WATCHER_ID_PM_HOURLY_SETTLEMENT,
                proj.id.as_str(),
                "hourly",
                now,
            )
            .unwrap_or(false);
        if on_cooldown {
            continue;
        }

        let _ = rt.store().record_watcher_cooldown(
            WATCHER_ID_PM_HOURLY_SETTLEMENT,
            proj.id.as_str(),
            "hourly",
            interval_secs,
            now,
        );

        let diag_md = diag.render_markdown();
        let body = format!(
            "Hourly Project Manager Settlement & Health Check for `{}`:\n\n\
             {diag_md}\n\n\
             **Required PM Audit:**\n\
             1. If a live builder is actively running and recently emitted harness events, verify it is healthy and leave it undisturbed (no noisy operator message needed).\n\
             2. If any work item or lease is in limbo, stalled/silent for a long time, aborted without settlement, or has finished uncommitted edits in the workspace, settle it cleanly now (release/re-queue/complete/commit as appropriate).\n\
             3. If eligible queued work is sitting idle with 0 active builders and no blocking operator question, dispatch the highest-priority eligible item now.",
            proj.id
        );
        let packet = ProjectSignalPacket::new(
            format!(
                "pm-hourly-{}-{}",
                proj.id.as_str(),
                &uuid::Uuid::new_v4().simple().to_string()[..8]
            ),
            proj.id.clone(),
            ProjectSignalSourceKind::Timer,
            WATCHER_ID_PM_HOURLY_SETTLEMENT.to_string(),
            format!("Hourly PM Settlement Check ({})", proj.id.as_str()),
            format!("hourly_settlement:{}s", interval_secs),
            body,
        );
        rt.dock_project_signal(packet);
        woken += 1;
    }
    woken
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{AnvilRuntimeConfig, AnvilRuntimeOverrides};
    use anvil_projects::{NewHarnessEvent, NewWorkItem, Project, StackLease, TrackedThread, WorkerId};
    use anvil_protocol::{DaemonEvent, ExecutionSpanDto};

    async fn start_test_runtime() -> AnvilRuntime {
        let cfg = AnvilRuntimeConfig {
            enable_live_llm: false,
            mesh_provider: anvil_protocol::MeshProviderKind::Static,
            ..AnvilRuntimeConfig::default()
        };
        AnvilRuntime::start_with_overrides(cfg, AnvilRuntimeOverrides::default())
            .await
            .expect("start test runtime")
    }

    #[tokio::test]
    async fn builder_target_switch_releases_open_lease_requeues_active_work_and_wakes_pm() {
        let rt = start_test_runtime().await;
        let pid = ProjectId::new("world-econ-switch");
        let mut proj = Project::new(pid.clone(), "World Economy");
        proj.properties.preferred_harness = HarnessKind::Codex;
        proj.properties.preferred_model = "gpt-6.3-astra:xhigh".to_string();
        rt.registry().register_project(proj).await.unwrap();

        let w1 = rt
            .registry()
            .enqueue(&pid, NewWorkItem::new("Decouple WASM", "Shrink wasm"))
            .await
            .unwrap();
        rt.registry()
            .sync_work_status(
                &pid,
                &w1.id,
                WorkItemStatus::Active,
                Some("WASM shrunk to 1.1 MB".into()),
            )
            .await
            .unwrap();
        let lease = StackLease::new(
            "lease-we-codex-1",
            pid.clone(),
            "thread-codex-1",
            WorkerId::local(),
            HarnessKind::Codex,
            1,
            vec![w1.id.clone()],
        );
        rt.registry().upsert_lease(lease).await.unwrap();
        let mut thread = TrackedThread::new_managed(
            "thread-codex-1",
            pid.clone(),
            WorkerId::local(),
            HarnessKind::Codex,
            "sess-1",
            "gpt-6.3-astra:xhigh",
        );
        thread.status = ThreadStatus::Busy;
        thread.active_work_ids = vec![w1.id.clone()];
        rt.registry().upsert_thread(thread).await.unwrap();

        // Also register a second project holding a WaitingForUser lease to ensure it is preserved.
        let pid_wait = ProjectId::new("waiting-proj");
        let mut wait_proj = Project::new(pid_wait.clone(), "Waiting Project");
        wait_proj.properties.preferred_harness = HarnessKind::Codex;
        wait_proj.properties.preferred_model = "gpt-6.3-astra:xhigh".to_string();
        rt.registry().register_project(wait_proj).await.unwrap();
        let mut wait_lease = StackLease::new(
            "lease-waiting-1",
            pid_wait.clone(),
            "thread-wait-1",
            WorkerId::local(),
            HarnessKind::Codex,
            1,
            vec![],
        );
        wait_lease.state = LeaseState::WaitingForUser;
        rt.registry().upsert_lease(wait_lease).await.unwrap();

        // Subscribe to daemon events to confirm PM wake signal is emitted.
        let mut rx = rt.subscribe();

        // Simulate Quota Strategist evacuating `world-econ-switch` from codex -> agy.
        let _ = rt
            .set_project_builder_policy_direct(
                pid.as_str(),
                Some("agy"),
                Some("gemini-4-neon-xhigh"),
                None,
                None,
                None,
                None,
                None,
                None,
                false,
                "quota_strategist",
            )
            .await
            .expect("builder target switch succeeds");

        // Lease must be cleanly Released (NOT left Active in limbo!).
        assert!(
            rt.registry().list_active_leases(&pid).await.unwrap().is_empty(),
            "open Active lease must be released on builder target switch"
        );
        let closed = rt.registry().list_leases(&pid, 5).await.unwrap();
        assert_eq!(closed[0].state, LeaseState::Released);
        assert!(
            closed[0]
                .note
                .as_deref()
                .unwrap_or("")
                .contains("Builder target switched"),
            "released lease should explain target switch: {:?}",
            closed[0].note
        );

        // Work item must be returned to Queued while preserving progress note!
        let w1_after = rt.registry().get_work_item(&pid, &w1.id).await.unwrap().unwrap();
        assert_eq!(w1_after.status, WorkItemStatus::Queued);
        assert!(
            w1_after
                .progress_note
                .as_deref()
                .unwrap_or("")
                .contains("WASM shrunk to 1.1 MB"),
            "progress_note must be preserved: {:?}",
            w1_after.progress_note
        );

        // Busy thread must be cleared to Idle.
        let threads = rt.registry().list_threads(&pid).await.unwrap();
        assert!(threads.iter().all(|t| t.status == ThreadStatus::Idle));

        // PM handoff wake signal must have been emitted.
        let mut saw_handoff_signal = false;
        while let Ok(env) = rx.try_recv() {
            if let DaemonEvent::ProjectSignalEmitted {
                project_id,
                source_id,
                ..
            } = env.event
                && project_id == pid.as_str()
                && source_id == "builder_handoff"
            {
                saw_handoff_signal = true;
            }
        }
        assert!(
            saw_handoff_signal,
            "switching target while a builder is active must dock a builder_handoff PM wake signal"
        );

        // WaitingForUser lease on another project stays preserved on policy switch.
        let _ = rt
            .set_project_builder_policy_direct(
                pid_wait.as_str(),
                Some("agy"),
                Some("gemini-4-neon-xhigh"),
                None,
                None,
                None,
                None,
                None,
                None,
                false,
                "quota_strategist",
            )
            .await
            .unwrap();
        let wait_active = rt.registry().list_active_leases(&pid_wait).await.unwrap();
        assert_eq!(wait_active.len(), 1);
        assert_eq!(wait_active[0].state, LeaseState::WaitingForUser);

        rt.shutdown().await;
    }

    #[tokio::test]
    async fn periodic_limbo_watchdog_recovers_dead_active_lease_and_respects_grace_and_paused() {
        let rt = start_test_runtime().await;
        let stale_at = Utc::now() - chrono::Duration::minutes(10);

        // 1. Zombie project: stale Active lease + stale Active work item + stale Busy thread, 0 live builders.
        let pid_zombie = ProjectId::new("zombie-proj");
        rt.registry()
            .register_project(Project::new(pid_zombie.clone(), "Zombie"))
            .await
            .unwrap();
        let wz = rt
            .registry()
            .enqueue(&pid_zombie, NewWorkItem::new("Zombie Task", "Do Z"))
            .await
            .unwrap();
        let mut wz_active = rt
            .registry()
            .sync_work_status(&pid_zombie, &wz.id, WorkItemStatus::Active, Some("half done".into()))
            .await
            .unwrap();
        wz_active.updated_at = stale_at;
        rt.registry().store().upsert_work_item(&wz_active).await.unwrap();

        let mut lease_z = StackLease::new(
            "lease-zombie",
            pid_zombie.clone(),
            "thread-zombie",
            WorkerId::local(),
            HarnessKind::Codex,
            1,
            vec![wz.id.clone()],
        );
        lease_z.created_at = stale_at;
        lease_z.updated_at = stale_at;
        rt.registry().upsert_lease(lease_z).await.unwrap();

        let mut tz = TrackedThread::new_managed(
            "thread-zombie",
            pid_zombie.clone(),
            WorkerId::local(),
            HarnessKind::Codex,
            "s-z",
            "gpt-6.3-astra",
        );
        tz.status = ThreadStatus::Busy;
        tz.updated_at = stale_at;
        rt.registry().upsert_thread(tz).await.unwrap();

        // 2. Fresh project: inside the 120s startup grace window — MUST NOT be touched!
        let pid_fresh = ProjectId::new("fresh-proj");
        rt.registry()
            .register_project(Project::new(pid_fresh.clone(), "Fresh"))
            .await
            .unwrap();
        let wf = rt
            .registry()
            .enqueue(&pid_fresh, NewWorkItem::new("Fresh Task", "Starting up"))
            .await
            .unwrap();
        rt.registry()
            .sync_work_status(&pid_fresh, &wf.id, WorkItemStatus::Active, None)
            .await
            .unwrap();
        let lease_f = StackLease::new(
            "lease-fresh",
            pid_fresh.clone(),
            "thread-fresh",
            WorkerId::local(),
            HarnessKind::Agy,
            1,
            vec![wf.id.clone()],
        );
        rt.registry().upsert_lease(lease_f).await.unwrap();

        // 3. Paused project: stale lease but builder_paused=true — MUST NOT be woken/touched!
        let pid_paused = ProjectId::new("paused-proj");
        let mut p_paused = Project::new(pid_paused.clone(), "Paused");
        p_paused.properties.builder_paused = true;
        rt.registry().register_project(p_paused).await.unwrap();
        let mut lease_p = StackLease::new(
            "lease-paused",
            pid_paused.clone(),
            "thread-paused",
            WorkerId::local(),
            HarnessKind::Codex,
            1,
            vec![],
        );
        lease_p.updated_at = stale_at;
        rt.registry().upsert_lease(lease_p).await.unwrap();

        // Before recovery, cluster_idle_snapshot should NOT count the 10-minute-old zombie work
        // item as a live builder — only the fresh project's startup grace item counts (1, not 2!).
        let (_, _, active_before) = rt.cluster_idle_snapshot().await;
        assert_eq!(
            active_before, 1,
            "stale zombie Active work item must not inflate cluster_idle_snapshot active_builders"
        );

        // Re-assert stale Busy thread row (since `collect_active_builders_for_node` inside
        // `cluster_idle_snapshot` may have already reconciled the thread row while leaving the
        // dead lease & Active work item stranded) so we also verify `reconcile_limbo_projects_once`
        // heals stale Busy threads on its own.
        let mut tz_stale = TrackedThread::new_managed(
            "thread-zombie",
            pid_zombie.clone(),
            WorkerId::local(),
            HarnessKind::Codex,
            "s-z",
            "gpt-6.3-astra",
        );
        tz_stale.status = ThreadStatus::Busy;
        tz_stale.updated_at = stale_at;
        rt.registry().store().upsert_thread(&tz_stale).await.unwrap();

        let reader = StackLease::new(
            "review",
            pid_zombie.clone(),
            "review",
            WorkerId::local(),
            HarnessKind::Pi,
            1,
            vec![],
        )
        .with_access(anvil_projects::LeaseAccess::ReadOnly);
        rt.registry().upsert_lease(reader).await.unwrap();
        let report = reconcile_limbo_projects_once(&rt, DEFAULT_LIMBO_LEASE_GRACE_SECS).await;
        assert_eq!(report.leases_released, 1);
        assert_eq!(report.work_items_requeued, 1);
        assert_eq!(report.stale_threads_cleared, 1);
        assert_eq!(report.pms_woken, vec!["zombie-proj".to_string()]);
        let z_threads = rt.registry().list_threads(&pid_zombie).await.unwrap();
        assert!(z_threads.iter().all(|t| t.status == ThreadStatus::Idle));

        // Verify zombie project recovered cleanly.
        let survivors = rt.registry().list_active_leases(&pid_zombie).await.unwrap();
        assert_eq!(survivors.len(), 1);
        assert!(survivors[0].access.is_read_only());
        assert!(rt.store().list_all_execution_checkpoints().unwrap().iter()
            .any(|cp| cp.lease_id.as_deref() == Some("lease-zombie")));
        let wz_after = rt.registry().get_work_item(&pid_zombie, &wz.id).await.unwrap().unwrap();
        assert_eq!(wz_after.status, WorkItemStatus::Queued);
        assert!(wz_after.progress_note.as_deref().unwrap_or("").contains("half done"));

        // Verify fresh and paused projects stayed untouched.
        assert_eq!(rt.registry().list_active_leases(&pid_fresh).await.unwrap().len(), 1);
        assert_eq!(
            rt.registry().get_work_item(&pid_fresh, &wf.id).await.unwrap().unwrap().status,
            WorkItemStatus::Active
        );
        assert_eq!(rt.registry().list_active_leases(&pid_paused).await.unwrap().len(), 1);

        let mut fenced = rt
            .registry()
            .get_active_lease(&pid_paused)
            .await
            .unwrap()
            .unwrap();
        fenced.state = anvil_projects::LeaseState::Fenced;
        rt.registry().upsert_lease(fenced).await.unwrap();
        let report = reconcile_limbo_projects_once(&rt, DEFAULT_LIMBO_LEASE_GRACE_SECS).await;
        assert_eq!(report.leases_released, 1);
        assert!(
            rt.registry()
                .list_active_leases(&pid_paused)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            rt.registry()
                .get_project(&pid_paused)
                .await
                .unwrap()
                .unwrap()
                .properties
                .builder_paused
        );

        rt.shutdown().await;
    }

    #[tokio::test]
    async fn hourly_pm_settlement_sweep_wakes_unsettled_projects_once_per_hour_and_skips_clean_idle() {
        let rt = start_test_runtime().await;
        let pid_work = ProjectId::new("queued-proj");
        rt.registry()
            .register_project(Project::new(pid_work.clone(), "Queued"))
            .await
            .unwrap();
        rt.registry()
            .enqueue(&pid_work, NewWorkItem::new("Queued Task", "Needs PM"))
            .await
            .unwrap();

        let pid_idle = ProjectId::new("clean-idle-proj");
        rt.registry()
            .register_project(Project::new(pid_idle.clone(), "Clean Idle"))
            .await
            .unwrap();

        let mut rx = rt.subscribe();
        let first = run_hourly_pm_settlement_sweep(&rt, DEFAULT_PM_HOURLY_SETTLEMENT_INTERVAL_SECS).await;
        assert_eq!(first, 1, "only the project with unsettled/queued work should be woken");

        let mut woken_pids = Vec::new();
        while let Ok(env) = rx.try_recv() {
            if let DaemonEvent::ProjectSignalEmitted {
                project_id,
                source_id,
                ..
            } = env.event
                && source_id == WATCHER_ID_PM_HOURLY_SETTLEMENT
            {
                woken_pids.push(project_id);
            }
        }
        assert_eq!(woken_pids, vec!["queued-proj".to_string()]);

        // Immediate second sweep within the 1-hour durable cooldown must be a 0-wakeup no-op.
        let second = run_hourly_pm_settlement_sweep(&rt, DEFAULT_PM_HOURLY_SETTLEMENT_INTERVAL_SECS).await;
        assert_eq!(second, 0, "durable 1h cooldown must prevent duplicate hourly wakeups");

        rt.shutdown().await;
    }

    #[tokio::test]
    async fn live_diagnostics_and_runtime_database_views_detect_limbo_and_query_events() {
        let rt = start_test_runtime().await;
        let stale_at = Utc::now() - chrono::Duration::hours(2);
        let pid = ProjectId::new("world-econ-diag");
        rt.registry()
            .register_project(Project::new(pid.clone(), "World Economy"))
            .await
            .unwrap();
        let wi = rt
            .registry()
            .enqueue(&pid, NewWorkItem::new("Decouple WASM", "Shrink"))
            .await
            .unwrap();
        let mut wi_active = rt
            .registry()
            .sync_work_status(&pid, &wi.id, WorkItemStatus::Active, Some("dispatched to codex".into()))
            .await
            .unwrap();
        wi_active.updated_at = stale_at;
        rt.registry().store().upsert_work_item(&wi_active).await.unwrap();

        let mut lease = StackLease::new(
            "lease-diag-1",
            pid.clone(),
            "thread-diag-1",
            WorkerId::local(),
            HarnessKind::Codex,
            1,
            vec![wi.id.clone()],
        );
        lease.created_at = stale_at;
        lease.updated_at = stale_at;
        rt.registry().upsert_lease(lease).await.unwrap();

        let _ = rt
            .registry()
            .append_harness_event(NewHarnessEvent {
                project_id: pid.clone(),
                thread_id: "thread-diag-1".to_string(),
                worker_id: WorkerId::local(),
                harness_kind: HarnessKind::Codex,
                lease_id: Some("lease-diag-1".to_string()),
                stack_revision: 1,
                event_type: "item/completed".to_string(),
                summary: "PASS responsive tests".to_string(),
                raw_json: "{}".to_string(),
            })
            .await;

        rt.persist_span(ExecutionSpanDto {
            span_id: "builder-world-econ-diag-codex-1".to_string(),
            building_id: "builder:world-econ-diag:codex".to_string(),
            building_label: "Builder codex".to_string(),
            kind: "builder".to_string(),
            project_id: Some(pid.to_string()),
            work_item_id: Some(wi.id.to_string()),
            burst_id: None,
            source_message_ids: Vec::new(),
            status: "aborted".to_string(),
            input_text: "Decouple WASM".to_string(),
            output_text: "WASM shrunk to 1.06 MB before abort".to_string(),
            actual_prompt: String::new(),
            supplied_context: String::new(),
            context_report: None,
            model: "gpt-6.3-astra:xhigh".to_string(),
            requested_model: None,
            harness: Some("codex".to_string()),
            input_tokens: 100,
            output_tokens: 50,
            cached_input_tokens: 0,
            uncached_input_tokens: 100,
            latency: None,
            reasoning_summary: None,
            tool_calls: Vec::new(),
            started_at: stale_at,
            finished_at: Some(stale_at + chrono::Duration::minutes(8)),
            duration_ms: 480_000,
            failure_detail: Some("Evacuated off codex".to_string()),
            db_changes: Vec::new(),
        });

        let diag = collect_project_live_diagnostics(&rt, &pid)
            .await
            .expect("diagnostics built");
        assert!(diag.has_anomalies(), "must detect orphaned active lease & work");
        let md = diag.render_markdown();
        assert!(md.contains("ORPHANED_ACTIVE_LEASE"), "markdown should flag orphaned lease: {md}");
        assert!(md.contains("ORPHANED_ACTIVE_WORK"), "markdown should flag orphaned active work: {md}");
        assert!(md.contains("Live running builder processes:** **0**"));
        assert!(md.contains("aborted"));

        // Verify all key read-only database inspector views return structured results.
        let audit = query_runtime_database_view(&rt, &json!({ "view": "limbo_audit" }))
            .await
            .unwrap();
        assert!(audit["anomaly_count"].as_u64().unwrap_or(0) >= 1);

        let spans_view = query_runtime_database_view(
            &rt,
            &json!({ "view": "execution_spans", "project_id": pid.as_str(), "status": "aborted" }),
        )
        .await
        .unwrap();
        assert_eq!(spans_view["count"].as_u64(), Some(1));

        let he_view = query_runtime_database_view(
            &rt,
            &json!({ "view": "harness_events", "project_id": pid.as_str() }),
        )
        .await
        .unwrap();
        assert_eq!(he_view["count"].as_u64(), Some(1));

        let counts_view = query_runtime_database_view(&rt, &json!({ "view": "table_counts" }))
            .await
            .unwrap();
        assert!(counts_view["counts"]["open_leases_total"].as_i64().unwrap_or(0) >= 1);

        let daemon_view = query_runtime_database_view(
            &rt,
            &json!({ "view": "daemon_events", "project_id": pid.as_str(), "limit": 10 }),
        )
        .await
        .unwrap();
        assert!(daemon_view["events"].is_array());

        rt.shutdown().await;
    }
}
