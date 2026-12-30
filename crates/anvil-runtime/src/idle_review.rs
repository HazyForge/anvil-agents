//! Commit-based Goal Director reviews share the existing dispatch ledger. Claims, replica
//! replay and snapshot restore all carry the same watermark. Only wakeups are transient.
use std::collections::HashMap;

use anvil_categorizer::HumanTrierOutput;
use anvil_projects::{Project, ProjectId};
use anvil_protocol::{
    GlobalGoalDto, GlobalGoalStatus, GoalDispatchDto, GoalDispatchStatus, QuotaDispatchMode,
};
use chrono::{DateTime, Duration, Utc};
use tokio::sync::{Mutex, Notify};

use crate::error::{Result, RuntimeError};
use crate::runtime::AnvilRuntime;

pub(crate) const REVIEW_RULE: &str =
    "OnStackDrained requires active=0 and queued=0 for all review modes";
const QA_BACKOFF: Duration = Duration::hours(4);

#[derive(Default)]
pub(crate) struct ReviewDrains {
    heads: Mutex<HashMap<ProjectId, String>>,
    pub notify: Notify,
}

impl ReviewDrains {
    pub async fn clear(&self) {
        self.heads.lock().await.clear();
    }

    pub async fn consume(&self, pid: &ProjectId, head: &str) {
        let mut heads = self.heads.lock().await;
        if heads.get(pid).is_some_and(|h| h == head) {
            heads.remove(pid);
        }
    }
}

pub(crate) struct ReviewPlan {
    pub head: String,
    pub reason: String,
}

#[derive(Default)]
pub(crate) struct ReviewHistory {
    // project -> (claim time, revision, dispatch id)
    reviews: HashMap<String, (DateTime<Utc>, String, String)>,
    // project -> (last decisive QA result time, blocked, dispatch id)
    qa: HashMap<String, (DateTime<Utc>, bool, String)>,
}

impl ReviewHistory {
    pub fn record(&mut self, d: GoalDispatchDto) {
        let blocked = d.pm_outcome.as_deref() == Some("qa_auth_blocked");
        if d.dispatch_mode == QuotaDispatchMode::QaPass
            && (blocked || d.status == GoalDispatchStatus::Completed)
            && let Some(at) = d.resolved_at
            && self.qa.get(&d.project_id).is_none_or(|last| last.0 < at)
        {
            self.qa
                .insert(d.project_id.clone(), (at, blocked, d.id.clone()));
        }
        // A login redirect did not review the revision. It can be tried after backoff.
        if !blocked
            && let (Some(head), Some(at)) = (d.review_commit, d.dispatched_at)
            && self
                .reviews
                .get(&d.project_id)
                .is_none_or(|last| last.0 < at)
        {
            self.reviews.insert(d.project_id, (at, head, d.id));
        }
    }

    pub fn qa_until(&self, project: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let (when, blocked, _) = self.qa.get(project)?;
        let until = *when + QA_BACKOFF;
        (*blocked && now < until).then_some(until)
    }

    pub fn protected_ids(&self, now: DateTime<Utc>) -> std::collections::HashSet<&str> {
        self.reviews
            .values()
            .map(|r| r.2.as_str())
            .chain(
                self.qa
                    .values()
                    .filter(|q| q.0 + QA_BACKOFF > now)
                    .map(|q| q.2.as_str()),
            )
            .collect()
    }

    pub fn reviewed(&self, project: &str, head: &str) -> bool {
        self.reviews.get(project).is_some_and(|r| r.1 == head)
    }

    pub fn check_qa(&self, pid: &str, mode: QuotaDispatchMode, now: DateTime<Utc>) -> Result<()> {
        if mode == QuotaDispatchMode::QaPass
            && let Some(until) = self.qa_until(pid, now)
        {
            return Err(RuntimeError::Conflict(format!(
                "QA authentication backoff for {pid} until {until}"
            )));
        }
        Ok(())
    }

    fn plan(
        &self,
        goal: &GlobalGoalDto,
        pid: &ProjectId,
        head: String,
        drained: bool,
        now: DateTime<Utc>,
    ) -> Result<ReviewPlan> {
        let project = pid.as_str();
        if self.reviewed(project, &head) {
            return Err(RuntimeError::Conflict(format!(
                "Already reviewed {project} at {head}"
            )));
        }
        let since = self
            .reviews
            .get(project)
            .map(|r| r.0)
            .unwrap_or(goal.created_at);
        let cooldown = goal.review_cooldown_secs();
        let source = if drained {
            "drain event".to_string()
        } else if now - since >= Duration::seconds(cooldown as i64) {
            format!("{cooldown}s fallback")
        } else {
            return Err(RuntimeError::Conflict(format!(
                "Waiting for OnStackDrained or {cooldown}s fallback on {project}"
            )));
        };
        Ok(ReviewPlan {
            reason: format!("{REVIEW_RULE}. Admitted {project} at {head} by {source}"),
            head,
        })
    }
}

pub(crate) fn qa_auth_wall(text: &str, blocked: bool) -> bool {
    let text = text.to_ascii_lowercase().replace(['-', '_'], " ");
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    let sso = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token == "sso");
    if has(&[
        "login successful",
        "successfully signed in",
        "successfully logged in",
        "no login required",
        "no auth wall",
        "no login wall",
    ]) {
        return false;
    }
    has(&[
        "login wall",
        "sign in wall",
        "auth wall",
        "authentication wall",
        "sso wall",
        "login required",
        "authentication required",
        "auth required",
        "requires sign in",
        "sign in required",
        "sso redirect",
        "requires authentication",
        "requires login",
        "must sign in",
        "please log in",
        "not logged in",
        "unauthenticated",
        "not authenticated",
        "session expired",
    ]) || ((sso || has(&["login", "log in", "sign in", "signin", "oauth"]))
        && (blocked
            || has(&[
                "blocked",
                "redirected to",
                "redirects to",
                "redirecting to",
                "stuck at",
                "cannot access",
            ])))
}

pub(crate) fn trier_auth_wall(out: &HumanTrierOutput) -> bool {
    let blocked = out.verdict.eq_ignore_ascii_case("blocked");
    !out.verdict.eq_ignore_ascii_case("looks_good")
        && (qa_auth_wall(&out.content, blocked)
            || out.observations.iter().any(|obs| {
                obs.category != "pass"
                    && (qa_auth_wall(&obs.what_i_saw, blocked) || qa_auth_wall(&obs.title, blocked))
            })
            || out
                .steps_taken
                .iter()
                .any(|step| !step.success && qa_auth_wall(&step.outcome_summary, blocked)))
}

impl AnvilRuntime {
    pub(crate) async fn review_head(&self, project: &Project) -> Option<String> {
        let binding = project.properties.git_repo.as_acquired();
        let head = if let Some(ws) = binding
            && !ws.worker_id.is_local()
            && ws.worker_id.as_str() != self.identity().node_id.as_str()
            && ws.worker_id.as_str() != self.identity().label
        {
            let state = self
                .peer_ops()?
                .fetch_peer_repo_state(ws.worker_id.as_str(), project.id.as_str(), Some(&ws.path))
                .await
                .ok()?;
            if !state.exists || !state.is_git_repo {
                return None;
            }
            state.head_commit?
        } else {
            let path = binding
                .map(|ws| std::path::PathBuf::from(&ws.path))
                .or_else(|| project.local_repo_path())?;
            let mut cmd = tokio::process::Command::new("git");
            cmd.arg("-C")
                .arg(path)
                .args(["rev-parse", "--verify", "HEAD^{commit}"]);
            let output = crate::process_util::run_bounded_command_capture(
                &mut cmd,
                "git rev-parse HEAD",
                std::time::Duration::from_secs(10),
                16 * 1024,
                None,
            )
            .await
            .ok()?;
            if !output.success {
                return None;
            }
            output.stdout.trim().to_owned()
        };
        (matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit()))
            .then_some(head)
    }

    /// Called only after the project event handler observes an empty stack and no open lease.
    pub(crate) async fn queue_drained_review(&self, project: &Project) {
        let pid = &project.id;
        let Ok(goals) = self.list_global_goals() else {
            return;
        };
        if !goals.iter().any(|g| {
            g.status == GlobalGoalStatus::Active
                && g.on_stack_drained()
                && g.applies_to_project(pid.as_str())
        }) {
            return;
        }
        let Some(head) = self.review_head(project).await else {
            return;
        };
        let Ok(history) = self.store().review_history() else {
            return;
        };
        if history.reviewed(pid.as_str(), &head)
            || self
                .store()
                .active_or_pending_goal_dispatches()
                .map_or(true, |ds| {
                    ds.iter().any(|d| {
                        d.project_id == pid.as_str() && d.review_commit.as_ref() == Some(&head)
                    })
                })
        {
            return;
        }
        let mut heads = self.review_drains.heads.lock().await;
        if heads.get(pid) != Some(&head) {
            heads.insert(pid.clone(), head);
            self.review_drains.notify.notify_one();
        }
    }

    pub(crate) async fn review_plan(
        &self,
        pid: &ProjectId,
        goal: &GlobalGoalDto,
        history: &ReviewHistory,
        staged_head: Option<&str>,
    ) -> Result<ReviewPlan> {
        let registry = self.registry();
        let snap = registry
            .project_snapshot(pid)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
            .ok_or_else(|| RuntimeError::NotFound(format!("Unknown project {pid}")))?;
        if !snap.stack.is_idle() || snap.project.properties.builder_paused {
            return Err(RuntimeError::Conflict(format!(
                "{REVIEW_RULE}. {pid} active={} queued={} paused={}",
                snap.stack.all_active().len(),
                snap.stack.queued.len(),
                snap.project.properties.builder_paused
            )));
        }
        let head = self.review_head(&snap.project).await.ok_or_else(|| {
            RuntimeError::Conflict(format!("Cannot verify Git HEAD for review on {pid}"))
        })?;
        let drained = staged_head == Some(head.as_str())
            || self.review_drains.heads.lock().await.get(pid) == Some(&head);
        let plan = history.plan(goal, pid, head, drained, Utc::now())?;
        // HEAD can involve a peer round trip. Re-read the stack after the await.
        let leases = registry
            .list_active_leases(pid)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        let stack = registry
            .project_stack(pid)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        if !stack.is_idle() || !leases.is_empty() {
            return Err(RuntimeError::Conflict(format!(
                "{REVIEW_RULE}. {pid} active={} queued={} leases={}",
                stack.all_active().len(),
                stack.queued.len(),
                leases.len()
            )));
        }
        Ok(plan)
    }

    pub(crate) async fn dispatch_admission(
        &self,
        pid: &ProjectId,
        goal: Option<&GlobalGoalDto>,
        mode: QuotaDispatchMode,
        pending: Option<&GoalDispatchDto>,
    ) -> Result<Option<ReviewPlan>> {
        let idle = goal.filter(|g| g.on_stack_drained());
        if idle.is_none()
            && mode != QuotaDispatchMode::QaPass
            && pending.is_none_or(|d| d.review_commit.is_none())
        {
            return Ok(None);
        }
        let history = self.store().review_history()?;
        history.check_qa(pid.as_str(), mode, Utc::now())?;
        let Some(goal) = idle else {
            if pending.is_some_and(|d| d.review_commit.is_some()) {
                return Err(RuntimeError::Conflict(
                    "Review trigger changed before dispatch".into(),
                ));
            }
            return Ok(None);
        };
        let plan = self
            .review_plan(
                pid,
                goal,
                &history,
                pending.and_then(|d| d.review_commit.as_deref()),
            )
            .await?;
        if pending.is_some_and(|d| d.review_commit.as_ref() != Some(&plan.head)) {
            return Err(RuntimeError::Conflict(
                "Review revision changed before dispatch".into(),
            ));
        }
        Ok(Some(plan))
    }

    pub(crate) async fn any_idle_review_due(&self, goals: &[&GlobalGoalDto]) -> Result<bool> {
        let history = self.store().review_history()?;
        let running = self.store().active_or_pending_goal_dispatches()?;
        for project in self
            .registry()
            .list_projects()
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
        {
            if running
                .iter()
                .any(|d| d.review_commit.is_some() && d.project_id == project.id.as_str())
            {
                continue;
            }
            for goal in goals {
                if goal.applies_to_project(project.id.as_str())
                    && self
                        .review_plan(&project.id, goal, &history, None)
                        .await
                        .is_ok()
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trier_distinguishes_login_redirect_from_successful_login_testing() {
        let mut output = HumanTrierOutput {
            content: "Charts were inaccessible".into(),
            verdict: "issues_found".into(),
            target_project_id: None,
            packet_deployed: false,
            packet_id: None,
            observations: vec![anvil_categorizer::HumanTrierObservation {
                category: "error".into(),
                severity: "blocker".into(),
                title: "Cannot inspect charts".into(),
                what_i_did: "Navigated to charts".into(),
                what_i_saw: "Redirected to the SSO sign-in page".into(),
                expected: None,
                evidence: None,
            }],
            steps_taken: vec![],
            model: None,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            tool_calls_executed: 1,
            incomplete_output: false,
            completed_work_ids: vec![],
        };
        assert!(trier_auth_wall(&output));
        output.verdict = "looks_good".into();
        assert!(!trier_auth_wall(&output));
        output.verdict = "blocked".into();
        output.observations.clear();
        output.content = "Browser connection refused, no associated session".into();
        assert!(!trier_auth_wall(&output));
        assert!(qa_auth_wall("login_required", true));
        assert!(qa_auth_wall("Unauthenticated user", false));
        assert!(!qa_auth_wall(
            "Login successful after signing in with SSO",
            false
        ));
        assert!(!qa_auth_wall("Login form has poor contrast", false));
    }
}
