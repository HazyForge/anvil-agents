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
                s.push_str(&format!(
                    "  ACTIVE {}: \"{}\" (agent={})",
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
                    let agent_tag = if !w.agent_name.is_empty()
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

/// Globally accessible snapshot of ALL tracked projects ordered most-recently-active first.
///
/// Fed directly into the Cutter/Categorizer, `?` Deep Lookback, and status views.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalProjectContext {
    pub projects: Vec<ProjectSnapshot>,
}

impl GlobalProjectContext {
    pub fn find_by_label(&self, label: &str) -> Option<&ProjectSnapshot> {
        self.projects.iter().find(|s| s.project.matches_label(label))
    }

    pub fn render_for_prompt(&self) -> String {
        if self.projects.is_empty() {
            return "(no tracked projects yet)\n".to_string();
        }
        let mut out = String::new();
        for snap in &self.projects {
            out.push_str(&snap.render_compact());
        }
        out
    }
}
