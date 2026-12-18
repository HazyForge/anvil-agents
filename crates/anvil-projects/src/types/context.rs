use serde::{Deserialize, Serialize};

use super::project::Project;
use super::stack::ProjectStack;
use super::worker::PropertyState;

/// Compact globally-readable view of one project: its metadata, summary, and current job stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSnapshot {
    pub project: Project,
    pub stack: ProjectStack,
}

impl ProjectSnapshot {
    /// Render a concise, token-efficient summary block for Categorizer or Coordinator context.
    pub fn render_compact(&self) -> String {
        let mut s = String::new();
        let aliases = if self.project.aliases.is_empty() {
            String::new()
        } else {
            format!(" aliases=[{}]", self.project.aliases.join(", "))
        };
        s.push_str(&format!(
            "- `{}` (\"{}\"{aliases})",
            self.project.id, self.project.name
        ));
        if !self.project.summary.trim().is_empty() {
            s.push_str(&format!(" — {}", self.project.summary.trim()));
        }
        s.push('\n');

        let git_status = match &self.project.properties.git_repo {
            PropertyState::Missing => "MISSING".to_string(),
            PropertyState::Dismissed => "DISMISSED".to_string(),
            PropertyState::Acquired(binding) => binding.compact_label(),
        };
        let paused = if self.project.properties.builder_paused {
            " [PAUSED]"
        } else {
            ""
        };
        let focus_tag = match self.project.properties.focus_rank {
            Some(rank) => format!(" | focus=#{rank}"),
            None => String::new(),
        };
        let lock_tag = if self.project.properties.machine_locked {
            " | machine_lock=locked"
        } else {
            " | machine_lock=unlocked(dual-node)"
        };
        s.push_str(&format!(
            "  WORKSPACE: git_repo={git_status}{lock_tag}{focus_tag} | builder={} ({}){paused} | stack_rev=r{}\n",
            self.project.properties.preferred_harness,
            self.project.properties.preferred_model,
            self.project.stack_revision
        ));

        let active_list = self.stack.all_active();
        if !active_list.is_empty() {
            for active in active_list {
                let qa_tag = if active.is_human_trier_review() {
                    " [HUMAN TRIER QA]"
                } else {
                    ""
                };
                s.push_str(&format!(
                    "  ACTIVE {}: \"{}\" (agent={}){qa_tag}",
                    active.id, active.title, active.agent_name
                ));
                if let Some(prog) = &active.progress_note {
                    s.push_str(&format!(" [progress: {prog}]"));
                }
                s.push('\n');
                for note in &active.steering_notes {
                    s.push_str(&format!("    steer: {}\n", note.directive));
                }
            }
        } else {
            s.push_str("  ACTIVE: (idle)\n");
        }

        if !self.stack.queued.is_empty() {
            let items: Vec<String> = self
                .stack
                .queued
                .iter()
                .map(|w| {
                    let agent_tag = if w.is_human_trier_review() {
                        format!(" agent={} [HUMAN TRIER QA]", w.agent_name)
                    } else if !w.agent_name.is_empty()
                        && w.agent_name != "default"
                        && w.agent_name != self.project.default_agent
                    {
                        format!(" agent={}", w.agent_name)
                    } else {
                        String::new()
                    };
                    if w.steering_notes.is_empty() {
                        format!("{} (p={}{agent_tag}) \"{}\"", w.id, w.priority, w.title)
                    } else {
                        let notes: Vec<&str> = w
                            .steering_notes
                            .iter()
                            .map(|n| n.directive.as_str())
                            .collect();
                        format!(
                            "{} (p={}{agent_tag}) \"{}\" [steer: {}]",
                            w.id,
                            w.priority,
                            w.title,
                            notes.join(" | ")
                        )
                    }
                })
                .collect();
            s.push_str(&format!("  QUEUED: {}\n", items.join(", ")));
        } else {
            s.push_str("  QUEUED: (none)\n");
        }

        if !self.stack.recent_terminal.is_empty() {
            let done: Vec<String> = self
                .stack
                .recent_terminal
                .iter()
                .map(|w| format!("{} [{}] \"{}\"", w.id, w.status.as_str(), w.title))
                .collect();
            s.push_str(&format!("  RECENT: {}\n", done.join(", ")));
        }

        s
    }
}

/// Live resource, storage, shared-host, and warm-cache placement telemetry attached to a
/// [`ClusterNodeSummary`] (`Eq`-safe fixed-point representation so placement stays canonical and
/// deterministic across every scheduler and Project Manager call site; AA-010 / AA-011).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodePlacementTelemetry {
    /// Deterministic underlying physical/VM host identifier (shared across sibling WSL2 distros; AA-011).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_host_id: Option<String>,
    /// Available non-root disk capacity in MiB (independent per node even on shared WSL2 hosts; AA-009/AA-010).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_available_mib: Option<u64>,
    /// Total disk capacity in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_total_mib: Option<u64>,
    /// Canonical available disk percentage in tenths of a percent (`0..=1000` => `0.0%..=100.0%`; AA-009).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_available_tenths_pct: Option<u16>,
    /// Exact available disk bytes for pre-rounding threshold evaluation (ANV-34).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_available_bytes: Option<u64>,
    /// Exact total disk bytes for pre-rounding threshold evaluation (ANV-34).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_total_bytes: Option<u64>,
    /// Observed CPU usage in tenths of a percent (`0..=1000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_used_tenths_pct: Option<u16>,
    /// Observed RAM usage in tenths of a percent (`0..=1000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_used_tenths_pct: Option<u16>,
    /// Active builders currently running on this specific node.
    #[serde(default)]
    pub active_builders: usize,
    /// Whether `active_builders` came from live measured telemetry (`Some(false)` = telemetry unavailable; ANV-30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_builders_known: Option<bool>,
    /// Combined active builders running across ALL sibling nodes sharing `physical_host_id` (AA-011).
    #[serde(default)]
    pub combined_host_active_builders: usize,
    /// Project IDs that already have an existing git workspace or fresh replica on this node (AA-010).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub existing_repo_projects: Vec<String>,
    /// Project IDs that have warm build caches (`target/`, `node_modules/`, `.venv/`) on this node (AA-010).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warm_cache_projects: Vec<String>,
    /// Coding harnesses verified as locally installed and authenticated/ready on this node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ready_harnesses: Vec<String>,
}

impl NodePlacementTelemetry {
    /// Exact available GiB (unrounded, for threshold checks before display rounding; ANV-34).
    pub fn disk_available_gib_exact(&self) -> Option<f64> {
        if let Some(bytes) = self.disk_available_bytes {
            if self.disk_total_bytes.is_some_and(|t| t > 0) {
                return Some(bytes as f64 / (1024.0 * 1024.0 * 1024.0));
            }
        }
        self.disk_available_mib.map(|m| m as f64 / 1024.0)
    }

    pub fn disk_available_gib(&self) -> Option<f64> {
        self.disk_available_gib_exact()
            .map(|g| (g * 10.0).round() / 10.0)
    }

    /// Exact available disk percentage (unrounded, `available / total * 100`, ANV-34).
    pub fn disk_available_percent_exact(&self) -> Option<f64> {
        if let (Some(avail), Some(total)) = (self.disk_available_bytes, self.disk_total_bytes) {
            if total > 0 {
                return Some(((avail as f64 / total as f64) * 100.0).clamp(0.0, 100.0));
            }
            return None;
        }
        if let (Some(avail), Some(total)) = (self.disk_available_mib, self.disk_total_mib) {
            if total > 0 {
                return Some(((avail as f64 / total as f64) * 100.0).clamp(0.0, 100.0));
            }
            return None;
        }
        self.disk_available_tenths_pct.map(|t| (t as f64) / 10.0)
    }

    pub fn disk_available_percent(&self) -> Option<f64> {
        self.disk_available_percent_exact()
            .map(|p| (p * 10.0).round() / 10.0)
    }

    pub fn cpu_used_percent(&self) -> Option<f64> {
        self.cpu_used_tenths_pct.map(|t| (t as f64) / 10.0)
    }

    pub fn mem_used_percent(&self) -> Option<f64> {
        self.mem_used_tenths_pct.map(|t| (t as f64) / 10.0)
    }

    pub fn has_existing_repo(&self, project_id: &str) -> bool {
        self.existing_repo_projects
            .iter()
            .any(|p| p.eq_ignore_ascii_case(project_id))
    }

    pub fn has_warm_cache(&self, project_id: &str) -> bool {
        self.warm_cache_projects
            .iter()
            .any(|p| p.eq_ignore_ascii_case(project_id))
    }

    pub fn has_ready_harness(&self, harness: &str) -> bool {
        self.ready_harnesses
            .iter()
            .any(|h| h.eq_ignore_ascii_case(harness))
    }
}

/// Compact summary of one cluster daemon node (local leader or connected peer) with its
/// OS/environment, capabilities (e.g. `macos`, `ios`, `xcode`, `linux`, `wsl`, `archlinux`, `gpu`),
/// available coding harnesses, and optional live placement telemetry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterNodeSummary {
    pub node_id: String,
    pub label: String,
    pub role: String,
    pub online: bool,
    pub is_local: bool,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub harnesses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertise_addr: Option<String>,
    /// True when this node runs in isolated Sandbox Node mode (non-voting observer,
    /// explicit-only workload placement, jailed to `sandbox_root`).
    #[serde(default)]
    pub sandbox: bool,
    /// Canonical host root directory confining workspaces, path syncs, and ops commands on a Sandbox Node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_root: Option<String>,
    #[serde(default)]
    pub telemetry: NodePlacementTelemetry,
}

impl ClusterNodeSummary {
    pub fn is_sandbox(&self) -> bool {
        self.sandbox || self.has_capability("sandbox")
    }
    pub fn matches_target(&self, raw: &str) -> bool {
        let needle = raw.trim();
        if needle.is_empty() {
            return false;
        }
        if needle.eq_ignore_ascii_case("local") {
            return self.is_local;
        }
        self.node_id.eq_ignore_ascii_case(needle)
            || self.label.eq_ignore_ascii_case(needle)
            || (!self.environment.is_empty() && self.environment.eq_ignore_ascii_case(needle))
    }

    pub fn has_capability(&self, cap: &str) -> bool {
        let needle = cap.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return false;
        }
        self.os.eq_ignore_ascii_case(&needle)
            || self.environment.eq_ignore_ascii_case(&needle)
            || self.arch.eq_ignore_ascii_case(&needle)
            || self
                .capabilities
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&needle))
    }

    pub fn satisfies_all(&self, required: &[&str]) -> bool {
        required.iter().all(|req| self.has_capability(req))
    }

    pub fn render_compact(&self) -> String {
        let status = if self.online { "online" } else { "OFFLINE" };
        let local_tag = if self.is_local { ", local" } else { "" };
        let sandbox_tag = if self.is_sandbox() {
            " · SANDBOX (explicit-only)"
        } else {
            ""
        };
        let plat = match (self.os.trim(), self.environment.trim()) {
            ("", "") => "unknown-os".to_string(),
            (os, "") => os.to_string(),
            ("", env) => env.to_string(),
            (os, env) if os.eq_ignore_ascii_case(env) => os.to_string(),
            (os, env) => format!("{os}/{env}"),
        };
        let caps = if self.capabilities.is_empty() {
            String::new()
        } else {
            format!(" caps=[{}]", self.capabilities.join(", "))
        };
        let harnesses = if self.harnesses.is_empty() {
            String::new()
        } else {
            format!(" harnesses=[{}]", self.harnesses.join(", "))
        };
        let ready_harnesses = if self.telemetry.ready_harnesses.is_empty() {
            String::new()
        } else {
            format!(" ready=[{}]", self.telemetry.ready_harnesses.join(", "))
        };
        let disk_tag = match (
            self.telemetry.disk_available_gib(),
            self.telemetry.disk_available_percent(),
        ) {
            (Some(gib), Some(pct)) => format!(" disk_avail={gib:.1}GiB({pct:.1}%)"),
            (Some(gib), None) => format!(" disk_avail={gib:.1}GiB"),
            _ => String::new(),
        };
        let host_tag = self
            .telemetry
            .physical_host_id
            .as_deref()
            .map(|h| format!(" host={h}"))
            .unwrap_or_default();
        format!(
            "- `{}` (id=`{}` · {}{local_tag}{sandbox_tag} · {status} · {plat}{caps}{harnesses}{ready_harnesses}{disk_tag}{host_tag})\n",
            self.label, self.node_id, self.role
        )
    }
}

/// Deterministic capability-aware node placement result.
///
/// Keeps normal workflows zero-friction (`AutoDefault` / `AutoMatched`) so the user rarely
/// needs to think about which machine executes work, while strictly respecting platform-locked
/// constraints (e.g. iOS / Xcode / SwiftUI requires a `macos` node) and explicit host overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodePlacementDecision {
    /// User explicitly pinned a host (via chat host chip or message text).
    Explicit {
        node: ClusterNodeSummary,
        /// Optional warning when the pinned host lacks a hard capability inferred from the task
        /// (e.g. user pinned `archlinux` while asking for an iOS/Xcode build).
        warning: Option<String>,
    },
    /// User left routing on `Auto` and a hard platform requirement auto-selected a capable online node.
    AutoMatched {
        node: ClusterNodeSummary,
        required_capabilities: Vec<String>,
        reason: String,
    },
    /// User left routing on `Auto` and the task has no special platform constraints.
    AutoDefault { node: ClusterNodeSummary },
    /// A hard platform requirement (e.g. iOS/Xcode on macOS) cannot be satisfied by ANY online node.
    UnsatisfiedRequirement {
        required_capabilities: Vec<String>,
        reason: String,
        available_nodes: Vec<String>,
    },
}

/// Infer hard platform/hardware capabilities required by a task description (conservative — only
/// fires on unambiguous platform-locked requirements so general tasks stay smoothly unconstrained).
pub fn infer_required_capabilities(text: &str) -> Vec<&'static str> {
    let lower = text.to_ascii_lowercase();
    let mut reqs: Vec<&'static str> = Vec::new();

    let needs_ios = contains_any_token(
        &lower,
        &[
            "ios app",
            "ios build",
            "ios simulator",
            "iphone app",
            "ipad app",
            "ipados",
            "xcode",
            "xcodebuild",
            "xcodegen",
            "xcframework",
            "swiftui",
            "uikit",
            "testflight",
            "cocoapods",
            "ios target",
            "build ios",
            "run on ios",
            "ios",
        ],
    );
    let needs_macos = contains_any_token(
        &lower,
        &[
            "macos app",
            "mac app",
            "appkit",
            "darwin",
            "notarize",
            "dmg",
            "on mac",
            "mac only",
        ],
    );
    let needs_gpu = contains_any_token(&lower, &["cuda", "tensorrt", "nvidia gpu", "gpu training"]);

    // Avoid false positive when user mentions "iOS" purely as a client/device (e.g. "from my iOS phone" / "pair iOS")
    let ios_is_only_client_mention = needs_ios
        && !contains_any_token(
            &lower,
            &[
                "build",
                "compile",
                "xcode",
                "xcframework",
                "simulator",
                "swiftui",
                "uikit",
                "testflight",
                "cocoapods",
                "ios app",
                "iphone app",
                "ipad app",
                "ipa",
                "swift",
                "archive",
                "sign",
            ],
        );

    if needs_ios && !ios_is_only_client_mention {
        reqs.push("macos");
        reqs.push("ios");
    } else if needs_macos {
        reqs.push("macos");
    }

    if needs_gpu {
        reqs.push("gpu");
    }

    reqs
}

fn contains_any_token(haystack: &str, patterns: &[&str]) -> bool {
    patterns.iter().any(|pat| {
        if pat.contains(' ') {
            haystack.contains(pat)
        } else {
            // Word-boundary check so "ios" doesn't match "curious" or "various"
            haystack
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                .any(|tok| tok == *pat)
        }
    })
}

/// Workload storage/compute size classification used by disk-aware automatic placement (AA-010).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadSizeClass {
    Lightweight,
    Standard,
    HeavyBuild,
}

impl WorkloadSizeClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lightweight => "lightweight",
            Self::Standard => "standard",
            Self::HeavyBuild => "heavy_build",
        }
    }
}

/// Per-node breakdown produced by [`resolve_node_placement_detailed`] (AA-010 / AA-011).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoredNodeCandidate {
    pub node: ClusterNodeSummary,
    pub eligible: bool,
    pub score: i32,
    pub has_existing_repo: bool,
    pub has_warm_build_cache: bool,
    pub rejection_reason: Option<String>,
    pub notes: Vec<String>,
}

/// Full canonical output of [`resolve_node_placement_detailed`] shared by both real execution
/// routing and Studio/DB placement audit records (AA-010).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailedNodePlacement {
    pub decision: NodePlacementDecision,
    pub workload_size: WorkloadSizeClass,
    pub strategy: String,
    pub reasons: Vec<String>,
    pub candidates: Vec<ScoredNodeCandidate>,
}

/// Classify a task hint into `Lightweight`, `Standard`, or `HeavyBuild` for disk-aware scheduling (AA-010).
pub fn classify_workload_size(text_hint: &str) -> WorkloadSizeClass {
    let lower = text_hint.to_ascii_lowercase();
    if contains_any_token(
        &lower,
        &[
            "cargo",
            "rust",
            "compile",
            "full-stack",
            "fullstack",
            "sqlite",
            "tauri",
            "wasm",
            "docker",
            "unreal",
            "android",
            "xcode",
            "monorepo",
            "benchmark",
            "webpack",
            "vite",
            "next.js",
            "nextjs",
            "react app",
            "build app",
            "build a ",
            "build an ",
            "application",
            "service",
            "server",
            "database",
            "concurrent",
            "forgeplan",
            "stockroom",
        ],
    ) {
        return WorkloadSizeClass::HeavyBuild;
    }
    if contains_any_token(
        &lower,
        &[
            "readme",
            "docs",
            "documentation",
            "note",
            "typo",
            "rename",
            "config",
            "lightweight",
            "small script",
            "quick fix",
            "minutejar",
        ],
    ) {
        return WorkloadSizeClass::Lightweight;
    }
    WorkloadSizeClass::Standard
}

/// Resolve the ideal target node for a task given live cluster nodes (including disk headroom,
/// shared physical-host pressure, warm caches, and required capabilities/toolchains), an optional
/// explicit target host, and the natural-language task hint (AA-010 / AA-011 / AA-014).
pub fn resolve_node_placement(
    nodes: &[ClusterNodeSummary],
    explicit_target: Option<&str>,
    text_hint: &str,
) -> NodePlacementDecision {
    resolve_node_placement_detailed(nodes, explicit_target, text_hint, None, &[]).decision
}

/// Canonical disk-pressure check on a cluster node's live telemetry.
///
/// Returns `true` when the node has live disk telemetry showing tight available space
/// (`< 10.0 GiB` or `< 8.0%` free — or `< 15.0 GiB` for heavy builds), authorizing automatic
/// relocation of even a machine-locked project when a healthier online peer exists.
pub fn node_under_disk_pressure(node: &ClusterNodeSummary, workload: WorkloadSizeClass) -> bool {
    let gib = node.telemetry.disk_available_gib_exact();
    let pct = node.telemetry.disk_available_percent_exact();
    match workload {
        WorkloadSizeClass::HeavyBuild => {
            gib.is_some_and(|g| g < 15.0) || pct.is_some_and(|p| p < 8.0)
        }
        WorkloadSizeClass::Standard | WorkloadSizeClass::Lightweight => {
            gib.is_some_and(|g| g < 10.0) || pct.is_some_and(|p| p < 8.0)
        }
    }
}

/// True when `candidate` is an online non-sandbox peer with materially healthier disk headroom
/// suitable to accept an automatic disk-pressure move (`>= 20.0 GiB`, `>= 15.0%` free, and at
/// least `10.0 GiB` more free space than `current_host`).
pub fn node_is_healthy_disk_migration_target(
    candidate: &ClusterNodeSummary,
    current_host: &ClusterNodeSummary,
) -> bool {
    if !candidate.online || candidate.is_sandbox() {
        return false;
    }
    let cand_gib = candidate.telemetry.disk_available_gib_exact();
    let cand_pct = candidate.telemetry.disk_available_percent_exact();
    let cur_gib = current_host.telemetry.disk_available_gib_exact().unwrap_or(0.0);
    cand_gib.is_some_and(|g| g >= 20.0 && g >= cur_gib + 10.0)
        && cand_pct.is_some_and(|p| p >= 15.0)
}

/// Canonical unified placement scorer returning BOTH the authoritative [`NodePlacementDecision`]
/// and full per-node scores & human-readable rationale (AA-010 / AA-011 / AA-014).
pub fn resolve_node_placement_detailed(
    nodes: &[ClusterNodeSummary],
    explicit_target: Option<&str>,
    text_hint: &str,
    project_id: Option<&str>,
    extra_required_capabilities: &[String],
) -> DetailedNodePlacement {
    let workload_size = classify_workload_size(text_hint);
    let mut required: Vec<String> = infer_required_capabilities(text_hint)
        .into_iter()
        .map(str::to_string)
        .collect();
    for extra in extra_required_capabilities {
        let norm = extra.trim().to_ascii_lowercase();
        if !norm.is_empty() && !required.iter().any(|r| r.eq_ignore_ascii_case(&norm)) {
            required.push(norm);
        }
    }
    // AA-014: Infer Python requirement when the prompt explicitly calls for Python AND at least
    // one online node advertises `python` (avoids breaking minimal synthetic test fixtures while
    // routing real Python workloads away from hosts like Arch that lack Python).
    let lower_hint = text_hint.to_ascii_lowercase();
    let mentions_python = contains_any_token(
        &lower_hint,
        &[
            "python script",
            "python app",
            "python3",
            "pytest",
            "pyproject.toml",
            "fastapi",
            "django",
            "flask",
            "poetry",
            "virtualenv",
        ],
    );
    let online_nodes: Vec<&ClusterNodeSummary> = nodes.iter().filter(|n| n.online).collect();
    // Sandbox nodes are strictly explicit-only and NEVER enter automatic placement pools.
    let auto_online_nodes: Vec<&ClusterNodeSummary> = online_nodes
        .iter()
        .copied()
        .filter(|n| !n.is_sandbox())
        .collect();
    if mentions_python
        && auto_online_nodes.iter().any(|n| n.has_capability("python"))
        && !required.iter().any(|r| r.eq_ignore_ascii_case("python"))
    {
        required.push("python".to_string());
    }

    let available_summary: Vec<String> = online_nodes
        .iter()
        .map(|n| {
            let env = if !n.environment.is_empty() {
                n.environment.as_str()
            } else if !n.os.is_empty() {
                n.os.as_str()
            } else {
                "unknown"
            };
            let sb = if n.is_sandbox() { ", sandbox:explicit-only" } else { "" };
            if let Some(gib) = n.telemetry.disk_available_gib() {
                format!("{} ({env}{sb}, {gib:.1} GiB avail)", n.label)
            } else {
                format!("{} ({env}{sb})", n.label)
            }
        })
        .collect();

    let required_refs: Vec<&str> = required.iter().map(String::as_str).collect();
    let requested_harnesses = infer_requested_harnesses(text_hint);
    let has_any_disk_telemetry = auto_online_nodes
        .iter()
        .any(|n| n.telemetry.disk_available_mib.is_some());
    let has_any_ready_harness_telemetry = auto_online_nodes
        .iter()
        .any(|n| !n.telemetry.ready_harnesses.is_empty());
    let has_healthy_disk_alternative = auto_online_nodes.iter().any(|n| {
        let caps_ok = required_refs.is_empty() || n.satisfies_all(&required_refs);
        let gib = n.telemetry.disk_available_gib_exact().unwrap_or(100.0);
        let pct = n.telemetry.disk_available_percent_exact().unwrap_or(50.0);
        caps_ok && gib >= 10.0 && pct >= 8.0
    });
    let any_eligible_has_all_requested_harnesses = !requested_harnesses.is_empty()
        && auto_online_nodes.iter().any(|n| {
            let caps_ok = required_refs.is_empty() || n.satisfies_all(&required_refs);
            caps_ok
                && requested_harnesses
                    .iter()
                    .all(|h| n.telemetry.has_ready_harness(h))
        });
    let any_eligible_has_default_pi_ready = requested_harnesses.is_empty()
        && has_any_ready_harness_telemetry
        && auto_online_nodes.iter().any(|n| {
            let caps_ok = required_refs.is_empty() || n.satisfies_all(&required_refs);
            caps_ok && n.telemetry.has_ready_harness("pi")
        });

    // Score every node uniformly for both decision making AND transparent audit explanations.
    let mut candidates = Vec::with_capacity(nodes.len());
    for node in nodes {
        let caps_ok = required_refs.is_empty()
            || node.satisfies_all(&required_refs)
            || (required_refs.contains(&"macos")
                && required_refs.len() <= 2
                && node.has_capability("macos"));
        let disk_gib = node.telemetry.disk_available_gib_exact();
        let disk_pct = node.telemetry.disk_available_percent_exact();
        let cpu = node.telemetry.cpu_used_percent();
        let mem = node.telemetry.mem_used_percent();
        let has_repo = project_id.is_some_and(|pid| node.telemetry.has_existing_repo(pid));
        let has_cache = project_id.is_some_and(|pid| node.telemetry.has_warm_cache(pid));

        let critically_low_disk = disk_gib.is_some_and(|g| g < 2.0)
            || disk_pct.is_some_and(|p| p < 2.0);
        let low_disk_for_heavy = workload_size == WorkloadSizeClass::HeavyBuild
            && (disk_gib.is_some_and(|g| g < 10.0) || disk_pct.is_some_and(|p| p < 6.0));

        let is_sandbox = node.is_sandbox();
        let mut eligible = node.online && caps_ok && !is_sandbox;
        let mut rejection_reason = if !node.online {
            Some("Machine is offline".to_string())
        } else if is_sandbox {
            Some("Sandbox node — explicit targeting only (excluded from automatic placement)".to_string())
        } else if !caps_ok {
            Some(format!(
                "Missing required capabilities/toolchains [{}]",
                required.join(", ")
            ))
        } else {
            None
        };

        if eligible && critically_low_disk && has_healthy_disk_alternative {
            eligible = false;
            rejection_reason = Some(format!(
                "Critically low available disk ({:.1} GiB, {:.1}% free)",
                disk_gib.unwrap_or(0.0),
                disk_pct.unwrap_or(0.0)
            ));
        }

        let mut score = 100i32;
        let mut notes = Vec::new();

        // 1. Disk headroom scoring (AA-010 + AA-009 canonical available space)
        if let Some(gib) = disk_gib {
            let pct_val = disk_pct.unwrap_or(50.0);
            match workload_size {
                WorkloadSizeClass::HeavyBuild => {
                    if gib >= 200.0 && pct_val >= 20.0 {
                        score += 36;
                        notes.push(format!("high disk capacity ({gib:.1} GiB / {pct_val:.1}% avail)"));
                    } else if gib >= 50.0 && pct_val >= 15.0 {
                        score += 24;
                        notes.push(format!("ample disk capacity ({gib:.1} GiB / {pct_val:.1}% avail)"));
                    } else if gib >= 20.0 && pct_val >= 10.0 {
                        score += 10;
                        notes.push(format!("healthy disk ({gib:.1} GiB / {pct_val:.1}% avail)"));
                    } else if low_disk_for_heavy {
                        score -= 75;
                        notes.push(format!("low disk for heavy build ({gib:.1} GiB / {pct_val:.1}% avail)"));
                    } else {
                        score -= 25;
                        notes.push(format!("tight disk ({gib:.1} GiB / {pct_val:.1}% avail)"));
                    }
                }
                WorkloadSizeClass::Standard => {
                    if gib >= 100.0 && pct_val >= 15.0 {
                        score += 22;
                        notes.push(format!("high disk headroom ({gib:.1} GiB / {pct_val:.1}% avail)"));
                    } else if gib >= 25.0 && pct_val >= 10.0 {
                        score += 12;
                        notes.push(format!("healthy disk ({gib:.1} GiB / {pct_val:.1}% avail)"));
                    } else if gib < 8.0 || pct_val < 5.0 {
                        score -= 60;
                        notes.push(format!("low disk ({gib:.1} GiB / {pct_val:.1}% avail)"));
                    }
                }
                WorkloadSizeClass::Lightweight => {
                    if gib < 3.0 || pct_val < 3.0 {
                        score -= 55;
                        notes.push(format!("critically low disk ({gib:.1} GiB / {pct_val:.1}% avail)"));
                    } else if gib < 8.0 || pct_val < 6.0 {
                        score -= 12;
                        notes.push(format!("limited disk ({gib:.1} GiB / {pct_val:.1}% avail)"));
                    } else if gib >= 50.0 {
                        score += 6;
                        notes.push(format!("ample disk ({gib:.1} GiB / {pct_val:.1}% avail)"));
                    }
                }
            }
        }

        // 2. Existing repo & warm build cache affinity (AA-010) — only rewarded when disk is safe
        let disk_safe_for_affinity = !low_disk_for_heavy
            && disk_gib.is_none_or(|g| g >= 8.0)
            && disk_pct.is_none_or(|p| p >= 5.0);
        if has_repo && disk_safe_for_affinity {
            score += 18;
            notes.push("existing repo/replica on node (+18)".to_string());
        }
        if has_cache && disk_safe_for_affinity {
            score += 12;
            notes.push("warm build cache on node (+12)".to_string());
        }

        // 3. Combined physical-host builder & CPU/RAM load pressure (AA-010 + AA-011)
        if let Some(c) = cpu {
            score -= (c * 0.35) as i32;
        }
        if let Some(m) = mem {
            score -= (m * 0.30) as i32;
        }
        let builders_known = node.telemetry.active_builders_known.unwrap_or(true);
        let own_builders = if builders_known {
            node.telemetry.active_builders
        } else {
            0
        };
        let combined_builders = if builders_known {
            node.telemetry
                .combined_host_active_builders
                .max(own_builders)
        } else {
            node.telemetry.combined_host_active_builders
        };
        let sibling_builders = combined_builders.saturating_sub(own_builders);
        if !builders_known {
            notes.push("active builder telemetry unavailable".to_string());
        } else {
            score -= (own_builders as i32) * 14;
            if own_builders > 0 {
                notes.push(format!("{own_builders} active builder(s) on node"));
            }
        }
        if sibling_builders > 0 {
            score -= (sibling_builders as i32) * 7;
            notes.push(format!(
                "shared physical-host load ({combined_builders} combined active builders)"
            ));
        }

        // 4. Local harness installation & auth readiness scoring (prevents routing new projects to
        //    nodes with unauthenticated/missing harnesses when a ready peer is available)
        if has_any_ready_harness_telemetry {
            if node.telemetry.ready_harnesses.is_empty() {
                score -= 45;
                notes.push("no locally ready/authenticated harnesses (-45)".to_string());
            } else {
                let core_ready_count = ["agy", "claude", "codex", "pi"]
                    .iter()
                    .filter(|h| node.telemetry.has_ready_harness(h))
                    .count();
                if core_ready_count > 0 {
                    score += (core_ready_count as i32) * 3;
                    notes.push(format!(
                        "{core_ready_count}/4 core harnesses ready [{}]",
                        node.telemetry.ready_harnesses.join(", ")
                    ));
                }
                if !requested_harnesses.is_empty() {
                    let missing: Vec<&str> = requested_harnesses
                        .iter()
                        .copied()
                        .filter(|h| !node.telemetry.has_ready_harness(h))
                        .collect();
                    if missing.is_empty() {
                        score += 24;
                        notes.push(format!(
                            "requested harness(es) ready [{}]",
                            requested_harnesses.join(", ")
                        ));
                    } else if any_eligible_has_all_requested_harnesses {
                        score -= 36;
                        notes.push(format!(
                            "missing ready harness(es) [{}]",
                            missing.join(", ")
                        ));
                    }
                } else if any_eligible_has_default_pi_ready {
                    if node.telemetry.has_ready_harness("pi") {
                        score += 8;
                        notes.push("default harness ready (pi)".to_string());
                    } else {
                        score -= 8;
                        notes.push("default harness `pi` not ready".to_string());
                    }
                }
            }
        }

        // Gentle tie-breaker for local leader ONLY when disk telemetry is absent or disk is healthy
        if node.is_local
            && (!has_any_disk_telemetry
                || (disk_gib.is_none_or(|g| g >= 20.0)
                    && disk_pct.is_none_or(|p| p >= 12.0)
                    && workload_size == WorkloadSizeClass::Lightweight))
        {
            score += 2;
        }

        if !eligible {
            score = -100;
        }

        candidates.push(ScoredNodeCandidate {
            node: node.clone(),
            eligible,
            score,
            has_existing_repo: has_repo,
            has_warm_build_cache: has_cache,
            rejection_reason,
            notes,
        });
    }

    // 1. Honor explicit operator placement strictly (AA-010 #5) — including rejecting unknown pins!
    if let Some(raw_target) = explicit_target.map(str::trim).filter(|s| !s.is_empty())
        && !raw_target.eq_ignore_ascii_case("auto")
    {
        if let Some(matched) = online_nodes.iter().find(|n| n.matches_target(raw_target)) {
            let mut warnings = Vec::new();
            if !required_refs.is_empty() && !matched.satisfies_all(&required_refs) {
                warnings.push(format!(
                    "Target node `{}` ({}) does not advertise required capabilities [{}].",
                    matched.label,
                    if matched.environment.is_empty() {
                        &matched.os
                    } else {
                        &matched.environment
                    },
                    required.join(", ")
                ));
            }
            if let Some(gib) = matched.telemetry.disk_available_gib()
                && (gib < 5.0 || matched.telemetry.disk_available_percent().is_some_and(|p| p < 5.0))
            {
                warnings.push(format!(
                    "Target node `{}` has low available disk ({gib:.1} GiB / {:.1}% free).",
                    matched.label,
                    matched.telemetry.disk_available_percent().unwrap_or(0.0)
                ));
            }
            if has_any_ready_harness_telemetry {
                if matched.telemetry.ready_harnesses.is_empty() {
                    warnings.push(format!(
                        "Target node `{}` currently reports no locally authenticated/ready coding harnesses.",
                        matched.label
                    ));
                } else if !requested_harnesses.is_empty() {
                    let missing: Vec<&str> = requested_harnesses
                        .iter()
                        .copied()
                        .filter(|h| !matched.telemetry.has_ready_harness(h))
                        .collect();
                    if !missing.is_empty() {
                        warnings.push(format!(
                            "Target node `{}` does not report requested harness(es) [{}] as locally ready (ready: [{}]).",
                            matched.label,
                            missing.join(", "),
                            matched.telemetry.ready_harnesses.join(", ")
                        ));
                    }
                }
            }
            let warning = (!warnings.is_empty()).then(|| warnings.join(" "));
            let mut reasons = vec![format!(
                "Explicitly pinned by operator to `{}` ({}/{})",
                matched.label, matched.os, matched.environment
            )];
            if let Some(ref w) = warning {
                reasons.push(format!("Warning: {w}"));
            }
            return DetailedNodePlacement {
                decision: NodePlacementDecision::Explicit {
                    node: (*matched).clone(),
                    warning,
                },
                workload_size,
                strategy: "explicit".to_string(),
                reasons,
                candidates,
            };
        }
        if let Some(offline) = nodes.iter().find(|n| n.matches_target(raw_target)) {
            let reason = format!(
                "Requested node `{}` is currently offline or unreachable.",
                offline.label
            );
            return DetailedNodePlacement {
                decision: NodePlacementDecision::UnsatisfiedRequirement {
                    required_capabilities: vec![offline.label.clone()],
                    reason: reason.clone(),
                    available_nodes: available_summary,
                },
                workload_size,
                strategy: "unsatisfied".to_string(),
                reasons: vec![reason],
                candidates,
            };
        }
        let reason = format!(
            "Explicitly requested node `{raw_target}` was not found in cluster (online nodes: {}).",
            if available_summary.is_empty() {
                "none".to_string()
            } else {
                available_summary.join(", ")
            }
        );
        return DetailedNodePlacement {
            decision: NodePlacementDecision::UnsatisfiedRequirement {
                required_capabilities: vec![raw_target.to_string()],
                reason: reason.clone(),
                available_nodes: available_summary,
            },
            workload_size,
            strategy: "unsatisfied".to_string(),
            reasons: vec![reason],
            candidates,
        };
    }

    // 2. Pick highest-scoring eligible online node!
    let best_eligible = candidates
        .iter()
        .filter(|c| c.eligible)
        .max_by_key(|c| {
            let exact_caps = u8::from(required_refs.is_empty() || c.node.satisfies_all(&required_refs));
            let disk_mib = c.node.telemetry.disk_available_mib.unwrap_or(0);
            (c.score, exact_caps, disk_mib, u8::from(c.node.is_local))
        })
        .cloned();

    if !required.is_empty() {
        if let Some(best) = best_eligible {
            let mut reasons = vec![format!(
                "Auto-routed {} workload to `{}` (score {}) because it satisfies required capabilities [{}].",
                workload_size.as_str(),
                best.node.label,
                best.score,
                required.join(", ")
            )];
            if !best.notes.is_empty() {
                reasons.push(format!("Placement factors: {}", best.notes.join("; ")));
            }
            return DetailedNodePlacement {
                decision: NodePlacementDecision::AutoMatched {
                    node: best.node,
                    required_capabilities: required,
                    reason: reasons.join(" "),
                },
                workload_size,
                strategy: "capability_and_disk_match".to_string(),
                reasons,
                candidates,
            };
        }

        let reason = if required_refs.contains(&"macos") && required_refs.contains(&"ios") {
            "iOS / Xcode builds can only run on a macOS node, and no online macOS daemon is currently connected.".to_string()
        } else if required_refs.contains(&"macos") {
            "macOS-native builds require a macOS node, and no online macOS daemon is currently connected.".to_string()
        } else {
            format!(
                "No online node satisfies required capabilities/toolchains [{}].",
                required.join(", ")
            )
        };
        return DetailedNodePlacement {
            decision: NodePlacementDecision::UnsatisfiedRequirement {
                required_capabilities: required,
                reason: reason.clone(),
                available_nodes: available_summary,
            },
            workload_size,
            strategy: "unsatisfied".to_string(),
            reasons: vec![reason],
            candidates,
        };
    }

    if let Some(best) = best_eligible {
        let mut reasons = vec![format!(
            "Selected `{}` (score {}, workload={}) among {} online node(s).",
            best.node.label,
            best.score,
            workload_size.as_str(),
            online_nodes.len()
        )];
        if !best.notes.is_empty() {
            reasons.push(format!("Placement factors: {}", best.notes.join("; ")));
        }
        let strategy = if has_any_disk_telemetry {
            "disk_and_capacity_balanced".to_string()
        } else {
            "auto_default".to_string()
        };
        return DetailedNodePlacement {
            decision: NodePlacementDecision::AutoDefault { node: best.node },
            workload_size,
            strategy,
            reasons,
            candidates,
        };
    }

    let reason = "No online cluster nodes are currently registered.".to_string();
    DetailedNodePlacement {
        decision: NodePlacementDecision::UnsatisfiedRequirement {
            required_capabilities: Vec::new(),
            reason: reason.clone(),
            available_nodes: Vec::new(),
        },
        workload_size,
        strategy: "unsatisfied".to_string(),
        reasons: vec![reason],
        candidates,
    }
}

/// Infer explicitly mentioned coding harnesses from a natural-language placement hint.
///
/// Uses strict token/phrase matching to avoid false positives on unrelated English words.
pub fn infer_requested_harnesses(text_hint: &str) -> Vec<&'static str> {
    let lower = text_hint.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .filter(|t| !t.is_empty())
        .collect();
    let has_token = |needle: &str| tokens.iter().any(|t| *t == needle);
    let mut out = Vec::new();
    if has_token("codex")
        || has_token("astra")
        || lower.contains("gpt-6.3-astra")
        || lower.contains("gpt-5.3-codex")
        || lower.contains("gpt-5.4")
    {
        out.push("codex");
    }
    if has_token("agy")
        || has_token("antigravity")
        || lower.contains("gemini-4-neon")
        || lower.contains("neon-xhigh")
        || lower.contains("neon driver")
    {
        out.push("agy");
    }
    if has_token("claude")
        || has_token("claude-code")
        || has_token("opus")
        || has_token("sonnet")
        || has_token("haiku")
    {
        out.push("claude");
    }
    if contains_any_token(
        &lower,
        &[
            "use pi",
            "with pi",
            "via pi",
            "on pi",
            "pi harness",
            "pi builder",
            "pi agent",
        ],
    ) {
        out.push("pi");
    }
    out
}

/// Globally accessible snapshot of ALL tracked projects ordered most-recently-active first,
/// optionally enriched with live connected cluster nodes & their platform capabilities.
///
/// Fed directly into the Cutter/Categorizer, `?` Deep Lookback, General `Q`, System Ops, and status views.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalProjectContext {
    pub projects: Vec<ProjectSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<ClusterNodeSummary>,
    /// Compact read-only summary of live subscription quota pools across the cluster (e.g.
    /// Antigravity Gemini, Antigravity Claude & GPT, Google AI Ultra External Harnesses,
    /// OpenAI Codex, Anthropic Claude) so PMs and cluster agents can distribute work/research
    /// intelligently across separate quota pools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_summary: Option<String>,
}

impl GlobalProjectContext {
    pub fn find_by_label(&self, label: &str) -> Option<&ProjectSnapshot> {
        self.projects.iter().find(|s| s.project.matches_label(label))
    }

    pub fn with_nodes(mut self, nodes: Vec<ClusterNodeSummary>) -> Self {
        self.nodes = nodes;
        self
    }

    pub fn render_for_prompt(&self) -> String {
        let mut out = if self.projects.is_empty() {
            "(no tracked projects yet)\n".to_string()
        } else {
            let mut s = String::new();
            for snap in &self.projects {
                s.push_str(&snap.render_compact());
            }
            s
        };

        if !self.nodes.is_empty() {
            out.push_str("\n### Connected Cluster Nodes & Capabilities\n");
            for node in &self.nodes {
                out.push_str(&node.render_compact());
            }
        }
        if let Some(ref qs) = self.quota_summary
            && !qs.trim().is_empty()
        {
            out.push_str("\n### Subscription Quota Pools\n");
            out.push_str(qs.trim());
            out.push('\n');
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_nodes(include_mac: bool) -> Vec<ClusterNodeSummary> {
        let mut nodes = vec![
            ClusterNodeSummary {
                node_id: "node-wsl".into(),
                label: "ubuntu-wsl".into(),
                role: "leader".into(),
                online: true,
                is_local: true,
                os: "linux".into(),
                environment: "wsl".into(),
                arch: "x86_64".into(),
                capabilities: vec!["linux".into(), "wsl".into(), "rust".into(), "node".into()],
                harnesses: vec!["pi".into(), "codex".into(), "claude".into(), "agy".into()],
                advertise_addr: Some("http://100.78.1.1:4180".into()),
                sandbox: false,
                sandbox_root: None,
                telemetry: NodePlacementTelemetry::default(),
            },
            ClusterNodeSummary {
                node_id: "node-arch".into(),
                label: "archlinux".into(),
                role: "follower".into(),
                online: true,
                is_local: false,
                os: "linux".into(),
                environment: "archlinux".into(),
                arch: "x86_64".into(),
                capabilities: vec![
                    "linux".into(),
                    "archlinux".into(),
                    "rust".into(),
                    "docker".into(),
                ],
                harnesses: vec!["pi".into(), "codex".into()],
                advertise_addr: Some("http://100.78.1.2:4180".into()),
                sandbox: false,
                sandbox_root: None,
                telemetry: NodePlacementTelemetry::default(),
            },
        ];
        if include_mac {
            nodes.push(ClusterNodeSummary {
                node_id: "node-mac".into(),
                label: "mac-studio".into(),
                role: "follower".into(),
                online: true,
                is_local: false,
                os: "macos".into(),
                environment: "macos".into(),
                arch: "aarch64".into(),
                capabilities: vec![
                    "macos".into(),
                    "ios".into(),
                    "xcode".into(),
                    "swift".into(),
                ],
                harnesses: vec!["codex".into(), "claude".into()],
                advertise_addr: Some("http://100.78.1.3:4180".into()),
                sandbox: false,
                sandbox_root: None,
                telemetry: NodePlacementTelemetry::default(),
            });
        }
        nodes
    }

    #[test]
    fn ios_build_auto_matches_online_mac_node_smoothly() {
        let nodes = sample_nodes(true);
        let decision = resolve_node_placement(
            &nodes,
            None,
            "Build the SwiftUI iOS app and run TestFlight lane",
        );
        match decision {
            NodePlacementDecision::AutoMatched {
                node,
                required_capabilities,
                ..
            } => {
                assert_eq!(node.label, "mac-studio");
                assert!(required_capabilities.contains(&"macos".to_string()));
                assert!(required_capabilities.contains(&"ios".to_string()));
            }
            other => panic!("expected AutoMatched to mac-studio, got {other:?}"),
        }
    }

    #[test]
    fn ios_build_without_mac_reports_unsatisfied_instead_of_linux() {
        let nodes = sample_nodes(false);
        let decision = resolve_node_placement(&nodes, None, "Compile the iOS Xcode project");
        match decision {
            NodePlacementDecision::UnsatisfiedRequirement {
                required_capabilities,
                reason,
                available_nodes,
            } => {
                assert!(required_capabilities.contains(&"macos".to_string()));
                assert!(reason.to_ascii_lowercase().contains("macos"));
                assert_eq!(available_nodes.len(), 2);
            }
            other => panic!("expected UnsatisfiedRequirement, got {other:?}"),
        }
    }

    #[test]
    fn explicit_archlinux_target_is_honored_and_warns_on_ios_mismatch() {
        let nodes = sample_nodes(true);
        let ok = resolve_node_placement(&nodes, Some("archlinux"), "create a rust cli");
        match ok {
            NodePlacementDecision::Explicit { node, warning } => {
                assert_eq!(node.label, "archlinux");
                assert!(warning.is_none());
            }
            other => panic!("expected Explicit archlinux, got {other:?}"),
        }

        let warned = resolve_node_placement(&nodes, Some("archlinux"), "build the iOS xcframework");
        match warned {
            NodePlacementDecision::Explicit { node, warning } => {
                assert_eq!(node.label, "archlinux");
                assert!(warning.is_some());
            }
            other => panic!("expected Explicit with warning, got {other:?}"),
        }
    }

    #[test]
    fn general_tasks_default_smoothly_without_machine_friction() {
        let nodes = sample_nodes(false);
        let decision = resolve_node_placement(
            &nodes,
            None,
            "Fix the parser in my Rust crate and pair my iOS phone later",
        );
        match decision {
            NodePlacementDecision::AutoDefault { node } => {
                assert_eq!(node.label, "ubuntu-wsl");
            }
            other => panic!("expected AutoDefault, got {other:?}"),
        }
    }

    #[test]
    fn aa010_disk_aware_placement_prefers_high_capacity_arch_for_heavy_builds_and_respects_explicit_and_cache() {
        let mut nodes = sample_nodes(false);
        // Simulate real review scenario: Ubuntu WSL has 5.7 GiB (0.6% free), Arch has 950 GiB (94.3% free)
        nodes[0].capabilities.push("python".into());
        nodes[0].telemetry = NodePlacementTelemetry {
            physical_host_id: Some("wsl2-shared".into()),
            disk_available_mib: Some(5836), // ~5.7 GiB
            disk_total_mib: Some(1_024_000),
            disk_available_tenths_pct: Some(6), // 0.6%
            disk_available_bytes: None,
            disk_total_bytes: None,
            cpu_used_tenths_pct: Some(150),
            mem_used_tenths_pct: Some(300),
            active_builders: 0,
            active_builders_known: Some(true),
            combined_host_active_builders: 0,
            existing_repo_projects: vec!["forgeplan".into()],
            warm_cache_projects: vec!["forgeplan".into()],
            ready_harnesses: Vec::new(),
        };
        nodes[1].telemetry = NodePlacementTelemetry {
            physical_host_id: Some("wsl2-shared".into()),
            disk_available_mib: Some(972_800), // ~950 GiB
            disk_total_mib: Some(1_024_000),
            disk_available_tenths_pct: Some(943), // 94.3%
            disk_available_bytes: None,
            disk_total_bytes: None,
            cpu_used_tenths_pct: Some(150),
            mem_used_tenths_pct: Some(300),
            active_builders: 0,
            active_builders_known: Some(true),
            combined_host_active_builders: 0,
            existing_repo_projects: vec![],
            warm_cache_projects: vec![],
            ready_harnesses: Vec::new(),
        };

        // 1. Heavy Rust build MUST auto-place on Arch (950 GiB) over local Ubuntu (5.7 GiB / 0.6%)!
        let heavy = resolve_node_placement_detailed(
            &nodes,
            None,
            "Build the Forgeplan Rust workspace application and run cargo test",
            Some("forgeplan"),
            &[],
        );
        assert_eq!(heavy.workload_size, WorkloadSizeClass::HeavyBuild);
        match heavy.decision {
            NodePlacementDecision::AutoDefault { ref node } => {
                assert_eq!(node.label, "archlinux");
            }
            other => panic!("expected AutoDefault archlinux, got {other:?}"),
        }
        assert!(heavy.reasons.iter().any(|r| r.contains("950") || r.contains("disk")));

        // 2. Explicit operator placement to ubuntu-wsl MUST still be respected with low-disk warning!
        let explicit = resolve_node_placement_detailed(
            &nodes,
            Some("ubuntu-wsl"),
            "Build Forgeplan Rust app",
            Some("forgeplan"),
            &[],
        );
        match explicit.decision {
            NodePlacementDecision::Explicit { node, warning } => {
                assert_eq!(node.label, "ubuntu-wsl");
                assert!(warning.as_deref().unwrap_or("").contains("low available disk"));
            }
            other => panic!("expected Explicit ubuntu-wsl, got {other:?}"),
        }

        // 3. Unknown explicit host MUST be rejected instead of silently falling back to AutoDefault!
        let unknown = resolve_node_placement(&nodes, Some("nonexistent-box"), "build app");
        assert!(matches!(unknown, NodePlacementDecision::UnsatisfiedRequirement { .. }));

        // 4. Warm repo + build cache affinity wins when BOTH nodes have healthy disk headroom!
        nodes[0].telemetry.disk_available_mib = Some(120 * 1024); // 120 GiB
        nodes[0].telemetry.disk_available_tenths_pct = Some(400); // 40%
        let warm = resolve_node_placement_detailed(
            &nodes,
            None,
            "Implement new feature in forgeplan",
            Some("forgeplan"),
            &[],
        );
        match warm.decision {
            NodePlacementDecision::AutoDefault { ref node } => {
                assert_eq!(node.label, "ubuntu-wsl");
            }
            other => panic!("expected warm repo+cache affinity on ubuntu-wsl, got {other:?}"),
        }

        // 5. Python workload routes to Ubuntu (which has python) instead of Arch (which lacks python)!
        let py = resolve_node_placement_detailed(
            &nodes,
            None,
            "Create a Python app with pytest and pyproject.toml",
            None,
            &[],
        );
        match py.decision {
            NodePlacementDecision::AutoMatched { ref node, .. } => {
                assert_eq!(node.label, "ubuntu-wsl");
            }
            other => panic!("expected Python task to auto-match ubuntu-wsl, got {other:?}"),
        }
    }

    #[test]
    fn placement_prefers_node_with_ready_authenticated_harnesses_over_larger_disk_unready_peer() {
        let mut nodes = sample_nodes(false);
        // Simulate exact world-economy incident:
        // - archlinux is Raft leader with 947.5 GiB free, but lacks `pi` and `claude` auth
        // - ubuntu-wsl has 253.6 GiB free (still >= 200 GiB / 20%), and all 4 harnesses ready
        nodes[0].is_local = false;
        nodes[0].role = "follower".into();
        nodes[0].telemetry = NodePlacementTelemetry {
            physical_host_id: Some("wsl2-shared".into()),
            disk_available_mib: Some(253 * 1024),
            disk_total_mib: Some(1_007 * 1024),
            disk_available_tenths_pct: Some(252),
            ready_harnesses: vec![
                "agy".into(),
                "claude".into(),
                "codex".into(),
                "master".into(),
                "pi".into(),
            ],
            ..Default::default()
        };

        nodes[1].is_local = true;
        nodes[1].role = "leader".into();
        nodes[1].telemetry = NodePlacementTelemetry {
            physical_host_id: Some("wsl2-shared".into()),
            disk_available_mib: Some(947 * 1024),
            disk_total_mib: Some(1_007 * 1024),
            disk_available_tenths_pct: Some(941),
            ready_harnesses: vec!["agy".into(), "codex".into(), "master".into()],
            ..Default::default()
        };

        // 1. Default new app placement must pick ubuntu-wsl (all harnesses + default `pi` ready)
        //    instead of archlinux (even though archlinux is local leader with more free disk).
        let default_pick = resolve_node_placement_detailed(
            &nodes,
            None,
            "Build a new app world-economy with an interactive 3D globe",
            Some("world-economy"),
            &[],
        );
        match default_pick.decision {
            NodePlacementDecision::AutoDefault { ref node } => {
                assert_eq!(node.label, "ubuntu-wsl");
            }
            other => panic!("expected AutoDefault ubuntu-wsl, got {other:?}"),
        }

        // 2. Requesting Claude must strongly route to ubuntu-wsl (archlinux lacks claude).
        let claude_pick = resolve_node_placement_detailed(
            &nodes,
            None,
            "Build a new service using claude opus",
            None,
            &[],
        );
        match claude_pick.decision {
            NodePlacementDecision::AutoDefault { ref node } => {
                assert_eq!(node.label, "ubuntu-wsl");
            }
            other => panic!("expected AutoDefault ubuntu-wsl for claude, got {other:?}"),
        }

        // 3. Explicit pin to archlinux with claude STILL honors archlinux AND emits a readiness warning.
        let explicit_arch = resolve_node_placement_detailed(
            &nodes,
            Some("archlinux"),
            "Run claude on archlinux",
            None,
            &[],
        );
        match explicit_arch.decision {
            NodePlacementDecision::Explicit { node, warning } => {
                assert_eq!(node.label, "archlinux");
                assert!(
                    warning.as_deref().unwrap_or("").contains("claude"),
                    "expected missing-ready-harness warning, got {warning:?}"
                );
            }
            other => panic!("expected Explicit archlinux, got {other:?}"),
        }

        // 4. When ubuntu-wsl is busy with 2 active builders and the user requests codex (which IS
        //    ready on archlinux), load-balancing still cleanly places on archlinux!
        nodes[0].telemetry.active_builders = 2;
        nodes[0].telemetry.combined_host_active_builders = 2;
        nodes[1].telemetry.active_builders = 0;
        nodes[1].telemetry.combined_host_active_builders = 2;
        let balanced_codex = resolve_node_placement_detailed(
            &nodes,
            None,
            "Use codex to build a heavy Rust workspace",
            None,
            &[],
        );
        match balanced_codex.decision {
            NodePlacementDecision::AutoDefault { ref node } => {
                assert_eq!(node.label, "archlinux");
            }
            other => panic!("expected load-balanced codex on archlinux, got {other:?}"),
        }
    }

    #[test]
    fn sandbox_nodes_are_excluded_from_auto_placement_but_honor_explicit_targeting() {
        let mut nodes = sample_nodes(false);
        // Make regular nodes heavily loaded and lower disk, while sandbox has huge free disk,
        // 0 active builders, and exclusive GPU/CUDA capabilities.
        nodes[0].telemetry.disk_available_mib = Some(10_240);
        nodes[0].telemetry.active_builders = 2;
        nodes[1].telemetry.disk_available_mib = Some(20_480);
        nodes[1].telemetry.active_builders = 1;
        nodes.push(ClusterNodeSummary {
            node_id: "node-sandbox".into(),
            label: "lab-sandbox".into(),
            role: "sandbox".into(),
            online: true,
            is_local: false,
            os: "linux".into(),
            environment: "linux".into(),
            arch: "x86_64".into(),
            capabilities: vec![
                "linux".into(),
                "rust".into(),
                "gpu".into(),
                "cuda".into(),
                "sandbox".into(),
            ],
            harnesses: vec!["codex".into(), "claude".into(), "pi".into()],
            advertise_addr: Some("http://100.78.1.99:4180".into()),
            sandbox: true,
            sandbox_root: Some("/srv/anvil-sandbox".into()),
            telemetry: NodePlacementTelemetry {
                disk_available_mib: Some(2_000 * 1024),
                disk_total_mib: Some(2_048 * 1024),
                disk_available_tenths_pct: Some(976),
                active_builders: 0,
                ..NodePlacementTelemetry::default()
            },
        });

        // Compact summary clearly flags sandbox isolation.
        assert!(nodes[2].render_compact().contains("SANDBOX (explicit-only)"));

        // 1. Default auto-placement must NEVER pick lab-sandbox despite huge free disk & 0 load.
        let default_pick = resolve_node_placement_detailed(
            &nodes,
            None,
            "Build a new Rust CLI tool",
            Some("cli-tool"),
            &[],
        );
        match &default_pick.decision {
            NodePlacementDecision::AutoDefault { node } => {
                assert_ne!(node.node_id, "node-sandbox");
            }
            other => panic!("expected AutoDefault on a non-sandbox node, got {other:?}"),
        }
        let sbx_candidate = default_pick
            .candidates
            .iter()
            .find(|c| c.node.node_id == "node-sandbox")
            .expect("sandbox candidate recorded");
        assert!(!sbx_candidate.eligible);
        assert!(
            sbx_candidate
                .rejection_reason
                .as_deref()
                .unwrap_or("")
                .contains("Sandbox"),
            "expected sandbox rejection reason, got {:?}",
            sbx_candidate.rejection_reason
        );

        // 2. Even if ONLY the sandbox has GPU/CUDA capability, automatic capability routing must
        //    NOT silently spill a GPU workload onto an isolated sandbox!
        let gpu_pick = resolve_node_placement_detailed(
            &nodes,
            None,
            "Run CUDA GPU training benchmark on NVIDIA tensor cores",
            Some("gpu-bench"),
            &[],
        );
        match &gpu_pick.decision {
            NodePlacementDecision::UnsatisfiedRequirement { .. } => {}
            other => panic!(
                "expected UnsatisfiedRequirement rather than auto-placing onto sandbox, got {other:?}"
            ),
        }

        // 3. Explicit targeting by label or node_id succeeds immediately.
        let explicit = resolve_node_placement_detailed(
            &nodes,
            Some("lab-sandbox"),
            "Run isolated chaos test in sandbox",
            Some("chaos-lab"),
            &[],
        );
        match explicit.decision {
            NodePlacementDecision::Explicit { node, .. } => {
                assert_eq!(node.node_id, "node-sandbox");
                assert!(node.is_sandbox());
            }
            other => panic!("expected Explicit placement on lab-sandbox, got {other:?}"),
        }
    }
}
