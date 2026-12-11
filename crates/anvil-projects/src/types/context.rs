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
        s.push_str(&format!(
            "  WORKSPACE: git_repo={git_status} | builder={} ({}){paused} | stack_rev=r{}\n",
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

/// Compact summary of one cluster daemon node (local leader or connected peer) with its
/// OS/environment, capabilities (e.g. `macos`, `ios`, `xcode`, `linux`, `wsl`, `archlinux`, `gpu`),
/// and available coding harnesses.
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
}

impl ClusterNodeSummary {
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
        format!(
            "- `{}` (id=`{}` · {}{local_tag} · {status} · {plat}{caps}{harnesses})\n",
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

/// Resolve the ideal target node for a task given the live cluster nodes, an optional explicit
/// target host (`target_worker` chip or mention), and the natural-language task hint.
pub fn resolve_node_placement(
    nodes: &[ClusterNodeSummary],
    explicit_target: Option<&str>,
    text_hint: &str,
) -> NodePlacementDecision {
    let required = infer_required_capabilities(text_hint);
    let online_nodes: Vec<&ClusterNodeSummary> = nodes.iter().filter(|n| n.online).collect();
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
            format!("{} ({env})", n.label)
        })
        .collect();

    // 1. Honor explicit user target when provided (e.g. user pinned `archlinux` or wrote "on archlinux").
    if let Some(raw_target) = explicit_target.map(str::trim).filter(|s| !s.is_empty())
        && !raw_target.eq_ignore_ascii_case("auto")
    {
        if let Some(matched) = online_nodes.iter().find(|n| n.matches_target(raw_target)) {
            let warning = if !required.is_empty() && !matched.satisfies_all(&required) {
                Some(format!(
                    "Target node `{}` ({}) does not advertise required capabilities [{}].",
                    matched.label,
                    if matched.environment.is_empty() {
                        &matched.os
                    } else {
                        &matched.environment
                    },
                    required.join(", ")
                ))
            } else {
                None
            };
            return NodePlacementDecision::Explicit {
                node: (*matched).clone(),
                warning,
            };
        }
        // Check if it's a known but currently offline node
        if let Some(offline) = nodes.iter().find(|n| n.matches_target(raw_target)) {
            return NodePlacementDecision::UnsatisfiedRequirement {
                required_capabilities: vec![offline.label.clone()],
                reason: format!(
                    "Requested node `{}` is currently offline or unreachable.",
                    offline.label
                ),
                available_nodes: available_summary,
            };
        }
    }

    // 2. If hard capabilities are required (e.g. iOS -> macOS + ios/xcode), auto-select a matching online node!
    if !required.is_empty() {
        // Strict match: satisfies all inferred capabilities (e.g. macos + ios)
        if let Some(best) = online_nodes
            .iter()
            .find(|n| n.satisfies_all(&required))
            // Soft fallback: for ["macos", "ios"], accept any online macOS node if Xcode wasn't explicitly probed
            .or_else(|| {
                if required.contains(&"macos") {
                    online_nodes.iter().find(|n| n.has_capability("macos"))
                } else {
                    None
                }
            })
        {
            return NodePlacementDecision::AutoMatched {
                node: (*best).clone(),
                required_capabilities: required.iter().map(|s| (*s).to_string()).collect(),
                reason: format!(
                    "Auto-routed to `{}` because this task requires [{}].",
                    best.label,
                    required.join(", ")
                ),
            };
        }

        let req_list: Vec<String> = required.iter().map(|s| (*s).to_string()).collect();
        let reason = if required.contains(&"macos") && required.contains(&"ios") {
            "iOS / Xcode builds can only run on a macOS node, and no online macOS daemon is currently connected.".to_string()
        } else if required.contains(&"macos") {
            "macOS-native builds require a macOS node, and no online macOS daemon is currently connected.".to_string()
        } else {
            format!(
                "No online node advertises the required capabilities [{}].",
                req_list.join(", ")
            )
        };
        return NodePlacementDecision::UnsatisfiedRequirement {
            required_capabilities: req_list,
            reason,
            available_nodes: available_summary,
        };
    }

    // 3. Smooth zero-friction Auto default: prefer local leader, else first online node.
    if let Some(default_node) = online_nodes
        .iter()
        .find(|n| n.is_local)
        .or_else(|| online_nodes.first())
    {
        return NodePlacementDecision::AutoDefault {
            node: (*default_node).clone(),
        };
    }

    NodePlacementDecision::UnsatisfiedRequirement {
        required_capabilities: Vec::new(),
        reason: "No online cluster nodes are currently registered.".to_string(),
        available_nodes: Vec::new(),
    }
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
}
