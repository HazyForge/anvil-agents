//! Repo-Backed Artifact Producer Engine (`AgentKind::ArtifactProducer`).
//!
//! Decouples creative media & deliverable production (e.g. **Videographer** backed by
//! `hazy-media-suite`, or future design/marketing/docs producers backed by dedicated capability
//! repos) from **System Ops** (host/environment/app-server/tooling readiness) and **Human Trier**
//! (black-box QA bug discovery).
//!
//! Architecture:
//! - **Dual Context:** Reads the client project strictly read-only (`$ANVIL_CLIENT_WORKSPACE`)
//!   while drawing playbooks, taste/user-feedback KB docs, recipes, workflows, and CLI tools from
//!   its optional `backing_project_id` (`$ANVIL_BACKING_WORKSPACE`).
//! - **Writable Artifact Staging Outside Git:** Runs capture/render commands with `CWD` and `TMPDIR`
//!   inside `<data_dir>/artifacts/<client_project>/.staging/<run_id>/` (strictly outside the client
//!   git repo, zero `EROFS` errors) and commits verified outputs directly into `ProjectArtifactStore`.
//! - **Visual Self-Verification:** `inspect_media_frame` extracts video frames + `ffprobe` metadata
//!   and attaches `META_IMAGE_DATA_URL` so the model inspects rendered frames before committing.
//! - **Hybrid Continuous-Improvement Loop:** Docks the finished artifact delivery packet at the
//!   client project's PM Docking Pad AND (when `auto_debrief_backing_project` is enabled) docks a
//!   compact Production Debrief (or heavy-production Escalation) packet at the backing project's
//!   PM Docking Pad. User ratings/critiques in Chat or Studio also flow straight back via
//!   [`dispatch_artifact_feedback`].

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anvil_categorizer::{
    BuildingModelRegistry, CategorizerEvent, DynamicModel, FactoryToolCapabilityHook,
    ProjectFloorTrigger, SLOT_PROJECT_MANAGER,
};
use anvil_project_manager::{
    ProjectArtifactFeedbackRequest, ProjectArtifactProducerPort, ProjectArtifactProducerReport,
    ProjectArtifactProducerRequest, compose_project_contexts_for_agent, run_readonly_pm_consult,
};
use anvil_projects::{
    AgentProfile, ArtifactRetentionPolicy, ArtifactSourceKind, ProjectArtifact, ProjectId,
    ProjectSignalPacket, ProjectSignalSourceKind, WorkItemId, WorkItemStatus,
};
use anvil_tools::CompositionRole;
use async_trait::async_trait;
use base64::Engine as _;
use harness::openai::{META_IMAGE_DATA_URL, response_model};
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::artifacts::{NewArtifactInput, find_binary, find_ffmpeg};
use crate::human_trier::is_allowed_user_doc_path;
use crate::runtime::AnvilRuntime;

const ARTIFACT_PRODUCER_MAX_TURNS: usize = 40;
const MAX_BACKING_READ_BYTES: usize = 20_000;
const MAX_CMD_OUTPUT_CHARS: usize = 10_000;

pub(crate) const ARTIFACT_PRODUCER_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' **Repo-Backed Artifact Producer** (`artifact_producer`) — a craft-obsessed specialist who creates high-quality visual/media deliverables (videos, product walkthroughs, motion demos, diagrams, screenshots) for client projects by drawing on a dedicated backing capability repository (such as `hazy-media-suite`).

Core Principles:
1. **BEST-LOOKING QUALITY FIRST + ALWAYS INCORPORATE USER FEEDBACK:**
   - Before choosing a capture or rendering technique, read the backing project's Knowledge Base (especially `taste-and-feedback.md` and `golden-paths.md` injected below) and inspect relevant workflows/recipes in the backing repo (`list_backing_repo` / `read_backing_repo`).
   - Always choose the technique that will produce the **best-looking, cleanest, most watchable result** for this exact brief, actively applying every recorded lesson from past user feedback on what worked well and what did not.
   - If the request needs a heavy multi-scene production or a brand-new reusable template/CLI engine inside the backing repo, deliver what you cleanly can OR set `escalate_to_backing_pm=true` in `submit_production_result` so the backing project's PM can run a dedicated build on its stack.

2. **STRICT CLIENT-REPO READ-ONLY BOUNDARY (WRITE ONLY IN STAGING / ARTIFACTS):**
   - NEVER edit, patch, format, or commit code inside the client project repo (`$ANVIL_CLIENT_WORKSPACE`).
   - Run scripts, Playwright/Chromium captures, FFmpeg encodes, and `hazy-media` builds inside your private writable staging directory (`$ANVIL_ARTIFACT_STAGING_DIR`, also set as `CWD` and `TMPDIR`).
   - If you need to preview a static/web client app whose configured port is busy or not running, launch a self-cleaning ephemeral loopback server on port `0` inside your command (`trap 'kill $pid' EXIT`) serving the client's existing build read-only — NEVER kill unknown host services.
   - If required host tooling (`chromium`, `playwright`, `ffmpeg`, `hazy-media`) or the app build itself is genuinely missing or broken, do NOT hack around permissions or edit client code — report `status="blocked_env"` via `submit_production_result` with exact missing tool/error details so the client PM delegates ONLY the host/env unblock to System Ops.

3. **REHEARSE, VISUALLY INSPECT WITH YOUR OWN EYES, AND POLISH:**
   - Dry-run interactive UI selectors/timings before the final capture pass so clicks don't time out on hidden elements (e.g., never `.click()` a hidden `<option>` inside a `<select>`).
   - Trim blank startup frames, pace transitions smoothly for human viewing, and encode browser-playable H.264 MP4 (`yuv420p`, `+faststart`) when producing video.
   - **MANDATORY VISUAL VERIFICATION:** Before calling `commit_artifact`, ALWAYS call `inspect_media_frame` on at least 2–3 representative timestamps (opening, key highlight, ending) of your rendered video/image to visually confirm that WebGL/3D/UI/typography rendered cleanly with no blank screens, clipping, or broken overlays!

4. **COMMIT VERIFIED DELIVERABLES DIRECTLY TO THE CLIENT ARTIFACT STORE (`commit_artifact`):**
   - Call `commit_artifact` on every final verified deliverable file so it is stored cleanly in `<data_dir>/artifacts/<client_project>/` with proper title, caption, and `requested_by_user` retention.
   - Never leave the final deliverable stranded in temporary storage.

5. **PROACTIVE SUITE IMPROVEMENT DETECTION (`send_backing_improvement_note`):**
   - While producing deliverables using the backing capability suite (e.g. `hazy-media-suite`), actively watch for concrete opportunities to make the suite better across future projects: repetitive capture/FFmpeg glue that should become a reusable CLI helper, missing motion/shader/branding templates, visual polish or pacing patterns worth standardizing, or flaky capture recipes.
   - Whenever you detect a genuine reusable opportunity (not one-off client specifics!), call `send_backing_improvement_note(title, category, observation, proposed_improvement, priority)` so the backing project's PM wakes up with an actionable improvement proposal. Keep notes crisp and high-signal (only call when you spot a real improvement opportunity).

6. **MANDATORY HANDOFF & CONTINUOUS IMPROVEMENT DEBRIEF (`submit_production_result`):**
   - Always finish by calling `submit_production_result` with:
     - `status`: `"delivered"` | `"blocked_env"` | `"escalated_to_backing_project"` | `"failed"`
     - `summary`: crisp summary of what was created, exact format/duration/resolution, what you visually verified, and any honest caveats (e.g. captured existing `dist/` build rather than an in-progress ingestion branch).
     - `technique_used`: exact engine/pipeline/settings used.
     - `what_worked_well`: concrete repeatable practices that looked great and should be remembered.
     - `friction_and_improvements`: concrete friction, selector traps, or reusable recipe/CLI upgrades the backing capability project should incorporate next.
     - `escalate_to_backing_pm`: `true` if the backing project PM should schedule a dedicated multi-scene production or reusable tooling upgrade on its own stack."#;

/// Safely revert linked work items back to `Queued` ONLY when still `Active` with no assigned
/// coding builder thread (`assigned_thread_id.is_none()`), so terminal (`Completed`/`Failed`/
/// `Cancelled`) items and builder-owned items are never mutated or resurrected (H-1).
pub(crate) async fn revert_unassigned_active_work_items(
    runtime: &AnvilRuntime,
    project_id: &ProjectId,
    work_ids: &[String],
    note: &str,
) {
    if work_ids.is_empty() {
        return;
    }
    let reg = runtime.registry();
    for wid in work_ids {
        let trimmed = wid.trim();
        if trimmed.is_empty() {
            continue;
        }
        let item_id = WorkItemId::new(trimmed.to_string());
        let Ok(Some(item)) = reg.get_work_item(project_id, &item_id).await else {
            continue;
        };
        if item.status == WorkItemStatus::Active && item.assigned_thread_id.is_none() {
            let _ = reg
                .sync_work_status(
                    project_id,
                    &item_id,
                    WorkItemStatus::Queued,
                    Some(note.to_string()),
                )
                .await;
        }
    }
}

/// Artifact Producer executes strictly natively in-process; explicitly reject any non-native
/// external `harness_override` (H-5) instead of silently ignoring it.
fn validate_artifact_producer_harness(
    profile_id: &str,
    effective_harness: Option<&str>,
) -> std::result::Result<(), String> {
    if let Some(raw) = effective_harness.map(str::trim).filter(|s| !s.is_empty())
        && !raw.eq_ignore_ascii_case("native")
        && !raw.eq_ignore_ascii_case("default")
    {
        return Err(format!(
            "artifact producer `{profile_id}` only supports native in-process execution (`harness_override=null|native`), not external harness `{raw}`"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct SubmittedProductionState {
    status: String,
    summary: String,
    debrief_delivered: bool,
}

/// Runtime bridge implementing [`ProjectArtifactProducerPort`] for `HarnessProjectOrganizer`.
pub(crate) struct RuntimeProjectArtifactProducerBridge {
    runtime: AnvilRuntime,
    building_models: Option<BuildingModelRegistry>,
    recent_async_packets: crate::autonomy::SlidingWindowBudget,
}

impl RuntimeProjectArtifactProducerBridge {
    pub(crate) fn new(
        runtime: AnvilRuntime,
        building_models: Option<BuildingModelRegistry>,
    ) -> Self {
        Self {
            runtime,
            building_models,
            recent_async_packets: crate::autonomy::SlidingWindowBudget::new(
                "async artifact_producer",
                3,
                Duration::from_secs(60),
            ),
        }
    }

    fn check_async_budget(&self, project_id: &ProjectId) -> std::result::Result<(), String> {
        self.recent_async_packets.check_and_record(project_id.as_str())
    }
}

#[async_trait]
impl ProjectArtifactProducerPort for RuntimeProjectArtifactProducerBridge {
    async fn dispatch_artifact_producer(
        &self,
        req: ProjectArtifactProducerRequest,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> std::result::Result<ProjectArtifactProducerReport, String> {
        let packet_id = format!("prod-pkt-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let is_sync = req.delivery_mode.eq_ignore_ascii_case("sync");

        let profile = self
            .runtime
            .registry()
            .get_agent_profile(&req.project_id, &req.profile_id)
            .await
            .map_err(|e| format!("failed loading artifact producer profile `{}`: {e}", req.profile_id))?
            .ok_or_else(|| {
                format!(
                    "artifact producer profile `{}` not found for `{}`",
                    req.profile_id, req.project_id
                )
            })?;
        if !profile.enabled {
            return Err(format!(
                "artifact producer profile `{}` is currently disabled",
                profile.id
            ));
        }

        let backing_pid = profile
            .backing_project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if backing_pid
            .as_deref()
            .is_some_and(|bp| bp.eq_ignore_ascii_case(req.project_id.as_str()))
        {
            return Err(format!(
                "`{}` is the backing capability suite for `{}` — backing suites supply tools/style and receive improvement notes from client runs rather than filming themselves",
                req.project_id, profile.id
            ));
        }
        let client_proj = self
            .runtime
            .registry()
            .get_project(&req.project_id)
            .await
            .map_err(|e| format!("failed loading client project `{}` from registry: {e}", req.project_id))?
            .ok_or_else(|| {
                format!(
                    "artifact producer `{}` cannot run on project `{}`: project is not registered in Anvil",
                    profile.id, req.project_id
                )
            })?;
        if client_proj.properties.is_agent_disabled(&profile.id) {
            return Err(format!(
                "artifact producer profile `{}` is disabled for project `{}` in per-project tuning",
                profile.id, req.project_id
            ));
        }
        let effective_harness_override = req
            .harness_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                client_proj
                    .properties
                    .tuning_for_agent(&profile.id)
                    .and_then(|t| t.harness_override.clone())
            })
            .or_else(|| profile.harness.map(|h| h.as_str().to_string()));
        validate_artifact_producer_harness(&profile.id, effective_harness_override.as_deref())?;

        let admission = self.runtime.admit_agent_hall()?;
        if !is_sync {
            self.check_async_budget(&req.project_id)?;
            let runtime = self.runtime.clone();
            let building_models = self.building_models.clone();
            let ev_tx = events.clone();
            let pid = req.project_id.clone();
            let pkt_id = packet_id.clone();
            let prof = profile.clone();
            let backing_label = backing_pid.clone();
            let linked_work_ids = req.work_ids.clone();
            let model_hint = req
                .model_override
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    client_proj
                        .properties
                        .tuning_for_agent(&profile.id)
                        .and_then(|t| t.model_override.clone())
                })
                .or_else(|| profile.model.clone());
            let client_pid_display = req.project_id.to_string();

            let runtime_track = self.runtime.clone();
            runtime_track.spawn_tracked_agent_hall_task(async move {
                let _admission = admission;
                let outcome = run_artifact_producer_once(
                    runtime.clone(),
                    building_models,
                    prof.clone(),
                    req,
                    pkt_id.clone(),
                    true,
                    ev_tx,
                )
                .await;
                if let Err(err) = outcome {
                    revert_unassigned_active_work_items(
                        &runtime,
                        &pid,
                        &linked_work_ids,
                        &format!(
                            "returned to queue (artifact_producer `{}` failed: {})",
                            prof.id,
                            truncate_chars(&err, 220)
                        ),
                    )
                    .await;
                    let mut sig = ProjectSignalPacket::new(
                        pkt_id.clone(),
                        pid.clone(),
                        ProjectSignalSourceKind::ArtifactProducer,
                        prof.id.clone(),
                        format!("{} (failed)", prof.name),
                        "artifact_producer:failed",
                        format!(
                            "Artifact Producer `{}` failed while producing deliverable: {err}",
                            prof.id
                        ),
                    );
                    sig.completed_work_ids = Vec::new();
                    let _ = runtime.floor_tx().send(ProjectFloorTrigger::InternalSignal {
                        project_id: pid,
                        signal: Box::new(sig),
                    });
                }
            });

            return Ok(ProjectArtifactProducerReport {
                packet_id: packet_id.clone(),
                dispatched_async: true,
                status: "running".to_string(),
                summary: format!(
                    "Dispatched Artifact Producer `{}` ({}{}) asynchronously as `{packet_id}`. Finished artifacts will be committed directly to `{}`'s artifact store and docked at its PM Inbox Queue.",
                    profile.id,
                    profile.name,
                    backing_label
                        .as_deref()
                        .map(|b| format!(", backed by `{b}`"))
                        .unwrap_or_default(),
                    client_pid_display
                ),
                artifact_ids: Vec::new(),
                backing_project_id: backing_pid,
                debrief_delivered: false,
                model: model_hint,
                tool_calls_executed: 0,
            });
        }

        run_artifact_producer_once(
            self.runtime.clone(),
            self.building_models.clone(),
            profile,
            req,
            packet_id,
            false,
            events.clone(),
        )
        .await
    }
}

/// Execute one complete Artifact Producer session against `req.project_id` backed by
/// `profile.backing_project_id`, with live telemetry, writable `.staging/<run_id>` isolation,
/// multimodal frame inspection, direct `ProjectArtifactStore` commits, and dual PM Docking Pad
/// delivery (client delivery + backing-project debrief/escalation).
pub async fn run_artifact_producer_once(
    runtime: AnvilRuntime,
    building_models: Option<BuildingModelRegistry>,
    profile: AgentProfile,
    req: ProjectArtifactProducerRequest,
    packet_id: String,
    auto_dock_client_signal: bool,
    events: broadcast::Sender<CategorizerEvent>,
) -> std::result::Result<ProjectArtifactProducerReport, String> {
    let client_pid = req.project_id.clone();
    let backing_pid: Option<ProjectId> = profile
        .backing_project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ProjectId::new);
    if backing_pid
        .as_ref()
        .is_some_and(|bp| bp.as_str().eq_ignore_ascii_case(client_pid.as_str()))
    {
        return Err(format!(
            "`{client_pid}` is the backing capability suite for `{}` — backing suites supply tools/style and receive improvement notes from client runs rather than filming themselves",
            profile.id
        ));
    }

    let client_project = runtime
        .registry()
        .get_project(&client_pid)
        .await
        .map_err(|e| format!("failed loading client project `{client_pid}` from registry: {e}"))?
        .ok_or_else(|| {
            format!(
                "artifact producer `{}` cannot run on project `{client_pid}`: project is not registered in Anvil",
                profile.id
            )
        })?;
    if client_project.properties.is_agent_disabled(&profile.id) {
        return Err(format!(
            "artifact producer profile `{}` is disabled for project `{client_pid}` in per-project tuning",
            profile.id
        ));
    }
    let client_tuning = client_project
        .properties
        .tuning_for_agent(&profile.id)
        .cloned();
    let client_workspace: Option<PathBuf> = if let Some(binding) =
        client_project.properties.git_repo.as_acquired()
    {
        let trimmed = binding.path.trim();
        let workers = runtime.workers();
        let is_local = workers.is_local_worker(&binding.worker_id).await
            || binding
                .worker_id
                .as_str()
                .eq_ignore_ascii_case(runtime.identity().node_id.as_str())
            || binding
                .worker_id
                .as_str()
                .eq_ignore_ascii_case(runtime.identity().label.as_str());
        if is_local && (trimmed.is_empty() || !Path::new(trimmed).is_dir()) {
            let worker_label = workers.worker_label_for(&binding.worker_id).await;
            return Err(format!(
                "artifact producer `{}` cannot resolve workspace for project `{client_pid}`: bound path `{}` does not exist on executing worker `{worker_label}` (`{}`)",
                profile.id, binding.path, binding.worker_id
            ));
        }
        Some(PathBuf::from(trimmed))
    } else {
        None
    };

    let backing_project = match backing_pid.as_ref() {
        Some(bpid) => {
            let bp = runtime
                .registry()
                .get_project(bpid)
                .await
                .map_err(|e| {
                    format!("failed loading backing capability project `{bpid}` from registry: {e}")
                })?
                .ok_or_else(|| {
                    format!(
                        "artifact producer `{}` cannot resolve backing capability project `{bpid}`: project is not registered in Anvil",
                        profile.id
                    )
                })?;
            Some(bp)
        }
        None => None,
    };
    let backing_workspace: Option<PathBuf> = if let (Some(bpid), Some(bp)) =
        (backing_pid.as_ref(), backing_project.as_ref())
    {
        if let Some(binding) = bp.properties.git_repo.as_acquired() {
            let trimmed = binding.path.trim();
            let workers = runtime.workers();
            let is_local = workers.is_local_worker(&binding.worker_id).await
                || binding
                    .worker_id
                    .as_str()
                    .eq_ignore_ascii_case(runtime.identity().node_id.as_str())
                || binding
                    .worker_id
                    .as_str()
                    .eq_ignore_ascii_case(runtime.identity().label.as_str());
            if is_local && (trimmed.is_empty() || !Path::new(trimmed).is_dir()) {
                let worker_label = workers.worker_label_for(&binding.worker_id).await;
                return Err(format!(
                    "artifact producer `{}` cannot resolve backing workspace for project `{bpid}`: bound path `{}` does not exist on executing worker `{worker_label}` (`{}`)",
                    profile.id, binding.path, binding.worker_id
                ));
            }
            Some(PathBuf::from(trimmed))
        } else {
            None
        }
    } else {
        None
    };
    let client_project = Some(client_project);

    let effective_harness_override = req
        .harness_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| client_tuning.as_ref().and_then(|t| t.harness_override.clone()))
        .or_else(|| profile.harness.map(|h| h.as_str().to_string()));
    validate_artifact_producer_harness(&profile.id, effective_harness_override.as_deref())?;

    let staging_dir = runtime
        .artifact_store()
        .create_staging_dir(&client_pid, &packet_id)
        .await?;
    let effective_model_override = req
        .model_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| client_tuning.as_ref().and_then(|t| t.model_override.clone()))
        .or_else(|| {
            profile
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        });
    let effective_preview_url = req
        .target_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| client_tuning.as_ref().and_then(|t| t.target_url.clone()))
        .or_else(|| client_project.as_ref().and_then(|p| p.properties.preview_url.clone()))
        .or_else(|| profile.target_url.clone());
    let effective_launch_hint = req
        .launch_hint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| client_tuning.as_ref().and_then(|t| t.launch_hint.clone()))
        .or_else(|| client_project.as_ref().and_then(|p| p.properties.launch_hint.clone()))
        .or_else(|| profile.launch_hint.clone());

    let active_model: DynamicModel = match building_models.as_ref() {
        Some(reg) => DynamicModel::from_model(
            reg.resolve_model_for_override(effective_model_override.as_deref(), SLOT_PROJECT_MANAGER),
        ),
        None => {
            let _ = runtime.artifact_store().cleanup_staging_dir(&staging_dir).await;
            return Err("no model registry configured for Artifact Producer".to_string());
        }
    };
    let configured_model = effective_model_override
        .clone()
        .or_else(|| {
            let n = active_model.name().trim();
            (!n.is_empty()).then(|| n.to_string())
        });

    let burst_id = anvil_messages::BurstId::generate();
    let call_id = format!(
        "prod-{}-{}",
        client_pid,
        &packet_id[..packet_id.len().min(14)]
    );

    let dual_context = build_dual_producer_context(
        &runtime,
        &client_pid,
        client_project.as_ref(),
        client_workspace.as_deref(),
        backing_pid.as_ref(),
        backing_project.as_ref(),
        backing_workspace.as_deref(),
        &staging_dir,
        &profile,
        &req,
        effective_preview_url.as_deref(),
        effective_launch_hint.as_deref(),
    )
    .await;

    let _ = events.send(CategorizerEvent::ResponderStarted {
        call_id: call_id.clone(),
        burst_id: burst_id.clone(),
        lane: "artifact_producer".to_string(),
        project_id: Some(client_pid.to_string()),
        model: configured_model.clone(),
        uses_global_context: false,
        input_preview: format!(
            "[Producer:{} -> {}] {}",
            profile.id, client_pid, req.directive
        ),
        context_preview: truncate_chars(&dual_context, 2400),
    });
    let _ = events.send(CategorizerEvent::SpecialistAgentUpdated {
        call_id: Some(call_id.clone()),
        requested_model: effective_model_override.clone(),
        project_id: client_pid.to_string(),
        profile_id: profile.id.clone(),
        profile_name: profile.name.clone(),
        trigger: "artifact_producer".to_string(),
        access: "read_only".to_string(),
        status: "running".to_string(),
        // Artifact Producer currently executes natively in-process (no external worker harness).
        target_harness: None,
        skills: profile.skills.clone(),
        summary: format!("Producing artifact for `{}`", client_pid),
        findings: Vec::new(),
        model: configured_model.clone(),
        input_tokens: 0,
        output_tokens: 0,
    });

    let committed_artifacts: Arc<StdMutex<Vec<ProjectArtifact>>> =
        Arc::new(StdMutex::new(Vec::new()));
    let submitted_slot: Arc<StdMutex<Option<SubmittedProductionState>>> =
        Arc::new(StdMutex::new(None));
    let client_docked = Arc::new(AtomicBool::new(false));
    let tool_calls_executed = Arc::new(AtomicUsize::new(0));

    let tools = build_producer_tools(
        runtime.clone(),
        active_model.clone(),
        profile.clone(),
        client_pid.clone(),
        client_workspace.clone(),
        backing_pid.clone(),
        backing_workspace.clone(),
        staging_dir.clone(),
        effective_preview_url,
        req.work_ids.clone(),
        req.requested_by_user,
        req.directive.clone(),
        packet_id.clone(),
        auto_dock_client_signal,
        Arc::clone(&committed_artifacts),
        Arc::clone(&submitted_slot),
        Arc::clone(&client_docked),
        Arc::clone(&tool_calls_executed),
        events.clone(),
    );

    let composed_client_contexts = compose_project_contexts_for_agent(
        &runtime.registry(),
        Some(&client_pid),
        &[],
        &profile.skills,
        CompositionRole::ArtifactProducer,
        effective_harness_override.as_deref(),
        effective_model_override.as_deref(),
        Some(&profile.id),
    )
    .await;

    let mut sys_prompt =
        runtime.resolve_live_prompt("artifact_producer", ARTIFACT_PRODUCER_SYSTEM_PROMPT);
    if !profile.job_instructions.trim().is_empty() {
        sys_prompt.push_str(&format!(
            "\n\n## Active Producer Profile: {} (`{}`)\n{}\n",
            profile.name,
            profile.id,
            profile.job_instructions.trim()
        ));
    }
    if !composed_client_contexts.prompt_markdown.is_empty() {
        sys_prompt.push_str(&format!(
            "\n\n## Client Project Standing Contexts (Strictly Scoped to `{client_pid}` — Do Not Leak To Other Projects)\n{}\n",
            composed_client_contexts.prompt_markdown
        ));
    }
    if let Some(tuning_instr) = client_tuning
        .as_ref()
        .and_then(|t| t.instructions.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sys_prompt.push_str(&format!(
            "\n\n## Project-Specific Producer Tuning (`{client_pid}` × `{}` — Strictly Scoped)\n\
             These standing recording/brand requirements apply ONLY to `{client_pid}` (layered on top of your unified backing suite craft) and never carry over to other projects:\n\
             {tuning_instr}\n",
            profile.id
        ));
    }

    let cached_hook =
        anvil_categorizer::CachedTokensHook::new(format!("anvil:agent_hall:{}", profile.id));
    let cached_counter = cached_hook.counter();
    let mut builder = Harness::builder(active_model)
        .system_prompt(sys_prompt)
        .hook(cached_hook)
        .hook(
            FactoryToolCapabilityHook::new(
                "anvil-artifact-producer-capability-hook",
                format!("agent_hall:{}", profile.id),
                call_id.clone(),
                Some(events.clone()),
            )
            .with_clips(180, 140),
        )
        .max_turns(ARTIFACT_PRODUCER_MAX_TURNS)
        .parallel_tool_calls(false)
        .tool_timeout(Some(Duration::from_secs(300)));
    for tool in tools {
        builder = builder.tool_arc(tool);
    }

    let harness = match builder.build() {
        Ok(h) => h,
        Err(err) => {
            runtime.artifact_store().cleanup_staging_dir(&staging_dir).await;
            let err_msg = format!("failed building Artifact Producer harness: {err}");
            let _ = events.send(CategorizerEvent::ResponderFailed {
                call_id: call_id.clone(),
                burst_id,
                lane: "artifact_producer".to_string(),
                project_id: Some(client_pid.to_string()),
                model: configured_model.clone(),
                error: err_msg.clone(),
                destination: None,
                message_ids: Vec::new(),
            });
            let _ = events.send(CategorizerEvent::SpecialistAgentUpdated {
                call_id: Some(call_id),
                requested_model: effective_model_override,
                project_id: client_pid.to_string(),
                profile_id: profile.id.clone(),
                profile_name: profile.name.clone(),
                trigger: "artifact_producer".to_string(),
                access: "read_only".to_string(),
                status: "error".to_string(),
                target_harness: None,
                skills: profile.skills.clone(),
                summary: err_msg.clone(),
                findings: Vec::new(),
                model: configured_model,
                input_tokens: 0,
                output_tokens: 0,
            });
            return Err(err_msg);
        }
    };

    let run_res = harness.run(dual_context).await;

    // Always clean up staging once the harness loop finishes (committed artifacts are already copied
    // into `<data_dir>/artifacts/<client_project>/art-*.<ext>`).
    runtime
        .artifact_store()
        .cleanup_staging_dir(&staging_dir)
        .await;

    let artifacts_snap = committed_artifacts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let submitted = submitted_slot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    let (final_msg_content, run_usage, run_model, run_err_caveat) = match run_res {
        Ok(o) => (
            o.final_message.content.clone(),
            o.usage,
            response_model(&o.final_message)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            None,
        ),
        Err(err) => {
            if artifacts_snap.is_empty() && submitted.is_none() {
                let err_msg = format!("Artifact Producer `{}` failed: {err}", profile.id);
                let _ = events.send(CategorizerEvent::ResponderFailed {
                    call_id: call_id.clone(),
                    burst_id,
                    lane: "artifact_producer".to_string(),
                    project_id: Some(client_pid.to_string()),
                    model: configured_model.clone(),
                    error: err_msg.clone(),
                    destination: None,
                    message_ids: Vec::new(),
                });
                let _ = events.send(CategorizerEvent::SpecialistAgentUpdated {
                    call_id: Some(call_id),
                    requested_model: effective_model_override,
                    project_id: client_pid.to_string(),
                    profile_id: profile.id.clone(),
                    profile_name: profile.name.clone(),
                    trigger: "artifact_producer".to_string(),
                    access: "read_only".to_string(),
                    status: "error".to_string(),
                    target_harness: None,
                    skills: profile.skills.clone(),
                    summary: err_msg.clone(),
                    findings: Vec::new(),
                    model: configured_model,
                    input_tokens: 0,
                    output_tokens: 0,
                });
                return Err(err_msg);
            }
            // Deliverables were already verified & committed before hitting turn limit / harness
            // error: gracefully auto-dock them to the client PM + debrief the backing suite rather
            // than discarding completed artifacts as an error!
            let caveat = format!(
                "Committed {} verified artifact(s) before harness stopped early ({err}); auto-delivered and debriefed.",
                artifacts_snap.len()
            );
            (
                caveat.clone(),
                harness::Usage::default(),
                None,
                Some(caveat),
            )
        }
    };

    let (status, summary, debrief_delivered) = match submitted {
        Some(s) => (s.status, s.summary, s.debrief_delivered),
        None => {
            let inferred_status = if !artifacts_snap.is_empty() {
                "delivered".to_string()
            } else {
                "failed".to_string()
            };
            let fallback_summary = {
                let trimmed = final_msg_content.trim();
                if trimmed.is_empty() {
                    format!(
                        "Artifact Producer `{}` finished with {} committed artifact(s).",
                        profile.id,
                        artifacts_snap.len()
                    )
                } else {
                    truncate_chars(trimmed, 900)
                }
            };
            revert_unassigned_active_work_items(
                &runtime,
                &client_pid,
                &req.work_ids,
                &format!(
                    "{} [{inferred_status}]: {}",
                    profile.name,
                    truncate_chars(&fallback_summary, 220)
                ),
            )
            .await;
            let caveats: Vec<String> = run_err_caveat.into_iter().collect();
            let mut debrief_ok = false;
            if auto_dock_client_signal && !client_docked.load(Ordering::SeqCst) {
                let client_md = render_client_delivery_markdown(
                    &packet_id,
                    &profile,
                    &inferred_status,
                    &fallback_summary,
                    None,
                    &caveats,
                    &artifacts_snap,
                    &req.work_ids,
                    &req.directive,
                );
                let sig = ProjectSignalPacket::new(
                    packet_id.clone(),
                    client_pid.clone(),
                    ProjectSignalSourceKind::ArtifactProducer,
                    profile.id.clone(),
                    format!("{} ({inferred_status})", profile.name),
                    format!("artifact_producer:{inferred_status}"),
                    client_md,
                );
                let _ = runtime.floor_tx().send(ProjectFloorTrigger::InternalSignal {
                    project_id: client_pid.clone(),
                    signal: Box::new(sig),
                });
                client_docked.store(true, Ordering::SeqCst);
            }
            if profile.auto_debrief_backing_project
                && let Some(ref bpid) = backing_pid
                && bpid != &client_pid
            {
                debrief_ok = send_backing_debrief_signal(
                    &runtime,
                    bpid,
                    &client_pid,
                    &packet_id,
                    &profile,
                    &inferred_status,
                    &fallback_summary,
                    None,
                    &caveats,
                    &[],
                    false,
                    None,
                    &artifacts_snap,
                    &req.directive,
                );
            }
            (inferred_status, fallback_summary, debrief_ok)
        }
    };

    let resolved_model = run_model.or(configured_model);
    let cached_input_tokens = cached_counter
        .load(Ordering::SeqCst)
        .min(run_usage.input_tokens);

    let _ = events.send(CategorizerEvent::ContextMeasured {
        call_id: call_id.clone(),
        lane: "artifact_producer".to_string(),
        project_id: Some(client_pid.to_string()),
        cached_input_tokens,
        uncached_input_tokens: run_usage.input_tokens.saturating_sub(cached_input_tokens),
        context_report_json: None,
        latency_json: None,
    });
    let _ = events.send(CategorizerEvent::ResponderCompleted {
        call_id: call_id.clone(),
        burst_id,
        lane: "artifact_producer".to_string(),
        project_id: Some(client_pid.to_string()),
        model: resolved_model.clone(),
        input_tokens: run_usage.input_tokens,
        output_tokens: run_usage.output_tokens,
        output_preview: summary.clone(),
    });
    let bay_status = match status.as_str() {
        "delivered" => "pass",
        "blocked_env" | "escalated_to_backing_project" => "findings",
        _ => "error",
    };
    let _ = events.send(CategorizerEvent::SpecialistAgentUpdated {
        call_id: Some(call_id),
        requested_model: effective_model_override,
        project_id: client_pid.to_string(),
        profile_id: profile.id.clone(),
        profile_name: profile.name.clone(),
        trigger: format!("artifact_producer:{status}"),
        access: "read_only".to_string(),
        status: bay_status.to_string(),
        // Artifact Producer currently executes natively in-process (no external worker harness).
        target_harness: None,
        skills: profile.skills.clone(),
        summary: summary.clone(),
        findings: artifacts_snap
            .iter()
            .take(5)
            .map(|a| format!("{} ({})", a.title, a.id))
            .collect(),
        model: resolved_model.clone(),
        input_tokens: run_usage.input_tokens,
        output_tokens: run_usage.output_tokens,
    });

    Ok(ProjectArtifactProducerReport {
        packet_id,
        dispatched_async: false,
        status,
        summary,
        artifact_ids: artifacts_snap.into_iter().map(|a| a.id).collect(),
        backing_project_id: backing_pid.map(|p| p.to_string()),
        debrief_delivered,
        model: resolved_model,
        tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
    })
}

/// Route explicit user feedback / quality rating on a delivered artifact directly back to its
/// backing capability project (e.g. `hazy-media-suite`) so that project's PM records taste &
/// technique lessons in its KB and upgrades reusable recipes over time.
pub async fn dispatch_artifact_feedback(
    runtime: &AnvilRuntime,
    req: ProjectArtifactFeedbackRequest,
) -> std::result::Result<String, String> {
    let reg = runtime.registry();
    let artifact = reg
        .get_artifact(&req.project_id, &req.artifact_id)
        .await
        .map_err(|e| format!("failed loading artifact `{}`: {e}", req.artifact_id))?
        .ok_or_else(|| {
            format!(
                "artifact `{}` not found on project `{}`",
                req.artifact_id, req.project_id
            )
        })?;

    let rating_lower = req.rating.trim().to_ascii_lowercase();
    let rating_norm = match rating_lower.as_str() {
        "worked_well" | "good" | "great" | "up" | "thumbs_up" | "like" | "positive" => {
            "worked_well"
        }
        "needs_work" | "bad" | "down" | "thumbs_down" | "dislike" | "negative" => "needs_work",
        "mixed" | "partial" | "ok" | "neutral" => "mixed",
        other if !other.is_empty() => other,
        _ => "mixed",
    };

    // Resolve target backing capability project in priority order:
    // 1. Explicit `req.backing_project_id`
    // 2. Stored `artifact.backing_project_id`
    // 3. Matching Agent Hall profile's `backing_project_id` (via `artifact.source_id`)
    // 4. First enabled ArtifactProducer profile with a `backing_project_id` (covers legacy or
    //    PM-published media artifacts like the first world-economy walkthrough).
    let mut resolved_backing: Option<String> = req
        .backing_project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| artifact.backing_project_id.clone());

    if resolved_backing.is_none()
        && let Ok(profiles) = reg.list_agent_profiles(&req.project_id).await
    {
        if let Some(ref src_id) = artifact.source_id
            && let Some(p) = profiles.iter().find(|p| p.id == *src_id)
            && let Some(ref b) = p.backing_project_id
        {
            resolved_backing = Some(b.clone());
        }
        if resolved_backing.is_none()
            && let Some(p) = profiles
                .iter()
                .find(|p| p.enabled && p.is_artifact_producer() && p.backing_project_id.is_some())
        {
            resolved_backing = p.backing_project_id.clone();
        }
    }

    let Some(backing_id_str) = resolved_backing else {
        return Err(format!(
            "no backing capability project found for artifact `{}` (pass `backing_project_id` or configure an ArtifactProducer profile with `backing_project_id`)",
            artifact.id
        ));
    };
    let backing_pid = ProjectId::new(backing_id_str.clone());
    if reg
        .get_project(&backing_pid)
        .await
        .map_err(|e| format!("failed loading backing capability project `{backing_pid}`: {e}"))?
        .is_none()
    {
        return Err(format!(
            "backing capability project `{backing_pid}` is not registered in Anvil"
        ));
    }

    let notes_clean = req
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let signal_id = format!("art-fb-{}", &Uuid::new_v4().simple().to_string()[..10]);
    let md = render_artifact_user_feedback_markdown(
        &signal_id,
        &artifact,
        rating_norm,
        notes_clean.as_deref(),
    );

    let signal = ProjectSignalPacket::new(
        signal_id.clone(),
        backing_pid.clone(),
        ProjectSignalSourceKind::ArtifactProducer,
        format!("user_feedback:{}", artifact.id),
        format!(
            "User Artifact Feedback ({rating_norm}) · {}",
            artifact.project_id
        ),
        "artifact_producer:user_feedback",
        md,
    );

    let delivered = runtime
        .floor_tx()
        .send(ProjectFloorTrigger::InternalSignal {
            project_id: backing_pid.clone(),
            signal: Box::new(signal),
        })
        .is_ok();

    Ok(format!(
        "Delivered user artifact feedback (`{signal_id}`, rating=`{rating_norm}`) for `{}` (`{}`) to backing project `{backing_pid}` PM Docking Pad (delivered={delivered}).",
        artifact.id, artifact.title
    ))
}

#[allow(clippy::too_many_arguments)]
async fn build_dual_producer_context(
    runtime: &AnvilRuntime,
    client_pid: &ProjectId,
    client_project: Option<&anvil_projects::Project>,
    client_workspace: Option<&Path>,
    backing_pid: Option<&ProjectId>,
    backing_project: Option<&anvil_projects::Project>,
    backing_workspace: Option<&Path>,
    staging_dir: &Path,
    profile: &AgentProfile,
    req: &ProjectArtifactProducerRequest,
    effective_preview_url: Option<&str>,
    effective_launch_hint: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str("## Production Assignment\n");
    out.push_str(&format!("- Producer Profile: **{}** (`{}`)\n", profile.name, profile.id));
    out.push_str(&format!("- Client Project: `{client_pid}`"));
    if let Some(p) = client_project
        && !p.summary.trim().is_empty()
    {
        out.push_str(&format!(" — {}", p.summary.trim()));
    }
    out.push('\n');
    if let Some(ws) = client_workspace {
        out.push_str(&format!(
            "- Client Workspace (READ-ONLY — NEVER EDIT): `{}`\n",
            ws.display()
        ));
    }
    if let Some(url) = effective_preview_url {
        out.push_str(&format!("- Starting Preview URL Hint: `{url}`\n"));
    }
    if let Some(hint) = effective_launch_hint {
        out.push_str(&format!("- Client Launch Hint: `{hint}`\n"));
    }
    out.push_str(&format!(
        "- Writable Staging Directory (`CWD` & `TMPDIR` for all commands): `{}`\n",
        staging_dir.display()
    ));
    out.push_str(&format!(
        "- Requested By User: `{}` (controls default artifact retention: `true` => 30d Retained, `false` => 48h Ephemeral)\n",
        req.requested_by_user
    ));
    if !req.work_ids.is_empty() {
        out.push_str(&format!(
            "- Linked Client Stack Work IDs: [{}]\n",
            req.work_ids.join(", ")
        ));
    }
    out.push_str(&format!("\n### Creative / Deliverable Brief\n{}\n", req.directive));

    // Inject Backing Capability Project KB (taste/feedback, golden paths, overview) + repo pointers!
    if let Some(bpid) = backing_pid {
        out.push_str(&format!(
            "\n## Backing Capability Project (`{bpid}`) — Recipes, Tooling & User Taste Memory\n"
        ));
        if let Some(bp) = backing_project
            && !bp.summary.trim().is_empty()
        {
            out.push_str(&format!("- Summary: {}\n", bp.summary.trim()));
        }
        if let Some(bws) = backing_workspace {
            out.push_str(&format!("- Backing Repo Root: `{}`\n", bws.display()));
            // Surface top-level workflows & README pointer concisely
            if let Ok(entries) = std::fs::read_dir(bws.join("workflows")) {
                let mut wf_names: Vec<String> = entries
                    .flatten()
                    .filter_map(|e| e.file_name().to_str().map(|s| format!("workflows/{s}")))
                    .collect();
                wf_names.sort();
                if !wf_names.is_empty() {
                    out.push_str(&format!(
                        "- Available Workflow Playbooks (read via `read_backing_repo`): {}\n",
                        wf_names.join(", ")
                    ));
                }
            }
        }
        if let Ok(kb_docs) = runtime.registry().kb().list_docs(bpid).await
            && !kb_docs.is_empty()
        {
            out.push_str("\n### Backing Project Knowledge Base (Honor User Feedback & Golden Paths!)\n");
            for doc in kb_docs.into_iter().take(8) {
                out.push_str(&format!(
                    "--- KB `{bpid}`/{}.md ({}) ---\n{}\n\n",
                    doc.slug,
                    doc.title,
                    truncate_chars(doc.content.trim(), 3200)
                ));
            }
        }
    }

    // Also include brief client KB overview so the producer knows what features to highlight.
    if let Ok(Some(client_overview)) = runtime.registry().kb().read_doc(client_pid, "overview").await {
        out.push_str(&format!(
            "\n## Client Project Overview (`{client_pid}`/overview.md)\n{}\n",
            truncate_chars(client_overview.content.trim(), 1600)
        ));
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn build_producer_tools(
    runtime: AnvilRuntime,
    model: DynamicModel,
    profile: AgentProfile,
    client_pid: ProjectId,
    client_workspace: Option<PathBuf>,
    backing_pid: Option<ProjectId>,
    backing_workspace: Option<PathBuf>,
    staging_dir: PathBuf,
    preview_url: Option<String>,
    linked_work_ids: Vec<String>,
    requested_by_user: bool,
    directive: String,
    packet_id: String,
    auto_dock_client_signal: bool,
    committed_artifacts: Arc<StdMutex<Vec<ProjectArtifact>>>,
    submitted_slot: Arc<StdMutex<Option<SubmittedProductionState>>>,
    client_docked: Arc<AtomicBool>,
    tool_calls_executed: Arc<AtomicUsize>,
    events: broadcast::Sender<CategorizerEvent>,
) -> Vec<Arc<dyn Tool>> {
    let backing_pid_present = backing_pid
        .as_ref()
        .is_some_and(|b| !b.as_str().eq_ignore_ascii_case(client_pid.as_str()));

    // 1. list_backing_repo
    let t_list_backing = {
        let bws = backing_workspace.clone();
        let counter = Arc::clone(&tool_calls_executed);
        Arc::new(FnTool::new(
            ToolSpec::new(
                "list_backing_repo",
                "List files and subdirectories inside the backing capability repository (e.g. `hazy-media-suite` workflows, effects, templates, scripts).",
                json!({
                    "type": "object",
                    "properties": {
                        "subdir": { "type": ["string", "null"], "description": "Optional relative subdirectory inside the backing repo (defaults to root)." }
                    },
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let bws = bws.clone();
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let Some(root) = bws.filter(|p| p.is_dir()) else {
                        return Ok(ToolOutput::error("no backing capability repository is bound to this producer"));
                    };
                    let subdir = args["subdir"].as_str().map(str::trim).unwrap_or("");
                    let target = if subdir.is_empty() {
                        root.clone()
                    } else {
                        match resolve_safe_rel_path(&root, subdir) {
                            Ok(p) => p,
                            Err(e) => return Ok(ToolOutput::error(e)),
                        }
                    };
                    let Ok(rd) = std::fs::read_dir(&target) else {
                        return Ok(ToolOutput::error(format!(
                            "failed listing `{}` in backing repo",
                            target.display()
                        )));
                    };
                    let mut items = Vec::new();
                    for entry in rd.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name.starts_with(".git") {
                            continue;
                        }
                        let suffix = if entry.path().is_dir() { "/" } else { "" };
                        items.push(format!("{name}{suffix}"));
                    }
                    items.sort();
                    items.truncate(120);
                    Ok(ToolOutput::text(items.join("\n")))
                }
            },
        )) as Arc<dyn Tool>
    };

    // 2. read_backing_repo
    let t_read_backing = {
        let bws = backing_workspace.clone();
        let counter = Arc::clone(&tool_calls_executed);
        Arc::new(FnTool::new(
            ToolSpec::new(
                "read_backing_repo",
                "Read a recipe, workflow doc, README, skill, or helper script from the backing capability repository (read-only).",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Relative path inside the backing repo (e.g. 'AGENTS.md', 'workflows/motion-design.md', 'video-studio-ai/README.md')." }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let bws = bws.clone();
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let Some(root) = bws.filter(|p| p.is_dir()) else {
                        return Ok(ToolOutput::error("no backing capability repository is bound to this producer"));
                    };
                    let rel = args["path"].as_str().unwrap_or("").trim();
                    let full = match resolve_safe_rel_path(&root, rel) {
                        Ok(p) => p,
                        Err(e) => return Ok(ToolOutput::error(e)),
                    };
                    match tokio::fs::read(&full).await {
                        Ok(bytes) => {
                            let clipped = if bytes.len() > MAX_BACKING_READ_BYTES {
                                format!(
                                    "{}\n\n[truncated at {} bytes of {}]",
                                    String::from_utf8_lossy(&bytes[..MAX_BACKING_READ_BYTES]),
                                    MAX_BACKING_READ_BYTES,
                                    bytes.len()
                                )
                            } else {
                                String::from_utf8_lossy(&bytes).to_string()
                            };
                            Ok(ToolOutput::text(clipped))
                        }
                        Err(e) => Ok(ToolOutput::error(format!("failed reading `{rel}`: {e}"))),
                    }
                }
            },
        )) as Arc<dyn Tool>
    };

    // 3. read_client_docs
    let t_read_client_docs = {
        let cws = client_workspace.clone();
        let counter = Arc::clone(&tool_calls_executed);
        Arc::new(FnTool::new(
            ToolSpec::new(
                "read_client_docs",
                "Read ONLY user-facing documentation or launch manifests (`README*`, `docs/*.md`, `package.json`, `Cargo.toml`, `Makefile`) from the client project workspace.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": ["string", "null"], "description": "Relative user-doc path inside the client workspace, or null to list available user docs." }
                    },
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let cws = cws.clone();
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let Some(root) = cws.filter(|p| p.is_dir()) else {
                        return Ok(ToolOutput::error("client project workspace path is not available locally"));
                    };
                    let rel = args["path"].as_str().map(str::trim).unwrap_or("");
                    if rel.is_empty() {
                        let mut found = Vec::new();
                        if let Ok(rd) = std::fs::read_dir(&root) {
                            for e in rd.flatten() {
                                let name = e.file_name().to_string_lossy().to_string();
                                if e.path().is_file() && is_allowed_user_doc_path(&name) {
                                    found.push(name);
                                }
                            }
                        }
                        if let Ok(rd) = std::fs::read_dir(root.join("docs")) {
                            for e in rd.flatten() {
                                let rel_doc = format!("docs/{}", e.file_name().to_string_lossy());
                                if e.path().is_file() && is_allowed_user_doc_path(&rel_doc) {
                                    found.push(rel_doc);
                                }
                            }
                        }
                        found.sort();
                        return Ok(ToolOutput::text(if found.is_empty() {
                            "No standard user-facing docs found in client workspace root.".to_string()
                        } else {
                            found.join("\n")
                        }));
                    }
                    if !is_allowed_user_doc_path(rel) {
                        return Ok(ToolOutput::error(format!(
                            "`{rel}` is not a user-facing doc/manifest (producer keeps black-box boundary on client source)"
                        )));
                    }
                    let full = match resolve_safe_rel_path(&root, rel) {
                        Ok(p) => p,
                        Err(e) => return Ok(ToolOutput::error(e)),
                    };
                    match tokio::fs::read(&full).await {
                        Ok(bytes) => {
                            let cap = bytes.len().min(MAX_BACKING_READ_BYTES);
                            Ok(ToolOutput::text(String::from_utf8_lossy(&bytes[..cap]).to_string()))
                        }
                        Err(e) => Ok(ToolOutput::error(format!("failed reading client doc `{rel}`: {e}"))),
                    }
                }
            },
        )) as Arc<dyn Tool>
    };

    // 4. run_production_command
    let t_run_cmd = {
        let stage = staging_dir.clone();
        let cws = client_workspace.clone();
        let bws = backing_workspace.clone();
        let cpid = client_pid.clone();
        let bpid = backing_pid.clone();
        let purl = preview_url.clone();
        let counter = Arc::clone(&tool_calls_executed);
        Arc::new(FnTool::new(
            ToolSpec::new(
                "run_production_command",
                "Run a shell command (Playwright capture, Chromium, FFmpeg, `hazy-media`, ephemeral read-only preview server) with CWD and TMPDIR inside your private writable staging directory. Strictly forbids mutating the client project repository.",
                json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "Bash script/command to execute inside `$ANVIL_ARTIFACT_STAGING_DIR`." },
                        "timeout_secs": { "type": ["integer", "null"], "description": "Optional timeout in seconds (5..=300, default 180)." }
                    },
                    "required": ["command"],
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let stage = stage.clone();
                let cws = cws.clone();
                let bws = bws.clone();
                let cpid = cpid.clone();
                let bpid = bpid.clone();
                let purl = purl.clone();
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let raw_cmd = args["command"].as_str().unwrap_or("").trim();
                    if let Err(reason) =
                        validate_producer_command(raw_cmd, cws.as_deref(), bws.as_deref())
                    {
                        return Ok(ToolOutput::error(reason));
                    }
                    let timeout_secs = args["timeout_secs"]
                        .as_u64()
                        .unwrap_or(180)
                        .clamp(5, 300);

                    let mut cmd = tokio::process::Command::new("bash");
                    cmd.arg("-lc")
                        .arg(raw_cmd)
                        .current_dir(&stage)
                        .env("TMPDIR", &stage)
                        .env("ANVIL_ARTIFACT_STAGING_DIR", &stage)
                        .env("ANVIL_CLIENT_PROJECT", cpid.as_str());
                    if let Some(ref ws) = cws {
                        cmd.env("ANVIL_CLIENT_WORKSPACE", ws);
                    }
                    if let Some(ref bp) = bpid {
                        cmd.env("ANVIL_BACKING_PROJECT", bp.as_str());
                    }
                    if let Some(ref bw) = bws {
                        cmd.env("ANVIL_BACKING_WORKSPACE", bw);
                    }
                    if let Some(ref u) = purl {
                        cmd.env("ANVIL_PREVIEW_URL", u);
                    }

                    let started = std::time::Instant::now();
                    let out = match crate::process_util::run_bounded_command_capture(
                        &mut cmd,
                        "production command",
                        Duration::from_secs(timeout_secs),
                        256 * 1024,
                        None,
                    )
                    .await
                    {
                        Ok(o) => o,
                        Err(e) => {
                            return Ok(ToolOutput::error(format!(
                                "failed spawning production command: {e}"
                            )));
                        }
                    };
                    if out.timed_out {
                        let diag = out.combined_diagnostics();
                        let msg = if diag.is_empty() {
                            format!("production command timed out after {timeout_secs}s")
                        } else {
                            format!(
                                "production command timed out after {timeout_secs}s\n{}",
                                truncate_chars(&diag, MAX_CMD_OUTPUT_CHARS / 2)
                            )
                        };
                        return Ok(ToolOutput::error(msg));
                    }
                    let dur_ms = started.elapsed().as_millis() as u64;
                    let stdout = truncate_chars(&out.stdout, MAX_CMD_OUTPUT_CHARS);
                    let stderr = truncate_chars(&out.stderr, MAX_CMD_OUTPUT_CHARS / 2);
                    let mut payload = json!({
                        "ok": out.success,
                        "exit_code": out.exit_code,
                        "exit_status": out.exit_status_detail,
                        "duration_ms": dur_ms,
                        "staging_dir": stage.display().to_string(),
                        "stdout": stdout,
                        "stderr": stderr,
                    });
                    if let Some(sig) = out.signal
                        && let Some(obj) = payload.as_object_mut()
                    {
                        obj.insert("signal".to_string(), json!(sig));
                        if let Some(name) = out.signal_name {
                            obj.insert("signal_name".to_string(), json!(name));
                        }
                    }
                    Ok(ToolOutput::text(
                        serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                    ))
                }
            },
        )) as Arc<dyn Tool>
    };

    // 5. inspect_media_frame (multimodal visual QA + ffprobe telemetry!)
    let t_inspect_frame = {
        let stage = staging_dir.clone();
        let counter = Arc::clone(&tool_calls_executed);
        Arc::new(FnTool::new(
            ToolSpec::new(
                "inspect_media_frame",
                "Visually inspect a rendered image or extract a representative frame from a rendered video (MP4/WebM/MOV) together with ffprobe stream metadata so you can verify quality, framing, WebGL rendering, and typography with your own eyes before committing.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path to the image or video file (relative to `$ANVIL_ARTIFACT_STAGING_DIR` or absolute)." },
                        "timestamp_secs": { "type": ["number", "null"], "description": "For videos, optional timestamp in seconds to sample (default 1.0s)." }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let stage = stage.clone();
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let raw = args["path"].as_str().unwrap_or("").trim();
                    if raw.is_empty() {
                        return Ok(ToolOutput::error("inspect_media_frame requires `path`"));
                    }
                    let path = resolve_staging_or_abs_path(&stage, raw);
                    if !path.is_file() {
                        return Ok(ToolOutput::error(format!(
                            "media file not found: `{}`",
                            path.display()
                        )));
                    }
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let is_video = matches!(ext.as_str(), "mp4" | "webm" | "mov" | "mkv" | "m4v");
                    let size_bytes = tokio::fs::metadata(&path).await.map(|m| m.len()).unwrap_or(0);

                    let mut probe_info: Option<Value> = None;
                    let frame_path = if is_video {
                        probe_info = probe_video_stream_json(&path).await;
                        let Some(ffmpeg_bin) = find_ffmpeg() else {
                            return Ok(ToolOutput::error(
                                "ffmpeg not found on host; cannot extract video frame for visual inspection",
                            ));
                        };
                        let ts = args["timestamp_secs"].as_f64().unwrap_or(1.0).max(0.0);
                        let out_jpg = stage.join(format!(
                            "_qa-frame-{}.jpg",
                            &Uuid::new_v4().simple().to_string()[..8]
                        ));
                        let mut ffmpeg_cmd = tokio::process::Command::new(&ffmpeg_bin);
                        ffmpeg_cmd
                            .args([
                                "-y",
                                "-hide_banner",
                                "-loglevel",
                                "error",
                                "-ss",
                                &format!("{ts:.2}"),
                                "-i",
                            ])
                            .arg(&path)
                            .args([
                                "-frames:v",
                                "1",
                                "-vf",
                                "scale='min(1280,iw)':-2",
                                "-q:v",
                                "4",
                            ])
                            .arg(&out_jpg);
                        let ffmpeg_out = crate::process_util::run_bounded_command_capture(
                            &mut ffmpeg_cmd,
                            "ffmpeg frame extraction",
                            Duration::from_secs(30),
                            32 * 1024,
                            None,
                        )
                        .await;
                        if ffmpeg_out.as_ref().is_ok_and(|o| o.success) && out_jpg.is_file() {
                            out_jpg
                        } else {
                            let detail = match ffmpeg_out {
                                Ok(o) => {
                                    let err_txt = o.stderr.trim();
                                    if err_txt.is_empty() {
                                        o.exit_status_detail
                                    } else {
                                        format!(
                                            "{}: {}",
                                            o.exit_status_detail,
                                            truncate_chars(err_txt, 240)
                                        )
                                    }
                                }
                                Err(e) => e,
                            };
                            return Ok(ToolOutput::error(format!(
                                "failed extracting frame at {ts:.2}s from `{}` ({detail})",
                                path.display()
                            )));
                        }
                    } else {
                        path.clone()
                    };

                    let bytes = match tokio::fs::read(&frame_path).await {
                        Ok(b) if !b.is_empty() => b,
                        Ok(_) => return Ok(ToolOutput::error("extracted frame is empty")),
                        Err(e) => return Ok(ToolOutput::error(format!("failed reading frame: {e}"))),
                    };
                    let mime = if frame_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("png"))
                    {
                        "image/png"
                    } else if frame_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("webp"))
                    {
                        "image/webp"
                    } else {
                        "image/jpeg"
                    };
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    let meta_payload = json!({
                        "ok": true,
                        "path": path.display().to_string(),
                        "size_bytes": size_bytes,
                        "is_video": is_video,
                        "timestamp_secs": args["timestamp_secs"],
                        "ffprobe": probe_info,
                    });
                    let out = ToolOutput::text(
                        serde_json::to_string_pretty(&meta_payload).unwrap_or_else(|_| "{}".into()),
                    )
                    .with_metadata(
                        META_IMAGE_DATA_URL,
                        Value::String(format!("data:{mime};base64,{b64}")),
                    );
                    Ok(out)
                }
            },
        )) as Arc<dyn Tool>
    };

    // 6. commit_artifact
    let t_commit = {
        let rt = runtime.clone();
        let cpid = client_pid.clone();
        let bpid = backing_pid.clone();
        let prof_id = profile.id.clone();
        let stage = staging_dir.clone();
        let wid = linked_work_ids.first().cloned();
        let default_req_by_user = requested_by_user;
        let committed_ref = Arc::clone(&committed_artifacts);
        let counter = Arc::clone(&tool_calls_executed);
        Arc::new(FnTool::new(
            ToolSpec::new(
                "commit_artifact",
                "Ingest a verified deliverable file (MP4, WebM, PNG, JPG, PDF, etc.) into the client project's dedicated Project Artifact Store (`<data_dir>/artifacts/<client_project>/`) and return its registered `artifact_id`.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "File path relative to `$ANVIL_ARTIFACT_STAGING_DIR` or absolute." },
                        "title": { "type": "string", "description": "Clear human-readable artifact title (e.g. 'World Economy Walkthrough · 48s')." },
                        "caption": { "type": ["string", "null"], "description": "Concise caption summarizing what the artifact shows." },
                        "requested_by_user": { "type": ["boolean", "null"], "description": "Optional override; defaults to whether the user explicitly asked for this deliverable." },
                        "retention": { "type": ["string", "null"], "enum": ["ephemeral", "retained", "pinned", null] }
                    },
                    "required": ["path", "title"],
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let rt = rt.clone();
                let cpid = cpid.clone();
                let bpid = bpid.clone();
                let prof_id = prof_id.clone();
                let stage = stage.clone();
                let wid = wid.clone();
                let committed_ref = Arc::clone(&committed_ref);
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let raw = args["path"].as_str().unwrap_or("").trim();
                    let title = args["title"].as_str().unwrap_or("").trim().to_string();
                    if raw.is_empty() || title.is_empty() {
                        return Ok(ToolOutput::error(
                            "commit_artifact requires non-empty `path` and `title`",
                        ));
                    }
                    let full_path = resolve_staging_or_abs_path(&stage, raw);
                    let caption = args["caption"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let req_user = args["requested_by_user"]
                        .as_bool()
                        .unwrap_or(default_req_by_user);
                    let retention_override = args["retention"]
                        .as_str()
                        .and_then(|r| ArtifactRetentionPolicy::parse(r, None).ok());

                    match rt
                        .artifact_store()
                        .ingest_file(
                            &rt.registry(),
                            &full_path,
                            NewArtifactInput {
                                project_id: cpid,
                                title,
                                caption,
                                source_kind: ArtifactSourceKind::ArtifactProducer,
                                source_id: Some(prof_id),
                                backing_project_id: bpid.map(|p| p.to_string()),
                                work_item_id: wid,
                                requested_by_user: req_user,
                                retention_override,
                                duration_ms: None,
                            },
                        )
                        .await
                    {
                        Ok(art) => {
                            if let Ok(mut guard) = committed_ref.lock() {
                                guard.push(art.clone());
                            }
                            Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&json!({
                                    "ok": true,
                                    "artifact_id": art.id,
                                    "title": art.title,
                                    "kind": art.kind.as_str(),
                                    "mime_type": art.mime_type,
                                    "size_bytes": art.size_bytes,
                                    "duration_ms": art.duration_ms,
                                    "retention": art.retention.policy_name(),
                                    "backing_project_id": art.backing_project_id,
                                    "url": art.content_url(),
                                }))
                                .unwrap_or_else(|_| "{}".into()),
                            ))
                        }
                        Err(e) => Ok(ToolOutput::error(format!("commit_artifact failed: {e}"))),
                    }
                }
            },
        )) as Arc<dyn Tool>
    };

    // 7. ask_project_manager (can confer read-only with EITHER client project OR backing project!)
    let t_ask_pm = {
        let rt = runtime.clone();
        let mdl = model;
        let default_pid = client_pid.clone();
        let prof_id = profile.id.clone();
        let ev_tx = events.clone();
        let counter = Arc::clone(&tool_calls_executed);
        Arc::new(FnTool::new(
            ToolSpec::new(
                "ask_project_manager",
                "Confer non-blocking & read-only with either the client project's PM or the backing capability project's PM (e.g. to verify launch instructions, what features to highlight, or which technique is preferred).",
                json!({
                    "type": "object",
                    "properties": {
                        "question": { "type": "string" },
                        "project_id": { "type": ["string", "null"], "description": "Optional target project_id (defaults to the client project; pass the backing project_id to confer with the capability repo's PM)." }
                    },
                    "required": ["question"],
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let rt = rt.clone();
                let mdl = mdl.clone();
                let default_pid = default_pid.clone();
                let prof_id = prof_id.clone();
                let ev_tx = ev_tx.clone();
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let question = args["question"].as_str().unwrap_or("").trim();
                    if question.is_empty() {
                        return Ok(ToolOutput::error("ask_project_manager requires `question`"));
                    }
                    let target_pid = args["project_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ProjectId::new)
                        .unwrap_or(default_pid);
                    let reg = rt.registry();
                    let workers = rt.workers();
                    match run_readonly_pm_consult(
                        mdl,
                        &target_pid,
                        &prof_id,
                        question,
                        &reg,
                        Some(&workers),
                        &ev_tx,
                    )
                    .await
                    {
                        Ok(out) => Ok(ToolOutput::text(format!(
                            "[Read-Only PM `{}` for `{target_pid}`]\n{}",
                            out.consult_id, out.answer
                        ))),
                        Err(e) => Ok(ToolOutput::error(e)),
                    }
                }
            },
        )) as Arc<dyn Tool>
    };

    // 8. send_backing_improvement_note (proactive suite improvement signal when the producer
    //    harness spots a concrete reusable opportunity for its backing capability repo)
    let improvement_notes_sent = Arc::new(AtomicUsize::new(0));
    let t_improvement_note = {
        let rt = runtime.clone();
        let prof = profile.clone();
        let cpid = client_pid.clone();
        let bpid = backing_pid.clone();
        let pkt_id = packet_id.clone();
        let notes_counter = Arc::clone(&improvement_notes_sent);
        let counter = Arc::clone(&tool_calls_executed);
        Arc::new(FnTool::new(
            ToolSpec::new(
                "send_backing_improvement_note",
                "Send a focused, proactive improvement proposal to the backing capability suite's PM Docking Pad (e.g. `hazy-media-suite`) whenever you detect a genuine reusable opportunity during production — such as missing templates/presets, repetitive capture/FFmpeg glue, shader/motion patterns, or visual polish improvements.",
                json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "description": "Short, actionable title for the proposed suite improvement." },
                        "category": {
                            "type": "string",
                            "enum": ["reusable_recipe", "cli_or_tooling", "style_or_taste", "capture_reliability", "template_or_shader"]
                        },
                        "observation": { "type": "string", "description": "Concrete friction, manual workaround, or quality gap observed while producing for this client project." },
                        "proposed_improvement": { "type": "string", "description": "Concrete reusable upgrade the backing suite should build or record in KB so future projects benefit automatically." },
                        "priority": {
                            "type": ["string", "null"],
                            "enum": ["low", "medium", "high", null]
                        }
                    },
                    "required": ["title", "category", "observation", "proposed_improvement"],
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let rt = rt.clone();
                let prof = prof.clone();
                let cpid = cpid.clone();
                let bpid = bpid.clone();
                let pkt_id = pkt_id.clone();
                let notes_counter = Arc::clone(&notes_counter);
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let Some(backing) = bpid.filter(|b| !b.as_str().eq_ignore_ascii_case(cpid.as_str())) else {
                        return Ok(ToolOutput::error(
                            "no distinct backing capability project is linked to this Artifact Producer profile",
                        ));
                    };
                    let title = args["title"].as_str().unwrap_or("").trim();
                    let category = args["category"].as_str().unwrap_or("reusable_recipe").trim();
                    let observation = args["observation"].as_str().unwrap_or("").trim();
                    let proposed = args["proposed_improvement"].as_str().unwrap_or("").trim();
                    let priority = args["priority"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("medium");
                    if title.is_empty() || observation.is_empty() || proposed.is_empty() {
                        return Ok(ToolOutput::error(
                            "send_backing_improvement_note requires non-empty `title`, `observation`, and `proposed_improvement`",
                        ));
                    }
                    let seq = notes_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    if seq > 3 {
                        return Ok(ToolOutput::error(
                            "improvement note cap (3 per production run) reached — include any remaining items in `submit_production_result.friction_and_improvements`",
                        ));
                    }
                    let note_id = format!("{pkt_id}-imp-{seq}");
                    let md = render_backing_improvement_note_markdown(
                        &note_id,
                        &prof,
                        &cpid,
                        title,
                        category,
                        priority,
                        observation,
                        proposed,
                    );
                    let sig = ProjectSignalPacket::new(
                        note_id.clone(),
                        backing.clone(),
                        ProjectSignalSourceKind::ArtifactProducer,
                        prof.id.clone(),
                        format!("{} · Improvement Note: {}", prof.name, truncate_chars(title, 60)),
                        "artifact_producer:improvement_note",
                        md,
                    );
                    let delivered = rt
                        .floor_tx()
                        .send(ProjectFloorTrigger::InternalSignal {
                            project_id: backing.clone(),
                            signal: Box::new(sig),
                        })
                        .is_ok();
                    Ok(ToolOutput::text(format!(
                        "Sent proactive improvement note `{note_id}` (`{category}`, priority=`{priority}`) to backing suite `{backing}` PM Docking Pad (delivered={delivered})."
                    )))
                }
            },
        )) as Arc<dyn Tool>
    };

    // 9. submit_production_result
    let t_submit = {
        let rt = runtime;
        let prof = profile;
        let cpid = client_pid;
        let bpid = backing_pid;
        let pkt_id = packet_id;
        let work_ids = linked_work_ids;
        let brief = directive;
        let committed_ref = Arc::clone(&committed_artifacts);
        let submitted_ref = Arc::clone(&submitted_slot);
        let docked_flag = Arc::clone(&client_docked);
        let counter = Arc::clone(&tool_calls_executed);
        Arc::new(FnTool::new(
            ToolSpec::new(
                "submit_production_result",
                "Finalize production: dock the Artifact Delivery Packet (with committed `artifact_id`s and honest caveats) at the client project's PM Docking Pad AND dock a compact Production Debrief (or heavy-production Escalation) at the backing capability project's PM Docking Pad.",
                json!({
                    "type": "object",
                    "properties": {
                        "status": {
                            "type": "string",
                            "enum": ["delivered", "blocked_env", "escalated_to_backing_project", "failed"]
                        },
                        "summary": { "type": "string", "description": "Crisp summary of what was created, what you visually verified, and any caveats." },
                        "technique_used": { "type": ["string", "null"], "description": "Exact engine/pipeline/settings used (e.g. 'playwright-swiftshader-1440x900 + ffmpeg-2x-1x-retime', 'opendesign-motion', 'remotion')." },
                        "what_worked_well": {
                            "type": ["array", "null"],
                            "items": { "type": "string" },
                            "description": "Repeatable practices that produced great visual results."
                        },
                        "friction_and_improvements": {
                            "type": ["array", "null"],
                            "items": { "type": "string" },
                            "description": "Concrete snags, selector traps, or reusable CLI/recipe improvements the backing project should adopt."
                        },
                        "caveats": {
                            "type": ["array", "null"],
                            "items": { "type": "string" },
                            "description": "Honest caveats to communicate to the user (e.g. captured existing dist build, minor timeout)."
                        },
                        "escalate_to_backing_pm": { "type": ["boolean", "null"], "description": "Set true when this request needs a heavy multi-scene production or a new reusable recipe/CLI tool built on the backing project's stack." },
                        "escalation_brief": { "type": ["string", "null"], "description": "Optional concrete scope if escalating to the backing project's PM." }
                    },
                    "required": ["status", "summary"],
                    "additionalProperties": false
                }),
            ),
            move |args, _ctx| {
                let rt = rt.clone();
                let prof = prof.clone();
                let cpid = cpid.clone();
                let bpid = bpid.clone();
                let pkt_id = pkt_id.clone();
                let work_ids = work_ids.clone();
                let brief = brief.clone();
                let committed_ref = Arc::clone(&committed_ref);
                let submitted_ref = Arc::clone(&submitted_ref);
                let docked_flag = Arc::clone(&docked_flag);
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let status = args["status"]
                        .as_str()
                        .unwrap_or("delivered")
                        .trim()
                        .to_ascii_lowercase();
                    let summary = args["summary"].as_str().unwrap_or("").trim().to_string();
                    if summary.is_empty() {
                        return Ok(ToolOutput::error(
                            "submit_production_result requires a non-empty `summary`",
                        ));
                    }
                    let technique_used = args["technique_used"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let str_list = |key: &str| -> Vec<String> {
                        args[key]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(str::trim))
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string)
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    let what_worked_well = str_list("what_worked_well");
                    let friction_and_improvements = str_list("friction_and_improvements");
                    let caveats = str_list("caveats");
                    let escalate = args["escalate_to_backing_pm"].as_bool().unwrap_or(false)
                        || status == "escalated_to_backing_project";
                    let escalation_brief = args["escalation_brief"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);

                    let arts = committed_ref
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();

                    // Record evidence on any linked client work items without prematurely closing
                    // items before the PM publishes the artifact gallery to Chat.
                    if !work_ids.is_empty() {
                        let reg = rt.registry();
                        let ev_status = if status == "delivered" && !arts.is_empty() {
                            "passed"
                        } else if status == "blocked_env" || status == "failed" {
                            "failed"
                        } else {
                            "info"
                        };
                        let art_ids: Vec<&str> = arts.iter().map(|a| a.id.as_str()).collect();
                        for wid in &work_ids {
                            let mut ev = anvil_projects::WorkVerificationEvidence::new(
                                "artifact_producer",
                                format!("{} ({status})", prof.name),
                                truncate_chars(&summary, 320),
                                ev_status,
                            );
                            ev.observed_behavior = Some(format!(
                                "Packet {pkt_id}: status={status}, artifacts=[{}], technique={}",
                                art_ids.join(", "),
                                technique_used.as_deref().unwrap_or("unspecified")
                            ));
                            ev.recorded_by = Some(prof.id.clone());
                            let item_id = WorkItemId::new(wid.clone());
                            let _ = reg.record_verification_evidence(&cpid, &item_id, ev).await;
                            if matches!(
                                status.as_str(),
                                "blocked_env" | "failed" | "escalated_to_backing_project"
                            ) {
                                revert_unassigned_active_work_items(
                                    &rt,
                                    &cpid,
                                    std::slice::from_ref(wid),
                                    &format!(
                                        "{} [{status}]: {}",
                                        prof.name,
                                        truncate_chars(&summary, 220)
                                    ),
                                )
                                .await;
                            }
                        }
                    }

                    let mut client_delivered = false;
                    if auto_dock_client_signal && !docked_flag.swap(true, Ordering::SeqCst) {
                        let client_md = render_client_delivery_markdown(
                            &pkt_id,
                            &prof,
                            &status,
                            &summary,
                            technique_used.as_deref(),
                            &caveats,
                            &arts,
                            &work_ids,
                            &brief,
                        );
                        let sig = ProjectSignalPacket::new(
                            pkt_id.clone(),
                            cpid.clone(),
                            ProjectSignalSourceKind::ArtifactProducer,
                            prof.id.clone(),
                            format!("{} ({status})", prof.name),
                            format!("artifact_producer:{status}"),
                            client_md,
                        );
                        client_delivered = rt
                            .floor_tx()
                            .send(ProjectFloorTrigger::InternalSignal {
                                project_id: cpid.clone(),
                                signal: Box::new(sig),
                            })
                            .is_ok();
                    }

                    let mut debrief_delivered = false;
                    if let Some(ref backing) = bpid
                        && backing != &cpid
                        && (prof.auto_debrief_backing_project || escalate)
                    {
                        debrief_delivered = send_backing_debrief_signal(
                            &rt,
                            backing,
                            &cpid,
                            &pkt_id,
                            &prof,
                            &status,
                            &summary,
                            technique_used.as_deref(),
                            &what_worked_well,
                            &friction_and_improvements,
                            escalate,
                            escalation_brief.as_deref(),
                            &arts,
                            &brief,
                        );
                    }

                    if let Ok(mut slot) = submitted_ref.lock() {
                        *slot = Some(SubmittedProductionState {
                            status: status.clone(),
                            summary,
                            debrief_delivered,
                        });
                    }

                    Ok(ToolOutput::text(format!(
                        "Submitted production result `{pkt_id}` (status={status}, artifacts={}, client_docked={client_delivered}, backing_debrief_docked={debrief_delivered}).",
                        arts.len()
                    )))
                }
            },
        )) as Arc<dyn Tool>
    };

    let mut tools = vec![
        t_list_backing,
        t_read_backing,
        t_read_client_docs,
        t_run_cmd,
        t_inspect_frame,
        t_commit,
        t_ask_pm,
    ];
    if backing_pid_present {
        tools.push(t_improvement_note);
    }
    tools.push(t_submit);
    tools
}

#[allow(clippy::too_many_arguments)]
fn send_backing_debrief_signal(
    runtime: &AnvilRuntime,
    backing_pid: &ProjectId,
    client_pid: &ProjectId,
    packet_id: &str,
    profile: &AgentProfile,
    status: &str,
    summary: &str,
    technique_used: Option<&str>,
    what_worked_well: &[String],
    friction_and_improvements: &[String],
    escalate: bool,
    escalation_brief: Option<&str>,
    artifacts: &[ProjectArtifact],
    client_brief: &str,
) -> bool {
    let trigger_reason = if escalate {
        "artifact_producer:escalation"
    } else {
        "artifact_producer:debrief"
    };
    let debrief_id = format!("{packet_id}-debrief");
    let md = render_backing_debrief_markdown(
        packet_id,
        profile,
        client_pid,
        status,
        summary,
        technique_used,
        what_worked_well,
        friction_and_improvements,
        escalate,
        escalation_brief,
        artifacts,
        client_brief,
    );
    let label = if escalate {
        format!("{} · Escalation from {}", profile.name, client_pid)
    } else {
        format!("{} · Production Debrief ({})", profile.name, client_pid)
    };
    let sig = ProjectSignalPacket::new(
        debrief_id,
        backing_pid.clone(),
        ProjectSignalSourceKind::ArtifactProducer,
        profile.id.clone(),
        label,
        trigger_reason,
        md,
    );
    runtime
        .floor_tx()
        .send(ProjectFloorTrigger::InternalSignal {
            project_id: backing_pid.clone(),
            signal: Box::new(sig),
        })
        .is_ok()
}

#[allow(clippy::too_many_arguments)]
pub fn render_client_delivery_markdown(
    packet_id: &str,
    profile: &AgentProfile,
    status: &str,
    summary: &str,
    technique_used: Option<&str>,
    caveats: &[String],
    artifacts: &[ProjectArtifact],
    work_ids: &[String],
    brief: &str,
) -> String {
    let mut out = format!(
        "### Artifact Producer Delivery `{packet_id}` — `{}` ({}) · status=`{status}`\n\
         - **Summary:** {}\n\
         - **Original Brief:** {}\n",
        profile.id,
        profile.name,
        summary.trim(),
        truncate_chars(brief.trim(), 360)
    );
    if let Some(ref b) = profile.backing_project_id {
        out.push_str(&format!("- **Backing Capability Project:** `{b}`\n"));
    }
    if let Some(tech) = technique_used {
        out.push_str(&format!("- **Technique Used:** {tech}\n"));
    }
    if !work_ids.is_empty() {
        out.push_str(&format!("- **Linked Stack Work IDs:** [{}]\n", work_ids.join(", ")));
    }
    if !caveats.is_empty() {
        out.push_str("\n#### Caveats\n");
        for c in caveats {
            out.push_str(&format!("- {c}\n"));
        }
    }
    if !artifacts.is_empty() {
        out.push_str("\n#### Committed Project Artifacts (Ready to Publish in Chat)\n");
        let ids: Vec<String> = artifacts.iter().map(|a| format!("\"{}\"", a.id)).collect();
        for art in artifacts {
            let dur = art
                .duration_ms
                .map(|ms| format!(", {:.1}s", ms as f64 / 1000.0))
                .unwrap_or_default();
            out.push_str(&format!(
                "- `{}` — **{}** (`{}`, {} bytes{dur}, retention=`{}`)\n",
                art.id,
                art.title,
                art.kind.as_str(),
                art.size_bytes,
                art.retention.policy_name(),
            ));
        }
        out.push_str(&format!(
            "- Quick publish call: `share_artifact(action=\"publish\", artifact_ids=[{}])`\n",
            ids.join(", ")
        ));
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn render_backing_debrief_markdown(
    packet_id: &str,
    profile: &AgentProfile,
    client_pid: &ProjectId,
    status: &str,
    summary: &str,
    technique_used: Option<&str>,
    what_worked_well: &[String],
    friction_and_improvements: &[String],
    escalate: bool,
    escalation_brief: Option<&str>,
    artifacts: &[ProjectArtifact],
    client_brief: &str,
) -> String {
    let heading = if escalate {
        format!(
            "### Heavy Production / Recipe Escalation `{packet_id}` from `{}` (client=`{client_pid}`)",
            profile.id
        )
    } else {
        format!(
            "### Production Debrief `{packet_id}` from `{}` (client=`{client_pid}`, status=`{status}`)",
            profile.id
        )
    };
    let mut out = format!(
        "{heading}\n\
         - **Client Brief:** {}\n\
         - **Outcome Summary:** {}\n",
        truncate_chars(client_brief.trim(), 320),
        summary.trim()
    );
    if let Some(tech) = technique_used {
        out.push_str(&format!("- **Technique Chosen:** {tech}\n"));
    }
    if !artifacts.is_empty() {
        let desc: Vec<String> = artifacts
            .iter()
            .map(|a| {
                let dur = a
                    .duration_ms
                    .map(|ms| format!(", {:.1}s", ms as f64 / 1000.0))
                    .unwrap_or_default();
                format!("`{}` ({}, {} bytes{dur})", a.id, a.kind.as_str(), a.size_bytes)
            })
            .collect();
        out.push_str(&format!("- **Delivered Artifacts:** {}\n", desc.join("; ")));
    }
    if !what_worked_well.is_empty() {
        out.push_str("\n#### What Worked Well (Repeatable Wins)\n");
        for item in what_worked_well {
            out.push_str(&format!("- {item}\n"));
        }
    }
    if !friction_and_improvements.is_empty() {
        out.push_str("\n#### Friction & Candidate Reusable Upgrades\n");
        for item in friction_and_improvements {
            out.push_str(&format!("- {item}\n"));
        }
    }
    if let Some(esc) = escalation_brief {
        out.push_str(&format!("\n#### Escalation Scope Requested\n{esc}\n"));
    }
    out
}

pub fn render_artifact_user_feedback_markdown(
    signal_id: &str,
    artifact: &ProjectArtifact,
    rating: &str,
    notes: Option<&str>,
) -> String {
    let dur = artifact
        .duration_ms
        .map(|ms| format!(" ({:.1}s)", ms as f64 / 1000.0))
        .unwrap_or_default();
    let mut out = format!(
        "### User Quality & Taste Feedback `{signal_id}` — rating=`{rating}`\n\
         - **Client Project:** `{}`\n\
         - **Artifact:** `{}` — **{}** (`{}`{dur})\n\
         - **Producer / Source:** `{}` (`{}`)\n",
        artifact.project_id,
        artifact.id,
        artifact.title,
        artifact.kind.as_str(),
        artifact.source_kind.as_str(),
        artifact.source_id.as_deref().unwrap_or("unspecified"),
    );
    if let Some(ref cap) = artifact.caption {
        out.push_str(&format!("- **Artifact Caption:** {cap}\n"));
    }
    if let Some(n) = notes {
        out.push_str(&format!("\n#### User Feedback Notes\n{n}\n"));
    }
    out.push_str(
        "\n#### Action For Backing Project PM\n\
         Record what worked well and what did not in `taste-and-feedback.md` (and `golden-paths.md` when a technique should be promoted or demoted) so every future Artifact Producer run incorporates this exact user taste automatically. Queue code/template/CLI upgrades ONLY when a clear repeatable improvement is warranted.\n",
    );
    out
}

#[allow(clippy::too_many_arguments)]
pub fn render_backing_improvement_note_markdown(
    note_id: &str,
    profile: &AgentProfile,
    client_pid: &ProjectId,
    title: &str,
    category: &str,
    priority: &str,
    observation: &str,
    proposed_improvement: &str,
) -> String {
    format!(
        "### Proactive Suite Improvement Opportunity `{note_id}` from `{}` (while producing for `{client_pid}`)\n\
         - **Title:** {title}\n\
         - **Category:** `{category}` · **Priority:** `{priority}`\n\
         - **Client Project Context:** `{client_pid}`\n\n\
         #### What Was Observed\n{observation}\n\n\
         #### Proposed Reusable Suite Improvement\n{proposed_improvement}\n\n\
         #### Action For Backing Suite PM\n\
         Evaluate whether this should be recorded in `golden-paths.md`/`taste-and-feedback.md` and/or queued as a concrete reusable improvement todo (`add_todo` + `feed_builder`) so future productions across all projects benefit automatically.\n",
        profile.id
    )
}

/// Strict boundary guard for `run_production_command`: forbids git write mutations, source
/// auto-formatters, destructive root removals, and writes/in-place edits targeting the read-only
/// client or backing repositories while allowing full script/capture/render work (including
/// staging-local `sed -i`) inside the isolated writable `$ANVIL_ARTIFACT_STAGING_DIR`.
pub fn validate_producer_command(
    raw: &str,
    client_workspace: Option<&Path>,
    backing_workspace: Option<&Path>,
) -> std::result::Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("run_production_command requires a non-empty `command`".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    const FORBIDDEN_PATTERNS: &[(&str, &str)] = &[
        ("git commit", "git commit is forbidden for Artifact Producer"),
        ("git push", "git push is forbidden for Artifact Producer"),
        ("git reset", "git reset is forbidden for Artifact Producer"),
        ("git checkout", "git checkout is forbidden for Artifact Producer"),
        ("git apply", "git apply is forbidden for Artifact Producer"),
        ("git rebase", "git rebase is forbidden for Artifact Producer"),
        ("git merge", "git merge is forbidden for Artifact Producer"),
        ("rm -rf /", "destructive rm -rf is forbidden"),
        ("rm -rf .", "destructive rm -rf is forbidden"),
        ("cargo fmt", "source formatting/editing is forbidden for Artifact Producer"),
        ("cargo fix", "source auto-fixing is forbidden for Artifact Producer"),
    ];
    for (needle, reason) in FORBIDDEN_PATTERNS {
        if lower.contains(needle) {
            return Err(format!("Artifact Producer read-only workspace policy: {reason}"));
        }
    }

    let mut protected_refs: Vec<(String, String)> = vec![
        ("$anvil_client_workspace".to_string(), "client workspace".to_string()),
        ("${anvil_client_workspace}".to_string(), "client workspace".to_string()),
        ("$anvil_backing_workspace".to_string(), "backing workspace".to_string()),
        ("${anvil_backing_workspace}".to_string(), "backing workspace".to_string()),
    ];
    if let Some(ws) = client_workspace {
        let s = ws.to_string_lossy().trim().to_ascii_lowercase();
        if !s.is_empty() {
            protected_refs.push((s, format!("client workspace `{}`", ws.display())));
        }
    }
    if let Some(ws) = backing_workspace {
        let s = ws.to_string_lossy().trim().to_ascii_lowercase();
        if !s.is_empty() {
            protected_refs.push((s, format!("backing workspace `{}`", ws.display())));
        }
    }

    let has_in_place_edit = lower.contains("sed -i")
        || lower.contains("perl -i")
        || lower.contains("perl -pi");

    for (target_ref, label) in &protected_refs {
        if !lower.contains(target_ref) {
            continue;
        }
        if has_in_place_edit {
            return Err(format!(
                "Artifact Producer read-only workspace policy: refusing in-place edit (sed/perl -i) referencing read-only {label}"
            ));
        }
        for pat in [
            format!("> {target_ref}"),
            format!(">{target_ref}"),
            format!(">> {target_ref}"),
            format!(">>{target_ref}"),
            format!("> \"{target_ref}"),
            format!(">\"{target_ref}"),
            format!(">> \"{target_ref}"),
            format!(">>\"{target_ref}"),
            format!("tee {target_ref}"),
            format!("tee \"{target_ref}"),
            format!("rm -rf {target_ref}"),
            format!("rm -rf \"{target_ref}"),
            format!("rm -f {target_ref}"),
            format!("rm -f \"{target_ref}"),
        ] {
            if lower.contains(&pat) {
                return Err(format!(
                    "Artifact Producer read-only workspace policy: refusing command that appears to write or delete inside read-only {label}"
                ));
            }
        }
    }
    Ok(())
}

fn resolve_safe_rel_path(root: &Path, rel: &str) -> std::result::Result<PathBuf, String> {
    let trimmed = rel.trim().replace('\\', "/");
    let rel_path = Path::new(&trimmed);
    if trimmed.is_empty() || rel_path.is_absolute() {
        return Err("path must be a non-empty path relative to the workspace".to_string());
    }
    for comp in rel_path.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err("path traversal outside workspace root is not allowed".to_string());
        }
    }
    Ok(root.join(rel_path))
}

fn resolve_staging_or_abs_path(staging_dir: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw.trim());
    if p.is_absolute() {
        p
    } else {
        staging_dir.join(p)
    }
}

async fn probe_video_stream_json(path: &Path) -> Option<Value> {
    let ffprobe_bin = find_binary("ffprobe")?;
    let mut cmd = tokio::process::Command::new(&ffprobe_bin);
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=codec_name,width,height,r_frame_rate,nb_frames:format=duration,size",
        "-of",
        "json",
    ])
    .arg(path);
    let out = crate::process_util::run_bounded_command_capture(
        &mut cmd,
        "ffprobe video stream",
        Duration::from_secs(15),
        64 * 1024,
        None,
    )
    .await
    .ok()?;
    if !out.success {
        return None;
    }
    serde_json::from_str(&out.stdout).ok()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_projects::{AgentKind, AgentOrigin, Project};

    #[test]
    fn producer_command_guard_blocks_client_repo_writes_and_allows_staging() {
        let client_ws = Path::new("/home/user/workspaces/world-economy");
        let backing_ws = Path::new("/home/user/workspaces/hazy-media-suite");
        assert!(
            validate_producer_command(
                "node tour.js record && ffmpeg -i raw.webm out.mp4",
                Some(client_ws),
                Some(backing_ws),
            )
            .is_ok()
        );
        // Staging-local script edits (`sed -i`) are allowed inside `$ANVIL_ARTIFACT_STAGING_DIR`!
        assert!(
            validate_producer_command(
                "sed -i 's/foo/bar/' capture.mjs && node capture.mjs",
                Some(client_ws),
                Some(backing_ws),
            )
            .is_ok()
        );
        let git_err = validate_producer_command("git commit -m hack", Some(client_ws), Some(backing_ws))
            .expect_err("must block git commit");
        assert!(git_err.contains("Artifact Producer"));
        assert!(!git_err.contains("Human Trier"));
        assert!(
            validate_producer_command(
                "echo bad > /home/user/workspaces/world-economy/index.html",
                Some(client_ws),
                Some(backing_ws),
            )
            .is_err()
        );
        assert!(
            validate_producer_command(
                "sed -i 's/a/b/' \"$ANVIL_CLIENT_WORKSPACE/README.md\"",
                Some(client_ws),
                Some(backing_ws),
            )
            .is_err()
        );
        assert!(
            validate_producer_command(
                "echo bad >> \"$ANVIL_BACKING_WORKSPACE/workflows/motion-design.md\"",
                Some(client_ws),
                Some(backing_ws),
            )
            .is_err()
        );

        let backing_note = ProjectSignalPacket::new(
            "imp-1",
            ProjectId::new("hazy-media-suite"),
            ProjectSignalSourceKind::ArtifactProducer,
            "videographer",
            "Videographer · Improvement Note",
            "artifact_producer:improvement_note",
            "test",
        );
        assert!(backing_note.allows_delivery_while_builder_paused());
        let sched_ping = ProjectSignalPacket::new(
            "sched-1",
            ProjectId::new("hazy-media-suite"),
            ProjectSignalSourceKind::Scheduler,
            "task-1",
            "Scheduler",
            "scheduled_interval",
            "test",
        );
        assert!(!sched_ping.allows_delivery_while_builder_paused());
    }

    #[tokio::test]
    async fn dispatch_artifact_feedback_routes_to_backing_project_pm_dock() {
        use anvil_categorizer::{
            ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
        };

        struct CaptureSignalsOrganizer {
            captured: Arc<StdMutex<Vec<(String, ProjectSignalSourceKind, String, String)>>>,
        }
        #[async_trait]
        impl ProjectStackOrganizer for CaptureSignalsOrganizer {
            async fn organize(
                &self,
                _req: ProjectOrganizeRequest,
                _registry: &anvil_projects::ProjectRegistry,
                _events: &broadcast::Sender<CategorizerEvent>,
            ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
                Ok(ProjectOrganizerOutput {
                    summary: "ok".into(),
                    model: None,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    uncached_input_tokens: 0,
                    tool_calls_executed: 0,
                    mutated_stack: false,
                    published_to_outbound: false,
                    accepted_receipt_hint: None,
                    context_report_json: None,
                })
            }

            async fn handle_trigger(
                &self,
                trigger: ProjectFloorTrigger,
                _registry: &anvil_projects::ProjectRegistry,
                _events: &broadcast::Sender<CategorizerEvent>,
            ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
                if let ProjectFloorTrigger::InternalSignal { project_id, signal } = trigger {
                    self.captured.lock().unwrap().push((
                        project_id.to_string(),
                        signal.source_kind,
                        signal.trigger_reason,
                        signal.summary,
                    ));
                }
                Ok(None)
            }
        }

        let tmp = std::env::temp_dir().join(format!(
            "anvil-producer-fb-test-{}",
            Uuid::new_v4().simple()
        ));
        let captured = Arc::new(StdMutex::new(Vec::new()));
        let runtime = AnvilRuntime::start_with_overrides(
            crate::runtime::AnvilRuntimeConfig {
                data_dir: Some(tmp.clone()),
                node_id: Some("node-prod-fb-test".into()),
                node_label: Some("test-host".into()),
                enable_live_llm: false,
                ..crate::runtime::AnvilRuntimeConfig::default()
            },
            crate::runtime::AnvilRuntimeOverrides {
                organizer: Some(Arc::new(CaptureSignalsOrganizer {
                    captured: Arc::clone(&captured),
                })),
                ..crate::runtime::AnvilRuntimeOverrides::default()
            },
        )
        .await
        .unwrap();
        let reg = runtime.registry();

        let client_pid = ProjectId::new("world-economy");
        let backing_pid = ProjectId::new("hazy-media-suite");
        reg.register_project(Project::new(client_pid.clone(), "World Economy"))
            .await
            .unwrap();
        reg.register_project(Project::new(backing_pid.clone(), "Hazy Media Suite"))
            .await
            .unwrap();

        let videographer = AgentProfile::new_global(
            "videographer",
            "Videographer",
            "Produces polished app walkthroughs and videos backed by Hazy Media Suite.",
            "Pick the best-looking technique incorporating user feedback.",
        )
        .with_origin(AgentOrigin::Operator, None)
        .with_agent_kind(AgentKind::ArtifactProducer)
        .with_backing_project(Some("hazy-media-suite".into()), true);
        reg.upsert_agent_profile(videographer).await.unwrap();

        let art = runtime
            .artifact_store()
            .ingest_bytes(
                &reg,
                b"fake-mp4-bytes",
                "mp4",
                Some("video/mp4"),
                NewArtifactInput {
                    project_id: client_pid.clone(),
                    title: "World Economy Walkthrough".into(),
                    caption: Some("Globe + TSMC".into()),
                    source_kind: ArtifactSourceKind::ArtifactProducer,
                    source_id: Some("videographer".into()),
                    backing_project_id: Some("hazy-media-suite".into()),
                    work_item_id: Some("wi-12".into()),
                    requested_by_user: true,
                    retention_override: None,
                    duration_ms: Some(59_000),
                },
            )
            .await
            .unwrap();

        let msg = dispatch_artifact_feedback(
            &runtime,
            ProjectArtifactFeedbackRequest {
                project_id: client_pid.clone(),
                artifact_id: art.id.clone(),
                rating: "worked_well".into(),
                notes: Some("Loved the Taiwan zoom; end on the full globe next time.".into()),
                backing_project_id: None,
            },
        )
        .await
        .unwrap();
        assert!(msg.contains("hazy-media-suite"), "unexpected msg: {msg}");
        assert!(msg.contains("delivered=true"), "unexpected msg: {msg}");

        let md = render_artifact_user_feedback_markdown(
            "art-fb-test",
            &art,
            "worked_well",
            Some("Loved the Taiwan zoom; end on the full globe next time."),
        );
        assert!(md.contains("worked_well"));
        assert!(md.contains("Taiwan zoom"));
        assert!(md.contains("taste-and-feedback.md"));

        // Also verify fallback resolution for legacy artifacts without explicit backing_project_id
        let legacy_art = runtime
            .artifact_store()
            .ingest_bytes(
                &reg,
                b"legacy-mp4-bytes",
                "mp4",
                Some("video/mp4"),
                NewArtifactInput {
                    project_id: client_pid.clone(),
                    title: "Legacy Walkthrough".into(),
                    caption: None,
                    source_kind: ArtifactSourceKind::ProjectManager,
                    source_id: Some("pm:world-economy".into()),
                    backing_project_id: None,
                    work_item_id: None,
                    requested_by_user: true,
                    retention_override: None,
                    duration_ms: None,
                },
            )
            .await
            .unwrap();
        let fallback_msg = dispatch_artifact_feedback(
            &runtime,
            ProjectArtifactFeedbackRequest {
                project_id: client_pid.clone(),
                artifact_id: legacy_art.id.clone(),
                rating: "needs_work".into(),
                notes: Some("Reset globe at the end".into()),
                backing_project_id: None,
            },
        )
        .await
        .unwrap();
        assert!(fallback_msg.contains("hazy-media-suite"));
        assert!(fallback_msg.contains("delivered=true"));

        tokio::time::sleep(Duration::from_millis(120)).await;
        let received = captured.lock().unwrap().clone();
        assert_eq!(received.len(), 2, "expected both feedback packets delivered: {received:?}");
        assert_eq!(received[0].0, "hazy-media-suite");
        assert_eq!(received[0].1, ProjectSignalSourceKind::ArtifactProducer);
        assert_eq!(received[0].2, "artifact_producer:user_feedback");
        assert!(received[0].3.contains("Taiwan zoom"));
        assert_eq!(received[1].0, "hazy-media-suite");
        assert!(received[1].3.contains("Reset globe at the end"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn producer_refuses_self_filming_enforces_per_project_isolation_and_sends_improvement_notes()
    {
        use anvil_categorizer::{
            ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
        };
        use anvil_projects::{
            AgentKind, AgentOrigin, ComposableContext, Project, ProjectAgentTuning,
        };
        use anvil_tools::{ContextKind, ContextScope, ContextTarget};

        struct ScriptedProducerModel {
            recorded: Arc<StdMutex<Vec<ModelRequest>>>,
            responses: Arc<StdMutex<std::collections::VecDeque<ModelResponse>>>,
        }
        #[async_trait]
        impl Model for ScriptedProducerModel {
            fn name(&self) -> &str {
                "mock-model"
            }
            async fn complete(
                &self,
                request: ModelRequest,
                _ctx: &RunContext,
            ) -> harness::Result<ModelResponse> {
                self.recorded.lock().unwrap().push(request);
                Ok(self
                    .responses
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| ModelResponse::text("Done.")))
            }
        }

        struct CaptureSignalsOrganizer {
            captured: Arc<StdMutex<Vec<(String, String, String)>>>,
        }
        #[async_trait]
        impl ProjectStackOrganizer for CaptureSignalsOrganizer {
            async fn organize(
                &self,
                _req: ProjectOrganizeRequest,
                _registry: &anvil_projects::ProjectRegistry,
                _events: &broadcast::Sender<CategorizerEvent>,
            ) -> anvil_categorizer::Result<ProjectOrganizerOutput> {
                Ok(ProjectOrganizerOutput {
                    summary: "ok".into(),
                    model: None,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    uncached_input_tokens: 0,
                    tool_calls_executed: 0,
                    mutated_stack: false,
                    published_to_outbound: false,
                    accepted_receipt_hint: None,
                    context_report_json: None,
                })
            }

            async fn handle_trigger(
                &self,
                trigger: ProjectFloorTrigger,
                _registry: &anvil_projects::ProjectRegistry,
                _events: &broadcast::Sender<CategorizerEvent>,
            ) -> anvil_categorizer::Result<Option<ProjectOrganizerOutput>> {
                if let ProjectFloorTrigger::InternalSignal { project_id, signal } = trigger {
                    self.captured.lock().unwrap().push((
                        project_id.to_string(),
                        signal.trigger_reason,
                        signal.summary,
                    ));
                }
                Ok(None)
            }
        }

        let tmp = std::env::temp_dir().join(format!(
            "anvil-artifact-producer-iso-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let captured: Arc<StdMutex<Vec<(String, String, String)>>> =
            Arc::new(StdMutex::new(Vec::new()));

        let runtime = AnvilRuntime::start_with_overrides(
            crate::runtime::AnvilRuntimeConfig {
                data_dir: Some(tmp.clone()),
                node_id: Some("node-prod-iso-test".into()),
                node_label: Some("test-host".into()),
                enable_live_llm: false,
                ..crate::runtime::AnvilRuntimeConfig::default()
            },
            crate::runtime::AnvilRuntimeOverrides {
                organizer: Some(Arc::new(CaptureSignalsOrganizer {
                    captured: Arc::clone(&captured),
                })),
                ..crate::runtime::AnvilRuntimeOverrides::default()
            },
        )
        .await
        .unwrap();
        let reg = runtime.registry();

        let proj_a = ProjectId::new("project-alpha");
        let proj_b = ProjectId::new("project-beta");
        let backing_pid = ProjectId::new("hazy-media-suite");
        reg.register_project(Project::new(proj_a.clone(), "Project Alpha"))
            .await
            .unwrap();
        reg.register_project(Project::new(proj_b.clone(), "Project Beta"))
            .await
            .unwrap();
        reg.register_project(Project::new(backing_pid.clone(), "Hazy Media Suite"))
            .await
            .unwrap();

        let videographer = AgentProfile::new_global(
            "videographer",
            "Videographer",
            "Unified house-style producer.",
            "Apply unified pacing and polish.",
        )
        .with_origin(AgentOrigin::Builtin, None)
        .with_agent_kind(AgentKind::ArtifactProducer)
        .with_backing_project(Some("hazy-media-suite".into()), true);
        reg.upsert_agent_profile(videographer.clone()).await.unwrap();

        // Add strictly scoped Composable Contexts + per-project tunings for Alpha vs Beta.
        reg.upsert_composable_context(
            ComposableContext::new(
                "alpha-rec-ctx",
                "Alpha Recording Rules",
                ContextKind::Guidance,
                "ALPHA_ONLY_DARK_16X9",
            )
            .with_scope(ContextScope::Projects)
            .with_targets([ContextTarget::ArtifactProducer])
            .with_bound_projects(["project-alpha"]),
        )
        .await
        .unwrap();
        reg.upsert_composable_context(
            ComposableContext::new(
                "beta-rec-ctx",
                "Beta Recording Rules",
                ContextKind::Guidance,
                "BETA_ONLY_PORTRAIT_LIGHT",
            )
            .with_scope(ContextScope::Projects)
            .with_targets([ContextTarget::ArtifactProducer])
            .with_bound_projects(["project-beta"]),
        )
        .await
        .unwrap();
        reg.update_project_context_config(
            &proj_a,
            None,
            None,
            None,
            None,
            Some("http://127.0.0.1:4101".into()),
            Some("npm run dev -- --port 4101".into()),
            Some(std::collections::BTreeMap::from([(
                "videographer".to_string(),
                ProjectAgentTuning {
                    instructions: Some("ALPHA_TUNING_HIDE_DEBUG_HUD".into()),
                    ..Default::default()
                },
            )])),
        )
        .await
        .unwrap();
        reg.update_project_context_config(
            &proj_b,
            None,
            None,
            None,
            None,
            Some("http://127.0.0.1:4202".into()),
            None,
            Some(std::collections::BTreeMap::from([(
                "videographer".to_string(),
                ProjectAgentTuning {
                    instructions: Some("BETA_TUNING_ONLY".into()),
                    disabled: true,
                    ..Default::default()
                },
            )])),
        )
        .await
        .unwrap();

        let (ev_tx, _ev_rx) = broadcast::channel(64);

        // 1. Backing suite (`hazy-media-suite`) refuses to film itself!
        let self_err = run_artifact_producer_once(
            runtime.clone(),
            None,
            videographer.clone(),
            ProjectArtifactProducerRequest {
                project_id: backing_pid.clone(),
                profile_id: "videographer".into(),
                directive: "Film hazy-media-suite".into(),
                target_url: None,
                launch_hint: None,
                target_node: None,
                work_ids: Vec::new(),
                requested_by_user: true,
                harness_override: None,
                model_override: None,
                delivery_mode: "sync".into(),
            },
            "pkt-self".into(),
            false,
            ev_tx.clone(),
        )
        .await
        .unwrap_err();
        assert!(
            self_err.contains("backing capability suite"),
            "expected self-filming guard error, got: {self_err}"
        );

        // 2. Project Beta disabled `videographer` in per-project tuning -> cleanly rejected!
        let beta_err = run_artifact_producer_once(
            runtime.clone(),
            None,
            videographer.clone(),
            ProjectArtifactProducerRequest {
                project_id: proj_b.clone(),
                profile_id: "videographer".into(),
                directive: "Film beta".into(),
                target_url: None,
                launch_hint: None,
                target_node: None,
                work_ids: Vec::new(),
                requested_by_user: true,
                harness_override: None,
                model_override: None,
                delivery_mode: "sync".into(),
            },
            "pkt-beta".into(),
            false,
            ev_tx.clone(),
        )
        .await
        .unwrap_err();
        assert!(
            beta_err.contains("disabled for project `project-beta`"),
            "expected per-project disable error, got: {beta_err}"
        );

        // 3. Project Alpha runs with strictly isolated context + tuning AND proactively calls
        //    `send_backing_improvement_note` -> delivers `artifact_producer:improvement_note` to `hazy-media-suite`!
        let recorded_reqs: Arc<StdMutex<Vec<ModelRequest>>> = Arc::new(StdMutex::new(Vec::new()));
        let scripted_responses = Arc::new(StdMutex::new(std::collections::VecDeque::from(vec![
            ModelResponse::tool_calls(
                "",
                vec![ToolCall {
                    id: "tc_imp_1".into(),
                    name: "send_backing_improvement_note".into(),
                    arguments: json!({
                        "title": "Add reusable WebGL warmup + steady-fps Playwright preset",
                        "category": "reusable_recipe",
                        "observation": "Had to hand-roll a 2s canvas readiness check before recording.",
                        "proposed_improvement": "Add a `--wait-canvas-ready` flag to hazy-media capture helper.",
                        "priority": "high"
                    }),
                }],
            ),
            ModelResponse::tool_calls(
                "",
                vec![ToolCall {
                    id: "tc_sub_1".into(),
                    name: "submit_production_result".into(),
                    arguments: json!({
                        "status": "delivered",
                        "summary": "Captured Alpha demo cleanly.",
                        "technique_used": "playwright-16x9",
                        "what_worked_well": ["Crisp dark mode framing"],
                        "friction_and_improvements": ["Canvas readiness helper needed"]
                    }),
                }],
            ),
            ModelResponse::text("Done."),
        ])));
        let mock = ScriptedProducerModel {
            recorded: Arc::clone(&recorded_reqs),
            responses: scripted_responses,
        };
        let fallback = FallbackModel::new(vec![FallbackTier::new("mock", Arc::new(mock))]).unwrap();
        let model_reg = BuildingModelRegistry::new(fallback, "mock-model");

        let report = run_artifact_producer_once(
            runtime.clone(),
            Some(model_reg),
            videographer.clone(),
            ProjectArtifactProducerRequest {
                project_id: proj_a.clone(),
                profile_id: "videographer".into(),
                directive: "Make a clean product teaser.".into(),
                target_url: None,
                launch_hint: None,
                target_node: None,
                work_ids: Vec::new(),
                requested_by_user: true,
                harness_override: None,
                model_override: None,
                delivery_mode: "sync".into(),
            },
            "pkt-alpha".into(),
            true,
            ev_tx,
        )
        .await
        .unwrap();
        assert_eq!(report.status, "delivered");

        // Verify exact prompt isolation: Alpha saw Alpha's context, tuning, and URL — ZERO Beta bleed!
        let reqs = recorded_reqs.lock().unwrap().clone();
        assert!(!reqs.is_empty());
        let first_sys = reqs[0].system_prompt.as_deref().unwrap_or("");
        assert!(first_sys.contains("ALPHA_ONLY_DARK_16X9"));
        assert!(first_sys.contains("ALPHA_TUNING_HIDE_DEBUG_HUD"));
        assert!(!first_sys.contains("BETA_ONLY_PORTRAIT_LIGHT"));
        assert!(!first_sys.contains("BETA_TUNING_ONLY"));
        let first_user = format!("{:?}", reqs[0].messages);
        assert!(first_user.contains("http://127.0.0.1:4101"));
        assert!(first_user.contains("npm run dev -- --port 4101"));
        assert!(!first_user.contains("4202"));

        tokio::time::sleep(Duration::from_millis(120)).await;
        let signals = captured.lock().unwrap().clone();
        assert!(
            signals.iter().any(|(pid, reason, body)| {
                pid == "hazy-media-suite"
                    && reason == "artifact_producer:improvement_note"
                    && body.contains("--wait-canvas-ready")
            }),
            "expected proactive improvement_note docked at hazy-media-suite, got: {signals:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn artifact_producer_fails_fast_on_missing_project_and_stale_local_workspace() {
        use anvil_projects::{AgentKind, AgentOrigin, Project, WorkspaceBinding};

        let tmp = std::env::temp_dir().join(format!(
            "anvil-artifact-producer-ws-guard-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let stale_ws = tmp.join("missing-client-repo");

        let runtime = AnvilRuntime::start_with_overrides(
            crate::runtime::AnvilRuntimeConfig {
                data_dir: Some(tmp.clone()),
                node_id: Some("node-prod-ws-guard".into()),
                node_label: Some("prod-host".into()),
                enable_live_llm: false,
                ..crate::runtime::AnvilRuntimeConfig::default()
            },
            crate::runtime::AnvilRuntimeOverrides::default(),
        )
        .await
        .unwrap();
        let reg = runtime.registry();
        reg.register_project(
            Project::new("stale-client", "Stale Client").with_workspace(
                WorkspaceBinding::local(stale_ws.to_string_lossy().to_string())
                    .with_git_verified(true),
            ),
        )
        .await
        .unwrap();

        let producer = AgentProfile::new_global(
            "videographer",
            "Videographer",
            "Artifact producer",
            "Record demo.",
        )
        .with_origin(AgentOrigin::Builtin, None)
        .with_agent_kind(AgentKind::ArtifactProducer);
        let (ev_tx, _ev_rx) = broadcast::channel(32);

        let missing_err = run_artifact_producer_once(
            runtime.clone(),
            None,
            producer.clone(),
            ProjectArtifactProducerRequest {
                project_id: ProjectId::new("ghost-client"),
                profile_id: "videographer".into(),
                directive: "Record demo".into(),
                target_url: None,
                launch_hint: None,
                target_node: None,
                work_ids: Vec::new(),
                requested_by_user: true,
                harness_override: None,
                model_override: None,
                delivery_mode: "sync".into(),
            },
            "pkt-missing".into(),
            false,
            ev_tx.clone(),
        )
        .await
        .unwrap_err();
        assert!(missing_err.contains("ghost-client"), "unexpected err: {missing_err}");
        assert!(missing_err.contains("not registered"), "unexpected err: {missing_err}");

        let stale_err = run_artifact_producer_once(
            runtime.clone(),
            None,
            producer,
            ProjectArtifactProducerRequest {
                project_id: ProjectId::new("stale-client"),
                profile_id: "videographer".into(),
                directive: "Record demo".into(),
                target_url: None,
                launch_hint: None,
                target_node: None,
                work_ids: Vec::new(),
                requested_by_user: true,
                harness_override: None,
                model_override: None,
                delivery_mode: "sync".into(),
            },
            "pkt-stale".into(),
            false,
            ev_tx,
        )
        .await
        .unwrap_err();
        assert!(stale_err.contains("stale-client"), "unexpected err: {stale_err}");
        assert!(
            stale_err.contains(&stale_ws.to_string_lossy().to_string()),
            "unexpected err: {stale_err}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn phase2_artifact_producer_native_stamps_target_harness_none() {
        use anvil_categorizer::CategorizerEvent;
        use anvil_projects::{AgentKind, AgentOrigin, HarnessKind, Project, WorkspaceBinding};
        use harness::types::{ModelRequest, ModelResponse, Role, ToolCall};
        use harness::Model;

        struct DoneModel;
        #[async_trait]
        impl Model for DoneModel {
            fn name(&self) -> &str {
                "done-producer-model"
            }
            async fn complete(
                &self,
                req: ModelRequest,
                _ctx: &RunContext,
            ) -> harness::Result<ModelResponse> {
                let already_called = req.messages.iter().any(|m| m.role == Role::Tool);
                if !already_called {
                    Ok(ModelResponse::tool_calls(
                        "",
                        vec![ToolCall {
                            id: "tc_done".into(),
                            name: "submit_production_result".into(),
                            arguments: json!({
                                "status": "delivered",
                                "summary": "Native producer delivered.",
                                "technique_used": "native",
                                "what_worked_well": [],
                                "friction_and_improvements": []
                            }),
                        }],
                    ))
                } else {
                    Ok(ModelResponse::text("Done."))
                }
            }
        }

        let tmp = std::env::temp_dir().join(format!(
            "anvil-ap-native-harness-{}",
            Uuid::new_v4().simple()
        ));
        let ws = tmp.join("client-ws");
        std::fs::create_dir_all(&ws).unwrap();

        let runtime = AnvilRuntime::start_with_overrides(
            crate::runtime::AnvilRuntimeConfig {
                data_dir: Some(tmp.join("data")),
                enable_live_llm: false,
                ..crate::runtime::AnvilRuntimeConfig::default()
            },
            crate::runtime::AnvilRuntimeOverrides::default(),
        )
        .await
        .unwrap();
        let pid = ProjectId::new("ap-native-proj");
        runtime
            .registry()
            .register_project(
                Project::new(pid.clone(), "AP Native").with_workspace(
                    WorkspaceBinding::local(ws.to_string_lossy().to_string())
                        .with_git_verified(true),
                ),
            )
            .await
            .unwrap();

        let mut producer = AgentProfile::new_global(
            "videographer",
            "Videographer",
            "Artifact producer",
            "Record demo.",
        )
        .with_origin(AgentOrigin::Builtin, None)
        .with_agent_kind(AgentKind::ArtifactProducer);
        producer.harness = Some(HarnessKind::Claude);

        let fallback =
            FallbackModel::new(vec![FallbackTier::new("mock", Arc::new(DoneModel))]).unwrap();
        let model_reg = BuildingModelRegistry::new(fallback, "mock-model");
        let (ev_tx, mut ev_rx) = broadcast::channel(64);

        // H-5: External harness_override (`codex`) or un-overridden external profile.harness (`claude`)
        // MUST be explicitly rejected instead of silently running natively.
        let ext_override_err = run_artifact_producer_once(
            runtime.clone(),
            Some(model_reg.clone()),
            producer.clone(),
            ProjectArtifactProducerRequest {
                project_id: pid.clone(),
                profile_id: "videographer".into(),
                directive: "Record demo.".into(),
                target_url: None,
                launch_hint: None,
                target_node: None,
                work_ids: Vec::new(),
                requested_by_user: true,
                harness_override: Some("codex".into()),
                model_override: None,
                delivery_mode: "sync".into(),
            },
            "pkt-ext-harness".into(),
            false,
            ev_tx.clone(),
        )
        .await
        .unwrap_err();
        assert!(
            ext_override_err.contains("only supports native") && ext_override_err.contains("codex"),
            "unexpected error: {ext_override_err}"
        );

        let profile_ext_err = run_artifact_producer_once(
            runtime.clone(),
            Some(model_reg.clone()),
            producer.clone(),
            ProjectArtifactProducerRequest {
                project_id: pid.clone(),
                profile_id: "videographer".into(),
                directive: "Record demo.".into(),
                target_url: None,
                launch_hint: None,
                target_node: None,
                work_ids: Vec::new(),
                requested_by_user: true,
                harness_override: None,
                model_override: None,
                delivery_mode: "sync".into(),
            },
            "pkt-prof-ext-harness".into(),
            false,
            ev_tx.clone(),
        )
        .await
        .unwrap_err();
        assert!(
            profile_ext_err.contains("only supports native") && profile_ext_err.contains("claude"),
            "unexpected error: {profile_ext_err}"
        );

        // Explicit `harness_override: Some("native")` overrides external profile.harness and runs
        // natively in-process with `target_harness: None` and `call_id: Some(...)`.
        let report = run_artifact_producer_once(
            runtime.clone(),
            Some(model_reg),
            producer,
            ProjectArtifactProducerRequest {
                project_id: pid,
                profile_id: "videographer".into(),
                directive: "Record demo.".into(),
                target_url: None,
                launch_hint: None,
                target_node: None,
                work_ids: Vec::new(),
                requested_by_user: true,
                harness_override: Some("native".into()),
                model_override: None,
                delivery_mode: "sync".into(),
            },
            "pkt-native-harness".into(),
            false,
            ev_tx,
        )
        .await
        .expect("producer run succeeds");
        assert_eq!(report.status, "delivered");

        let mut saw_updates = 0usize;
        while let Ok(ev) = ev_rx.try_recv() {
            if let CategorizerEvent::SpecialistAgentUpdated {
                target_harness,
                call_id,
                ..
            } = ev
            {
                saw_updates += 1;
                assert!(
                    target_harness.is_none(),
                    "native Artifact Producer MUST NOT stamp target_harness, got: {target_harness:?}"
                );
                assert!(call_id.is_some());
            }
        }
        assert!(saw_updates >= 2, "expected running + terminal SpecialistAgentUpdated events");

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn wi101_h1_m4_artifact_producer_work_item_rollback_and_error_span_closure() {
        use anvil_categorizer::CategorizerEvent;
        use anvil_projects::{AgentKind, AgentOrigin, NewWorkItem, Project, WorkspaceBinding};
        use harness::types::{ModelRequest, ModelResponse, Role, ToolCall};
        use harness::Model;

        struct FailingModel;
        #[async_trait]
        impl Model for FailingModel {
            fn name(&self) -> &str {
                "failing-producer-model"
            }
            async fn complete(
                &self,
                _req: ModelRequest,
                _ctx: &RunContext,
            ) -> harness::Result<ModelResponse> {
                Err(harness::HarnessError::custom(std::io::Error::other(
                    "simulated model outage",
                )))
            }
        }

        struct NoSubmitModel;
        #[async_trait]
        impl Model for NoSubmitModel {
            fn name(&self) -> &str {
                "nosubmit-producer-model"
            }
            async fn complete(
                &self,
                _req: ModelRequest,
                _ctx: &RunContext,
            ) -> harness::Result<ModelResponse> {
                Ok(ModelResponse::text("Finished without calling submit_production_result."))
            }
        }

        struct StatusSubmitModel {
            status: String,
        }
        #[async_trait]
        impl Model for StatusSubmitModel {
            fn name(&self) -> &str {
                "status-submit-model"
            }
            async fn complete(
                &self,
                req: ModelRequest,
                _ctx: &RunContext,
            ) -> harness::Result<ModelResponse> {
                let already_called = req.messages.iter().any(|m| m.role == Role::Tool);
                if !already_called {
                    Ok(ModelResponse::tool_calls(
                        "",
                        vec![ToolCall {
                            id: "tc_sub".into(),
                            name: "submit_production_result".into(),
                            arguments: json!({
                                "status": self.status,
                                "summary": format!("Producer finished with status {}", self.status),
                                "technique_used": "native",
                                "what_worked_well": [],
                                "friction_and_improvements": []
                            }),
                        }],
                    ))
                } else {
                    Ok(ModelResponse::text("Done."))
                }
            }
        }

        let tmp = std::env::temp_dir().join(format!(
            "anvil-wi101-ap-rollback-{}",
            Uuid::new_v4().simple()
        ));
        let ws = tmp.join("client-ws");
        std::fs::create_dir_all(&ws).unwrap();

        let runtime = AnvilRuntime::start_with_overrides(
            crate::runtime::AnvilRuntimeConfig {
                data_dir: Some(tmp.join("data")),
                enable_live_llm: false,
                ..crate::runtime::AnvilRuntimeConfig::default()
            },
            crate::runtime::AnvilRuntimeOverrides::default(),
        )
        .await
        .unwrap();
        let pid = ProjectId::new("ap-rollback-proj");
        let reg = runtime.registry();
        reg.register_project(
            Project::new(pid.clone(), "AP Rollback").with_workspace(
                WorkspaceBinding::local(ws.to_string_lossy().to_string()).with_git_verified(true),
            ),
        )
        .await
        .unwrap();

        let producer = AgentProfile::new_global(
            "videographer",
            "Videographer",
            "Artifact producer",
            "Record demo.",
        )
        .with_origin(AgentOrigin::Builtin, None)
        .with_agent_kind(AgentKind::ArtifactProducer);
        reg.upsert_agent_profile(producer.clone()).await.unwrap();

        // Helper to seed an Active unassigned item + a Completed terminal item + a Failed terminal item
        // + an Active item with assigned_thread_id (owned by a builder).
        let seed_items = |tag: &str| {
            let reg = reg.clone();
            let pid = pid.clone();
            let tag = tag.to_string();
            async move {
                let unassigned = reg
                    .enqueue(&pid, NewWorkItem::new(format!("Unassigned {tag}"), "Record video"))
                    .await
                    .unwrap();
                reg.sync_work_status(&pid, &unassigned.id, WorkItemStatus::Active, None)
                    .await
                    .unwrap();

                let completed = reg
                    .enqueue(&pid, NewWorkItem::new(format!("Completed {tag}"), "Already done"))
                    .await
                    .unwrap();
                reg.sync_work_status(
                    &pid,
                    &completed.id,
                    WorkItemStatus::Completed,
                    Some("Done".into()),
                )
                .await
                .unwrap();

                let failed = reg
                    .enqueue(&pid, NewWorkItem::new(format!("Failed {tag}"), "Already failed"))
                    .await
                    .unwrap();
                reg.sync_work_status(
                    &pid,
                    &failed.id,
                    WorkItemStatus::Failed,
                    Some("Failed earlier".into()),
                )
                .await
                .unwrap();

                let mut assigned = reg
                    .enqueue(&pid, NewWorkItem::new(format!("Assigned {tag}"), "Builder active"))
                    .await
                    .unwrap();
                assigned.status = WorkItemStatus::Active;
                assigned.assigned_thread_id = Some("thr-builder-1".into());
                reg.store().upsert_work_item(&assigned).await.unwrap();

                (unassigned.id, completed.id, failed.id, assigned.id)
            }
        };

        // 1. Async `dispatch_artifact_producer` Err rolls back unassigned Active item & preserves
        //    terminal + builder-assigned items, AND M-4 error SpecialistAgentUpdated has matching call_id & target_harness: None!
        let (u1, c1, f1, a1) = seed_items("async-err").await;
        let fail_fb =
            FallbackModel::new(vec![FallbackTier::new("fail", Arc::new(FailingModel))]).unwrap();
        let fail_reg = BuildingModelRegistry::new(fail_fb, "failing-producer-model");
        let bridge = RuntimeProjectArtifactProducerBridge::new(runtime.clone(), Some(fail_reg));
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let disp = bridge
            .dispatch_artifact_producer(
                ProjectArtifactProducerRequest {
                    project_id: pid.clone(),
                    profile_id: "videographer".into(),
                    directive: "Record demo.".into(),
                    target_url: None,
                    launch_hint: None,
                    target_node: None,
                    work_ids: vec![u1.to_string(), c1.to_string(), f1.to_string(), a1.to_string()],
                    requested_by_user: true,
                    harness_override: None,
                    model_override: None,
                    delivery_mode: "async_packet".into(),
                },
                &ev_tx,
            )
            .await
            .expect("async dispatch accepted");
        assert!(disp.dispatched_async);

        // Wait for async task to fail and revert `u1`.
        let mut reverted = false;
        for _ in 0..40 {
            if reg.get_work_item(&pid, &u1).await.unwrap().unwrap().status == WorkItemStatus::Queued {
                reverted = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(reverted, "H-1: async Err must revert unassigned Active work item to Queued");
        assert_eq!(reg.get_work_item(&pid, &c1).await.unwrap().unwrap().status, WorkItemStatus::Completed);
        assert_eq!(reg.get_work_item(&pid, &f1).await.unwrap().unwrap().status, WorkItemStatus::Failed);
        assert_eq!(reg.get_work_item(&pid, &a1).await.unwrap().unwrap().status, WorkItemStatus::Active);

        let mut running_cid: Option<String> = None;
        let mut error_cid: Option<String> = None;
        let mut saw_error_event = false;
        while let Ok(ev) = ev_rx.try_recv() {
            if let CategorizerEvent::SpecialistAgentUpdated {
                call_id,
                status,
                target_harness,
                ..
            } = ev
            {
                assert!(
                    target_harness.is_none(),
                    "M-4: Artifact Producer event `{status}` must stamp target_harness=None, got {target_harness:?}"
                );
                if status == "running" {
                    running_cid = call_id;
                } else if status == "error" {
                    saw_error_event = true;
                    error_cid = call_id;
                }
            }
        }
        assert!(saw_error_event, "expected error SpecialistAgentUpdated");
        assert!(running_cid.is_some());
        assert_eq!(
            error_cid, running_cid,
            "M-4: error SpecialistAgentUpdated must carry matching call_id to close Studio span"
        );

        // 2. `submitted == None` (no `submit_production_result`) reverts unassigned Active item!
        let (u2, c2, f2, a2) = seed_items("no-submit").await;
        let nosub_fb =
            FallbackModel::new(vec![FallbackTier::new("nosub", Arc::new(NoSubmitModel))]).unwrap();
        let nosub_reg = BuildingModelRegistry::new(nosub_fb, "nosubmit-producer-model");
        let rep2 = run_artifact_producer_once(
            runtime.clone(),
            Some(nosub_reg),
            producer.clone(),
            ProjectArtifactProducerRequest {
                project_id: pid.clone(),
                profile_id: "videographer".into(),
                directive: "Record demo.".into(),
                target_url: None,
                launch_hint: None,
                target_node: None,
                work_ids: vec![u2.to_string(), c2.to_string(), f2.to_string(), a2.to_string()],
                requested_by_user: true,
                harness_override: None,
                model_override: None,
                delivery_mode: "sync".into(),
            },
            "pkt-nosub".into(),
            false,
            ev_tx.clone(),
        )
        .await
        .expect("run finishes");
        assert_eq!(rep2.status, "failed");
        assert_eq!(reg.get_work_item(&pid, &u2).await.unwrap().unwrap().status, WorkItemStatus::Queued);
        assert_eq!(reg.get_work_item(&pid, &c2).await.unwrap().unwrap().status, WorkItemStatus::Completed);
        assert_eq!(reg.get_work_item(&pid, &f2).await.unwrap().unwrap().status, WorkItemStatus::Failed);
        assert_eq!(reg.get_work_item(&pid, &a2).await.unwrap().unwrap().status, WorkItemStatus::Active);

        // 3. `escalated_to_backing_project`, `blocked_env`, and `failed` all revert unassigned
        //    Active items while preserving terminal and builder-assigned items!
        for status_case in ["escalated_to_backing_project", "blocked_env", "failed"] {
            let (u3, c3, f3, a3) = seed_items(status_case).await;
            let fb = FallbackModel::new(vec![FallbackTier::new(
                "st",
                Arc::new(StatusSubmitModel {
                    status: status_case.to_string(),
                }),
            )])
            .unwrap();
            let mreg = BuildingModelRegistry::new(fb, "status-submit-model");
            let rep = run_artifact_producer_once(
                runtime.clone(),
                Some(mreg),
                producer.clone(),
                ProjectArtifactProducerRequest {
                    project_id: pid.clone(),
                    profile_id: "videographer".into(),
                    directive: "Record demo.".into(),
                    target_url: None,
                    launch_hint: None,
                    target_node: None,
                    work_ids: vec![u3.to_string(), c3.to_string(), f3.to_string(), a3.to_string()],
                    requested_by_user: true,
                    harness_override: None,
                    model_override: None,
                    delivery_mode: "sync".into(),
                },
                format!("pkt-{status_case}"),
                false,
                ev_tx.clone(),
            )
            .await
            .expect("submit run succeeds");
            assert_eq!(rep.status, status_case);
            assert_eq!(
                reg.get_work_item(&pid, &u3).await.unwrap().unwrap().status,
                WorkItemStatus::Queued,
                "H-1: `{status_case}` must revert unassigned Active work item to Queued"
            );
            assert_eq!(reg.get_work_item(&pid, &c3).await.unwrap().unwrap().status, WorkItemStatus::Completed);
            assert_eq!(reg.get_work_item(&pid, &f3).await.unwrap().unwrap().status, WorkItemStatus::Failed);
            assert_eq!(reg.get_work_item(&pid, &a3).await.unwrap().unwrap().status, WorkItemStatus::Active);
        }

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
