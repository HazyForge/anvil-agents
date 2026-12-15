//! Canonical per-project Auto-Dispatch Loop Guard shared by both the live
//! daemon runtime (`anvil-runtime`) and standalone/embedded bridge (`anvil-viz-server`).
//!
//! Stops genuine unattended runaway loops (repeated builder crashes, thrashing on
//! the exact same active work item(s), or unbounded single-wave self-spawning)
//! without falsely pausing unrelated work waves separated by idle stack drains,
//! externally-paced triggers (Goal Director, Scheduler, Timer, Human Trier,
//! Artifact Producer), or natural quiet gaps.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anvil_projects::{ProjectId, ProjectSignalSourceKind};

/// Tunable thresholds for [`AutoDispatchLoopGuard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopGuardConfig {
    /// Max consecutive `builder_error:*` checkpoints allowed before pausing (`> max` trips).
    pub max_builder_errors: u32,
    /// Max consecutive `agent_settled` turns on the *exact same* active work item set
    /// without operator input before pausing (`> max` trips).
    pub max_same_work_turns: u32,
    /// Max consecutive `agent_settled` turns across *advancing* work items within one
    /// continuous autonomous wave without operator input (`> max` trips).
    pub max_wave_settled_turns: u32,
    /// Quiet period between settled turns after which a project's wave counter decays back
    /// to zero (two waves separated by >= 15 minutes of inactivity are not a tight loop).
    pub idle_wave_reset: Duration,
}

impl Default for LoopGuardConfig {
    fn default() -> Self {
        Self {
            max_builder_errors: 3,
            max_same_work_turns: 4,
            max_wave_settled_turns: 8,
            idle_wave_reset: Duration::from_secs(15 * 60),
        }
    }
}

/// Specific reason the loop guard paused automated dispatch for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopGuardTrip {
    /// Builder runtime errored consecutively without an intervening settled turn or operator input.
    BuilderErrorLoop { count: u32, excerpt: String },
    /// Builder settled consecutively while the exact same active work item(s) remained open.
    SameWorkThrashing {
        count: u32,
        active_work_ids: Vec<String>,
    },
    /// Project exceeded the maximum autonomous builder turns in a single unbroken wave.
    WaveTurnLimit {
        count: u32,
        active_work_ids: Vec<String>,
    },
}

impl LoopGuardTrip {
    /// Human-readable blocker notification title.
    pub fn title(&self) -> &'static str {
        match self {
            Self::BuilderErrorLoop { .. } => "Builder Error Loop Guard",
            Self::SameWorkThrashing { .. } | Self::WaveTurnLimit { .. } => {
                "Auto-Dispatch Loop Guard"
            }
        }
    }

    /// Human-readable blocker notification body explaining *what* tripped the guard.
    pub fn message(&self, pid: &ProjectId) -> String {
        match self {
            Self::BuilderErrorLoop { count, excerpt } => format!(
                "Paused automated recovery on `{pid}` after {count} consecutive builder runtime errors without operator input.\n\nLatest error:\n{excerpt}"
            ),
            Self::SameWorkThrashing {
                count,
                active_work_ids,
            } => {
                let ids = active_work_ids.join(", ");
                format!(
                    "Paused automated dispatch on `{pid}` after {count} consecutive builder turns on the same active work item(s) ({ids}) without advancing or operator input (loop guard)."
                )
            }
            Self::WaveTurnLimit {
                count,
                active_work_ids,
            } => {
                let active_note = if active_work_ids.is_empty() {
                    String::new()
                } else {
                    format!(" (active: {})", active_work_ids.join(", "))
                };
                format!(
                    "Paused automated dispatch on `{pid}` after {count} consecutive autonomous builder turns in a single wave without operator input{active_note} (loop guard)."
                )
            }
        }
    }
}

/// Outcome of evaluating a trigger against [`AutoDispatchLoopGuard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopGuardDecision {
    Allow,
    Trip(LoopGuardTrip),
}

#[derive(Debug, Clone, Default)]
struct ProjectGuardState {
    builder_error_streak: u32,
    wave_settled_streak: u32,
    same_work_streak: u32,
    last_active_work_ids: Vec<String>,
    last_settled_at: Option<Instant>,
}

impl ProjectGuardState {
    fn reset_wave(&mut self) {
        self.wave_settled_streak = 0;
        self.same_work_streak = 0;
        self.last_active_work_ids.clear();
        self.last_settled_at = None;
    }
}

/// Returns `true` if a `ThreadCheckpoint` reason represents a settled builder turn.
pub fn is_agent_settled_reason(reason: &str) -> bool {
    reason == "agent_settled" || reason.starts_with("agent_settled:")
}

/// Returns `true` if an `InternalSignal` source kind represents an externally-paced wave
/// starter (as opposed to an internal self-retriggering listener/agent bounce).
pub fn is_external_wave_signal(source_kind: ProjectSignalSourceKind) -> bool {
    matches!(
        source_kind,
        ProjectSignalSourceKind::GoalDirector
            | ProjectSignalSourceKind::QuotaStrategist
            | ProjectSignalSourceKind::Scheduler
            | ProjectSignalSourceKind::Timer
            | ProjectSignalSourceKind::HumanTrier
            | ProjectSignalSourceKind::ArtifactProducer
    )
}

/// Stateful per-project auto-dispatch loop guard.
#[derive(Debug, Clone)]
pub struct AutoDispatchLoopGuard {
    config: LoopGuardConfig,
    projects: HashMap<ProjectId, ProjectGuardState>,
}

impl Default for AutoDispatchLoopGuard {
    fn default() -> Self {
        Self::new(LoopGuardConfig::default())
    }
}

impl AutoDispatchLoopGuard {
    pub fn new(config: LoopGuardConfig) -> Self {
        Self {
            config,
            projects: HashMap::new(),
        }
    }

    pub fn config(&self) -> LoopGuardConfig {
        self.config
    }

    /// Reset all loop-guard counters for `pid` on explicit operator input (`UserDirective`)
    /// or external stack edits (`OutsideStackChanged`).
    pub fn record_operator_reset(&mut self, pid: &ProjectId) {
        self.projects.remove(pid);
    }

    /// Observe an `InternalSignal` arriving at `pid`'s Docking Pad.
    ///
    /// When an externally-paced source (e.g. `GoalDirector`, `Scheduler`, `Timer`,
    /// `HumanTrier`, or `ArtifactProducer`) kicks off a **fresh wave** while the project's
    /// work stack has cleanly drained to idle (`stack_is_idle == true`), reset the wave
    /// counters so independent waves do not accumulate into a false loop trip.
    ///
    /// Internal self-retriggering sources (`Listener`, `Agent`, `SystemOps`) never reset the
    /// wave counter, ensuring `on_stack_drained` ping-pong loops are still caught.
    pub fn record_internal_signal(
        &mut self,
        pid: &ProjectId,
        source_kind: ProjectSignalSourceKind,
        stack_is_idle: bool,
    ) {
        if stack_is_idle
            && is_external_wave_signal(source_kind)
            && let Some(state) = self.projects.get_mut(pid)
        {
            state.reset_wave();
        }
    }

    /// Evaluate a `builder_error:*` checkpoint for `pid`.
    pub fn record_builder_error(
        &mut self,
        pid: &ProjectId,
        delta_text: &str,
    ) -> LoopGuardDecision {
        let state = self.projects.entry(pid.clone()).or_default();
        state.builder_error_streak += 1;
        if state.builder_error_streak > self.config.max_builder_errors {
            let count = state.builder_error_streak;
            state.builder_error_streak = 0;
            let excerpt: String = delta_text.trim().chars().take(280).collect();
            return LoopGuardDecision::Trip(LoopGuardTrip::BuilderErrorLoop { count, excerpt });
        }
        LoopGuardDecision::Allow
    }

    /// Evaluate a settled builder turn (`agent_settled` / `agent_settled:*`) for `pid`.
    ///
    /// `active_work_ids` should list the currently active work item IDs on `pid`'s stack
    /// (sorted/deduped internally).
    pub fn record_agent_settled(
        &mut self,
        pid: &ProjectId,
        active_work_ids: &[String],
        now: Instant,
    ) -> LoopGuardDecision {
        let state = self.projects.entry(pid.clone()).or_default();
        state.builder_error_streak = 0;

        if state
            .last_settled_at
            .is_some_and(|prev| now.saturating_duration_since(prev) >= self.config.idle_wave_reset)
        {
            state.reset_wave();
        }

        let mut normalized_ids: Vec<String> = active_work_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect();
        normalized_ids.sort();
        normalized_ids.dedup();

        state.wave_settled_streak += 1;
        if normalized_ids.is_empty() {
            state.same_work_streak = 0;
            state.last_active_work_ids.clear();
        } else if normalized_ids == state.last_active_work_ids {
            state.same_work_streak += 1;
        } else {
            state.same_work_streak = 1;
            state.last_active_work_ids = normalized_ids.clone();
        }
        state.last_settled_at = Some(now);

        if state.same_work_streak > self.config.max_same_work_turns {
            let count = state.same_work_streak;
            state.reset_wave();
            return LoopGuardDecision::Trip(LoopGuardTrip::SameWorkThrashing {
                count,
                active_work_ids: normalized_ids,
            });
        }

        if state.wave_settled_streak > self.config.max_wave_settled_turns {
            let count = state.wave_settled_streak;
            state.reset_wave();
            return LoopGuardDecision::Trip(LoopGuardTrip::WaveTurnLimit {
                count,
                active_work_ids: normalized_ids,
            });
        }

        LoopGuardDecision::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn separate_goal_director_waves_after_idle_drain_do_not_false_trip() {
        let mut guard = AutoDispatchLoopGuard::default();
        let pid = ProjectId::new("hazy-media-suite");
        let t0 = Instant::now();

        // Wave 1: Goal Director dispatches onto idle stack -> 3 advancing turns (wi-1, wi-2, wi-3)
        guard.record_internal_signal(&pid, ProjectSignalSourceKind::GoalDirector, true);
        assert_eq!(
            guard.record_agent_settled(&pid, &ids(&["wi-1"]), t0),
            LoopGuardDecision::Allow
        );
        assert_eq!(
            guard.record_agent_settled(&pid, &ids(&["wi-2"]), t0 + Duration::from_secs(180)),
            LoopGuardDecision::Allow
        );
        assert_eq!(
            guard.record_agent_settled(&pid, &ids(&["wi-3"]), t0 + Duration::from_secs(360)),
            LoopGuardDecision::Allow
        );

        // Wave 2: Even just 5 minutes later (under 15m idle timeout), stack drained to idle and
        // Goal Director starts a fresh wave -> wi-4, wi-5, wi-6 all succeed cleanly!
        guard.record_internal_signal(&pid, ProjectSignalSourceKind::GoalDirector, true);
        assert_eq!(
            guard.record_agent_settled(&pid, &ids(&["wi-4"]), t0 + Duration::from_secs(660)),
            LoopGuardDecision::Allow
        );
        assert_eq!(
            guard.record_agent_settled(&pid, &ids(&["wi-5"]), t0 + Duration::from_secs(840)),
            LoopGuardDecision::Allow
        );
        assert_eq!(
            guard.record_agent_settled(&pid, &ids(&["wi-6"]), t0 + Duration::from_secs(1020)),
            LoopGuardDecision::Allow
        );
    }

    #[test]
    fn idle_gap_decays_wave_counter_automatically() {
        let mut guard = AutoDispatchLoopGuard::default();
        let pid = ProjectId::new("hazy-media-suite");
        let t0 = Instant::now();

        // 7 turns in wave 1 (under cap of 8)
        for i in 1..=7 {
            let wid = format!("wi-{i}");
            assert_eq!(
                guard.record_agent_settled(&pid, &[wid], t0 + Duration::from_secs(i as u64 * 60)),
                LoopGuardDecision::Allow
            );
        }

        // 16 minutes of quiet -> wave resets automatically even without an external signal
        let t_later = t0 + Duration::from_secs(7 * 60 + 16 * 60);
        for i in 8..=13 {
            let wid = format!("wi-{i}");
            assert_eq!(
                guard.record_agent_settled(
                    &pid,
                    &[wid],
                    t_later + Duration::from_secs((i - 8) as u64 * 60),
                ),
                LoopGuardDecision::Allow
            );
        }
    }

    #[test]
    fn catches_same_work_item_thrashing_quickly() {
        let mut guard = AutoDispatchLoopGuard::default();
        let pid = ProjectId::new("hazy-media-suite");
        let t0 = Instant::now();

        for turn in 1..=4 {
            assert_eq!(
                guard.record_agent_settled(
                    &pid,
                    &ids(&["wi-5"]),
                    t0 + Duration::from_secs(turn * 30),
                ),
                LoopGuardDecision::Allow
            );
        }

        // 5th consecutive turn on the exact same active work item trips SameWorkThrashing
        let decision = guard.record_agent_settled(
            &pid,
            &ids(&["wi-5"]),
            t0 + Duration::from_secs(5 * 30),
        );
        assert_eq!(
            decision,
            LoopGuardDecision::Trip(LoopGuardTrip::SameWorkThrashing {
                count: 5,
                active_work_ids: ids(&["wi-5"]),
            })
        );
    }

    #[test]
    fn catches_listener_ping_pong_and_single_wave_runaway() {
        let mut guard = AutoDispatchLoopGuard::default();
        let pid = ProjectId::new("hazy-media-suite");
        let t0 = Instant::now();

        // Even if an `on_stack_drained` Listener keeps firing on an idle stack, it MUST NOT
        // reset the wave counter, so an infinite ping-pong loop trips on turn 9.
        for i in 1..=8 {
            guard.record_internal_signal(&pid, ProjectSignalSourceKind::Listener, true);
            let wid = format!("wi-{i}");
            assert_eq!(
                guard.record_agent_settled(&pid, &[wid], t0 + Duration::from_secs(i as u64 * 45)),
                LoopGuardDecision::Allow
            );
        }

        guard.record_internal_signal(&pid, ProjectSignalSourceKind::Listener, true);
        let decision = guard.record_agent_settled(
            &pid,
            &ids(&["wi-9"]),
            t0 + Duration::from_secs(9 * 45),
        );
        assert_eq!(
            decision,
            LoopGuardDecision::Trip(LoopGuardTrip::WaveTurnLimit {
                count: 9,
                active_work_ids: ids(&["wi-9"]),
            })
        );
    }

    #[test]
    fn external_signal_while_stack_busy_does_not_reset_active_wave() {
        let mut guard = AutoDispatchLoopGuard::default();
        let pid = ProjectId::new("hazy-media-suite");
        let t0 = Instant::now();

        for i in 1..=8 {
            let wid = format!("wi-{i}");
            assert_eq!(
                guard.record_agent_settled(&pid, &[wid], t0 + Duration::from_secs(i as u64 * 30)),
                LoopGuardDecision::Allow
            );
            // Stack is NOT idle, so an external signal arriving mid-wave must not clear the streak
            guard.record_internal_signal(&pid, ProjectSignalSourceKind::Scheduler, false);
        }

        let decision = guard.record_agent_settled(
            &pid,
            &ids(&["wi-9"]),
            t0 + Duration::from_secs(9 * 30),
        );
        assert!(matches!(
            decision,
            LoopGuardDecision::Trip(LoopGuardTrip::WaveTurnLimit { count: 9, .. })
        ));
    }

    #[test]
    fn builder_error_loop_trips_on_fourth_error_and_resets_on_settled_or_operator() {
        let mut guard = AutoDispatchLoopGuard::default();
        let pid = ProjectId::new("hazy-media-suite");
        let t0 = Instant::now();

        for _ in 0..3 {
            assert_eq!(
                guard.record_builder_error(&pid, "harness exited 1"),
                LoopGuardDecision::Allow
            );
        }
        // Normal settled turn clears builder_error_streak
        assert_eq!(
            guard.record_agent_settled(&pid, &ids(&["wi-1"]), t0),
            LoopGuardDecision::Allow
        );

        for _ in 0..3 {
            assert_eq!(
                guard.record_builder_error(&pid, "harness exited 1"),
                LoopGuardDecision::Allow
            );
        }
        let trip = guard.record_builder_error(&pid, "fatal spawn failure");
        assert_eq!(
            trip,
            LoopGuardDecision::Trip(LoopGuardTrip::BuilderErrorLoop {
                count: 4,
                excerpt: "fatal spawn failure".to_string(),
            })
        );
    }

    #[test]
    fn operator_reset_clears_all_streaks() {
        let mut guard = AutoDispatchLoopGuard::default();
        let pid = ProjectId::new("hazy-media-suite");
        let t0 = Instant::now();

        for turn in 1..=4 {
            assert_eq!(
                guard.record_agent_settled(
                    &pid,
                    &ids(&["wi-1"]),
                    t0 + Duration::from_secs(turn * 20),
                ),
                LoopGuardDecision::Allow
            );
        }
        guard.record_operator_reset(&pid);
        assert_eq!(
            guard.record_agent_settled(&pid, &ids(&["wi-1"]), t0 + Duration::from_secs(100)),
            LoopGuardDecision::Allow
        );
    }
}
