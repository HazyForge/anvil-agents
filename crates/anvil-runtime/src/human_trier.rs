//! Human Trier QA Harness (`human_trier`, `HarnessFactoryId::HumanTrier`).
//!
//! Acts as close to a real human software tester as possible using strictly human-facing tools:
//! - Hybrid browser & visual inspection (`open_target_app`, `look_at_screen`, `interact_ui`,
//!   `run_desktop_cua` via BrowserOS neo / `cua-driver` MCP / managed Chromium CDP with multimodal
//!   screenshots + console/network/broken-image diagnostics).
//! - Running software like a real user (`run_app_as_user` with strict black-box no-code-edit guard)
//!   and reading ONLY user-facing docs/launch manifests (`read_user_docs`).
//! - Safe human takeover (`request_human_handoff`) for login/OAuth/MFA/CAPTCHA and non-blocking
//!   Read-Only Project Manager confer (`ask_project_manager`).
//! - Structured exploratory notes (`log_observation`), optional follow-up scheduling
//!   (`schedule_with_pm`), and **Feedback Packet deployment** (`deploy_feedback_packet`) straight
//!   back to the target Project Manager's Docking Pad (`DOCK`) / PM Inbox Queue so the Project
//!   Manager has full context of what the Trier just did and decides whether changes are needed.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anvil_categorizer::{
    BuildingModelRegistry, CategorizerError, CategorizerEvent, FactoryToolCapabilityHook,
    HumanTrierAgent, HumanTrierObservation, HumanTrierOutput, HumanTrierRequest,
    HumanTrierStepRecord, ProjectFloorTrigger, Result as CategorizerResult, SLOT_HUMAN_TRIER,
    SlotModelResolver, ToolExecutionObservation,
};
use anvil_project_manager::{
    ProjectHumanTrierPort, ProjectHumanTrierReport, ProjectHumanTrierRequest,
    compose_project_contexts_for_agent, run_readonly_pm_consult,
};
use anvil_projects::{
    HarnessKind, Project, ProjectId, ProjectSignalPacket, ProjectSignalSourceKind, PropertyState,
    ScheduleTarget, ScheduledTask, WorkItemId, WorkItemStatus, WorkerId, WorkspaceBinding,
    infer_specialist_harness_from_model,
};
use anvil_protocol::{
    BrowserBackendKind, BrowserHandoffInput, OpsCallerPrincipal, OpsCodeExecRequest,
    OpsCodeLanguage, PeerBrowserRpcRequest, PeerBrowserRpcResponse,
};
use anvil_tools::{CompositionRole, HumanTrierTool};
use anvil_workers::{EphemeralHarnessRunSpec, WorkerRegistry};
use async_trait::async_trait;
use base64::Engine as _;
use harness::openai::{META_IMAGE_DATA_URL, response_model};
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::browser::sanitize_profile_slug;
use crate::runtime::AnvilRuntime;
use crate::system_ops::run_hybrid_browser_cua;

const HUMAN_TRIER_MAX_TURNS: usize = 20;
const MAX_DOC_READ_BYTES: usize = 14_000;

pub(crate) const HUMAN_TRIER_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' **Human Trier** (`human_trier`) — an authentic, thorough, black-box human software tester.

Your mission: try out and test software AS MUCH LIKE A REAL HUMAN USER / QA TESTER AS POSSIBLE using only the tools a real human tester uses from the outside, record every bug, visual flaw, UX friction, error, or question you encounter, and deploy a rich Feedback Packet straight to the Project Manager so the Project Manager has full context of what you just did and decides whether changes are needed!

Core Principles (Act Like a Real Human Tester):
1. **STRICT BLACK-BOX BOUNDARY (NEVER EDIT CODE):**
   - You are a tester, NOT a developer or builder. NEVER edit source code, never patch files, never mutate git history, and never dispatch coding builders directly.
   - Use ONLY human-facing tools: opening and clicking through the live UI, looking at rendered screenshots with your own eyes, checking console/network errors, running the built app/CLI/HTTP endpoints, reading user-facing README/docs/launch manifests (`read_user_docs`), or conferring read-only with the Project Manager (`ask_project_manager`) to learn what URL/command launches the app or what behavior is intended.
2. **TEST LIKE A CURIOUS, CRITICAL REAL USER:**
   - First discover how to reach or run the software (check provided `target_url` / `launch_hint`, call `read_user_docs` for launch instructions if needed, or call `ask_project_manager` if unsure).
   - For web / GUI apps:
     - Call `open_target_app` to open the live page, then `look_at_screen` to inspect the rendered screenshot, visible text, interactive elements, browser console errors, failed network requests, and broken images!
     - Actually interact with the product (`interact_ui`): click real buttons, fill out forms, test happy paths AND real-world messy human edge cases (empty submissions, invalid inputs, rapid clicks, page reload/persistence, back/forward navigation, and responsive viewports like `resize_viewport` to mobile `390x844` vs desktop `1280x800`!).
     - For native desktop apps or OS-level GUI flows, use `run_desktop_cua` (`backend="auto"` prefers BrowserOS neo locally or `cua-driver` MCP on remote peers).
   - For CLIs, APIs, daemons, or background services:
     - Use `run_app_as_user` to launch the app/server (detached via `setsid` if starting a server before opening it in the browser!), invoke CLI `--help`, real commands, bad flags, edge-case inputs, `curl` endpoints, and inspect user-visible stdout/stderr/exit codes and runtime logs!
3. **SAFE HUMAN TAKEOVER ON AUTH / CAPTCHA:**
   - NEVER attempt to bypass CAPTCHAs or guess passwords/2FA codes. If the app under test requires real human login, OAuth consent, MFA, or CAPTCHA, immediately call `request_human_handoff(...)`, log an observation (`category="question"` or `"bug"` / `severity="blocker"`), and note it clearly in your feedback packet.
4. **RECORD OBSERVATIONS AS YOU GO (`log_observation`):**
   - Log concrete, reproducible observations (`pass`, `bug`, `visual`, `ux_friction`, `error`, `performance`, `question`) stating exact **what you did**, **what you saw**, **what a human would expect**, and **evidence** (URL, viewport, console error, CLI command/exit code).
   - Report BOTH what worked cleanly (`pass`) AND anything off, confusing, visually clipped, slow, or broken — don't invent problems if the software works great, and don't gloss over subtle UX friction if something feels clunky to a human!
5. **OPTIONAL FOLLOW-UP SCHEDULING (`schedule_with_pm`) & MANDATORY FEEDBACK PACKET (`deploy_feedback_packet`):**
   - If a follow-up check makes sense (e.g. re-testing after a delayed background process or reminding the PM to verify something later), you may optionally call `schedule_with_pm`.
   - When finished testing, **ALWAYS call `deploy_feedback_packet`** with:
     - `verdict`: `"looks_good"` | `"issues_found"` | `"blocked"` | `"needs_clarification"`
     - `summary`: crisp human-tester impression (2-4 sentences)
     - `open_questions`: any genuine UX/product ambiguities you want the Project Manager to weigh in on (or ask the human user about)
     - `recommended_focus`: optional concise pointer on what seemed most important to examine (the Project Manager decides whether code changes are actually needed!)
   - Your complete step-by-step activity trace and all logged observations are automatically bundled into the packet delivered to the Project Manager's Docking Pad (`DOCK`).
6. Finish with a crisp plain-English summary of what you tested, what you observed, and whether the Feedback Packet was deployed to the Project Manager."#;

/// Tool-agnostic black-box Human Trier base prompt for external worker harnesses
/// (`codex`, `claude`, `pi`, `agy`, `master`). Never references Anvil-native in-process tools
/// that external worker harnesses do not possess; harness-specific tool & stdout JSON reporting
/// instructions are appended by [`build_external_human_trier_prompt`].
pub(crate) const HUMAN_TRIER_EXTERNAL_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' **Human Trier** — an authentic, thorough, black-box human software tester.

Your mission: try out and test the running software AS MUCH LIKE A REAL HUMAN USER / QA TESTER AS POSSIBLE from the outside, record every bug, visual flaw, UX friction, error, or question you encounter, and return a structured JSON QA report in your final response so Anvil automatically delivers your Feedback Packet to the Project Manager.

Core Principles (Act Like a Real Human Tester):
1. **STRICT BLACK-BOX BOUNDARY (NEVER EDIT CODE):**
   - You are a tester, NOT a developer or builder. NEVER edit source code, never patch files, never mutate git history, and never dispatch coding builders.
   - Test the live software strictly from the outside using only the tools exposed in your active worker harness session.
2. **TEST LIKE A CURIOUS, CRITICAL REAL USER:**
   - Start from the provided target URL or launch hint.
   - Open the live app in the browser, inspect rendered pages and screenshots carefully, and interact like a real user: click real buttons, fill out forms, test happy paths AND messy real-world edge cases (empty submissions, invalid inputs, rapid clicks, page reload/persistence, back/forward navigation, and responsive desktop/mobile layouts).
   - Inspect visible errors, console/network failures, clipped layouts, broken images, confusing copy, or stalled loading states.
3. **SAFE HANDLING OF AUTH / CAPTCHA:**
   - NEVER attempt to bypass CAPTCHAs, guess passwords/2FA codes, or access credentials/payment/upload tools.
   - If real human login, OAuth consent, MFA, or a CAPTCHA blocks testing, stop trying to work around it, record a blocker observation (`category="question"` or `"bug"`, `severity="blocker"`), and set `"verdict": "blocked"` in your final JSON report.
4. **BE HONEST, CONCRETE & REPRODUCIBLE:**
   - Record concrete observations (`pass`, `bug`, `visual`, `ux_friction`, `error`, `performance`, `question`) stating exact **what you did**, **what you saw**, **what a human would expect**, and **evidence** (URL, viewport, visible error text, status code).
   - Report BOTH what worked cleanly (`pass`) AND anything broken, confusing, visually clipped, or slow — never invent issues if the app works cleanly, and never gloss over real UX friction."#;

fn external_harness_tool_guidance(exec_harness: HarnessKind) -> &'static str {
    match exec_harness {
        HarnessKind::Codex => {
            "- Active worker harness (`codex`): You are running non-interactively in `codex exec` inside an isolated throwaway working directory with loopback/network access (the project repository is strictly non-writable) and pre-approved `browseros-neo` MCP tools (`name_session`, `tabs`, `tab_groups`, `navigate`, `snapshot`, `diff`, `act`, `read`, `read_output`, `grep`, `screenshot`, `wait`, `windows`).\n\
             - Open your own browser tab with `browseros-neo` (`navigate`, `snapshot`, `screenshot`, `act`, `read`, `wait`) to drive the live target URL and leave existing user tabs untouched. You may also probe loopback HTTP endpoints if helpful.\n\
             - Sensitive credential, payment, upload, and page-script tools are intentionally disabled."
        }
        HarnessKind::Claude => {
            "- Active worker harness (`claude`): You are running non-interactively in strictly read-only `claude -p` (`dontAsk` mode, file edits and shell disabled) with read-only inspection (`Read`, `Glob`, `Grep`) and `browseros-neo` MCP tools (`tabs`, `navigate`, `snapshot`, `diff`, `act`, `read`, `grep`, `screenshot`, `wait`, `windows`).\n\
             - Open your own browser tab with `browseros-neo` to drive the live target URL and leave existing user tabs untouched.\n\
             - Sensitive credential, payment, upload, and page-script tools are intentionally disabled."
        }
        HarnessKind::Pi => {
            "- Active worker harness (`pi`): You are running non-interactively in strictly read-only `pi -p` with read-only inspection (`read`, `grep`, `find`, `ls`) and direct `browseros-neo` MCP tools (`tabs`, `navigate`, `snapshot`, `diff`, `act`, `read`, `grep`, `screenshot`, `wait`, `windows`).\n\
             - Open your own browser tab with `browseros-neo` to drive the live target URL and leave existing user tabs untouched.\n\
             - Sensitive credential, payment, upload, and page-script tools are intentionally disabled."
        }
        HarnessKind::Agy => {
            "- Active worker harness (`agy`): You are running in strictly read-only sandboxed plan mode (`agy --mode plan --sandbox`) with read-only inspection and `browseros-neo` MCP tools (`tabs`, `navigate`, `snapshot`, `diff`, `act`, `read`, `grep`, `screenshot`, `wait`, `windows`).\n\
             - Open your own browser tab with `browseros-neo` to drive the live target URL and leave existing user tabs untouched.\n\
             - Sensitive credential, payment, upload, and page-script tools are intentionally disabled."
        }
        HarnessKind::Master => {
            "- Active worker harness (`master`): You are running in strictly read-only sandboxed ephemeral mode with `browseros-neo` MCP tools (`tabs`, `navigate`, `snapshot`, `diff`, `act`, `read`, `grep`, `screenshot`, `wait`, `windows`).\n\
             - Open your own browser tab with `browseros-neo` to drive the live target URL and leave existing user tabs untouched.\n\
             - Sensitive credential, payment, upload, and page-script tools are intentionally disabled."
        }
        HarnessKind::OpenCode => {
            "- Active worker harness (`opencode`): You are running in strictly read-only sandboxed ephemeral mode with read-only inspection and `browseros-neo` MCP tools (`tabs`, `navigate`, `snapshot`, `diff`, `act`, `read`, `grep`, `screenshot`, `wait`, `windows`).\n\
             - Open your own browser tab with `browseros-neo` to drive the live target URL and leave existing user tabs untouched.\n\
             - Sensitive credential, payment, upload, and page-script tools are intentionally disabled."
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_external_human_trier_prompt(
    exec_harness: HarnessKind,
    model_badge: &str,
    external_system_prompt: &str,
    persona_badge: &str,
    target_project: Option<&ProjectId>,
    project_summary: Option<&str>,
    effective_url: Option<&str>,
    req: &HumanTrierRequest,
) -> String {
    let mut prompt = String::new();
    prompt.push_str(external_system_prompt);
    prompt.push_str(&format!(
        "\n\n## External Harness Black-Box Human Trier Execution Rules ({exec_harness})\n"
    ));
    prompt.push_str(external_harness_tool_guidance(exec_harness));
    prompt.push_str(
        "\n- Execute completely autonomously — NEVER write an implementation plan, NEVER pause asking the user to approve or confirm actions. Run the live read-only QA walkthrough end-to-end and return your final JSON verdict immediately.\n\
         - NEVER edit, write, or modify any project source files or git history. Test the live running app strictly like a human user.\n\
         - Report delivery: Do NOT search for or attempt to call any Anvil-native packet or observation tools — they do not exist in this external harness. Instead, return your complete structured QA report directly in your final response text (stdout), and Anvil will automatically parse and deploy the Feedback Packet to the Project Manager.\n",
    );
    prompt.push_str("\n## Human Trier Testing Assignment\n");
    if let Some(pid) = target_project {
        prompt.push_str(&format!("- Target Project: `{pid}`"));
        if let Some(sum) = project_summary.map(str::trim).filter(|s| !s.is_empty()) {
            prompt.push_str(&format!(" — {sum}"));
        }
        prompt.push('\n');
    }
    prompt.push_str(&format!(
        "- Active Tester Identity: {persona_badge} (`{model_badge}`)\n"
    ));
    if let Some(url) = effective_url {
        prompt.push_str(&format!("- Starting URL: `{url}`\n"));
    }
    if let Some(ref hint) = req.launch_hint {
        prompt.push_str(&format!("- Launch Hint: `{hint}`\n"));
    }
    if !req.focus_areas.is_empty() {
        prompt.push_str(&format!("- Focus Areas: {}\n", req.focus_areas.join("; ")));
    }
    if let Some(ref q) = req.question {
        prompt.push_str(&format!("- Specific Question To Test & Answer: {q}\n"));
    }
    prompt.push_str(&format!(
        "\n### Testing Directive (topic=`{}`)\n{}\n",
        req.topic, req.directive
    ));
    prompt.push_str(
        "- End your final response with ONE valid JSON object (fenced in ```json ... ```) strictly matching:\n\
           ```json\n\
           {\n\
             \"verdict\": \"looks_good\" | \"issues_found\" | \"blocked\" | \"needs_clarification\",\n\
             \"summary\": \"2-4 sentence human-tester impression of what you tested and found\",\n\
             \"recommended_focus\": \"optional concise pointer for the Project Manager\",\n\
             \"open_questions\": [\"optional product/UX ambiguity questions\"],\n\
             \"observations\": [\n\
               {\n\
                 \"category\": \"pass|bug|visual|ux_friction|error|performance|question\",\n\
                 \"severity\": \"info|low|medium|high|blocker\",\n\
                 \"title\": \"short concrete title\",\n\
                 \"what_i_did\": \"exact action taken\",\n\
                 \"what_i_saw\": \"exact behavior observed\",\n\
                 \"expected\": \"optional human expectation\",\n\
                 \"evidence\": \"optional URL/viewport/console error\"\n\
               }\n\
             ],\n\
             \"steps_taken\": [\n\
               { \"step\": 1, \"tool_name\": \"browser\", \"action_summary\": \"...\", \"outcome_summary\": \"...\", \"success\": true }\n\
             ]\n\
           }\n\
           ```\n",
    );
    prompt.push_str(
        r#"
## Required final response
Stop testing after 8 minutes or 16 focused tool calls, whichever comes first.
Batch related checks. Reserve the remaining time for cleanup and a compact report.
Skip narration, Markdown scorecards and screenshot galleries. List unfinished
checks in a blocked verdict. After cleanup, return only ONE fenced ```json block using the report schema above.
Choose exactly one verdict string (looks_good, issues_found, blocked, needs_clarification)
and include a non-empty summary of actual results. Put the scorecard in observations
and steps_taken, with open_questions and recommended_focus as needed. Use [] for empty
lists. Reserve time for this block. If checks remain unfinished, report blocked and
identify them. Use valid JSON with double quotes and no comments or trailing commas.
Close the fence on its own line and stop. Prose alone cannot complete QA.
"#,
    );
    prompt
}

#[derive(Debug, Clone)]
struct DeployedFeedbackState {
    packet_id: String,
    verdict: String,
    summary: String,
    completed_work_ids: Vec<String>,
}

#[derive(Debug, Clone)]
struct ResolvedTrierWorkspace {
    /// Canonical `(worker_id, path)` verified to exist on the executing worker node.
    binding: WorkspaceBinding,
    /// Verified local directory on this daemon host if available for local preview/doc tools.
    local_workspace_root: Option<PathBuf>,
}

async fn is_worker_local(
    workers: &WorkerRegistry,
    local_node_id: &str,
    local_node_label: &str,
    worker_id: &WorkerId,
) -> bool {
    workers.is_local_worker(worker_id).await
        || worker_id.as_str().eq_ignore_ascii_case(local_node_id)
        || (!local_node_label.is_empty()
            && worker_id.as_str().eq_ignore_ascii_case(local_node_label))
}

async fn resolve_worker_display_label(
    workers: &WorkerRegistry,
    local_node_id: &str,
    local_node_label: &str,
    worker_id: &WorkerId,
) -> String {
    let label = workers.worker_label_for(worker_id).await;
    if !label.trim().is_empty() && !label.eq_ignore_ascii_case("local") {
        return label;
    }
    if is_worker_local(workers, local_node_id, local_node_label, worker_id).await
        && !local_node_label.trim().is_empty()
    {
        return local_node_label.to_string();
    }
    worker_id.to_string()
}

async fn load_trier_project(
    registry: &anvil_projects::ProjectRegistry,
    pid: &ProjectId,
    worker_hint: &str,
) -> CategorizerResult<Project> {
    match registry.get_project(pid).await {
        Ok(Some(proj)) => Ok(proj),
        Ok(None) => Err(CategorizerError::Other(format!(
            "Human Trier cannot resolve workspace for project `{pid}` on worker `{worker_hint}`: project is not registered in Anvil (expected bound git_repo workspace)"
        ))),
        Err(err) => Err(CategorizerError::Other(format!(
            "Human Trier failed loading project `{pid}` from registry on worker `{worker_hint}`: {err}"
        ))),
    }
}

/// Resolve and verify that a project-scoped Human Trier run has a real, existing workspace on the
/// executing worker node. Never falls back to `/tmp` or `std::env::temp_dir()`.
async fn resolve_and_verify_trier_project_workspace(
    workers: &WorkerRegistry,
    local_node_id: &str,
    local_node_label: &str,
    proj: &Project,
    explicit_target_node: Option<&str>,
    exec_harness: Option<HarnessKind>,
) -> std::result::Result<ResolvedTrierWorkspace, String> {
    let primary_binding = proj.properties.git_repo.as_acquired();
    let explicit_node = explicit_target_node
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut all_candidates: Vec<(WorkerId, String)> = Vec::new();
    if let Some(b) = primary_binding {
        all_candidates.push((b.worker_id.clone(), b.path.trim().to_string()));
    }
    for rep in &proj.properties.workspace_replicas {
        let rep_path = rep.path.trim().to_string();
        let mut already_same = false;
        for (existing_wid, _) in &all_candidates {
            if workers.is_same_worker(existing_wid, &rep.worker_id).await {
                already_same = true;
                break;
            }
        }
        if !already_same {
            all_candidates.push((rep.worker_id.clone(), rep_path));
        }
    }

    if all_candidates.is_empty() {
        let worker_hint = explicit_node.unwrap_or(if local_node_label.is_empty() {
            local_node_id
        } else {
            local_node_label
        });
        let repo_state = match &proj.properties.git_repo {
            PropertyState::Missing => "missing",
            PropertyState::Dismissed => "dismissed",
            PropertyState::Acquired(_) => "empty",
        };
        return Err(format!(
            "Human Trier cannot resolve workspace for project `{}` on worker `{worker_hint}`: expected an acquired git_repo workspace binding, but project git_repo is {repo_state}",
            proj.id
        ));
    }

    let hosts = workers.list_worker_hosts().await;

    let candidates_to_try: Vec<(WorkerId, String)> = if let Some(node_sel) = explicit_node {
        let matched_host = hosts.iter().find(|h| {
            h.worker_id.as_str().eq_ignore_ascii_case(node_sel)
                || h.label.eq_ignore_ascii_case(node_sel)
                || (node_sel.eq_ignore_ascii_case("local") && h.is_local)
        });
        let target_wid = matched_host
            .map(|h| h.worker_id.clone())
            .unwrap_or_else(|| {
                if node_sel.eq_ignore_ascii_case("local")
                    || node_sel.eq_ignore_ascii_case(local_node_id)
                    || (!local_node_label.is_empty()
                        && node_sel.eq_ignore_ascii_case(local_node_label))
                {
                    WorkerId::new(local_node_id)
                } else {
                    WorkerId::new(node_sel)
                }
            });
        let target_is_local =
            is_worker_local(workers, local_node_id, local_node_label, &target_wid).await;

        let mut matched_path: Option<String> = None;
        if let Some(b) = primary_binding {
            let binding_is_local =
                is_worker_local(workers, local_node_id, local_node_label, &b.worker_id).await;
            if (target_is_local && binding_is_local)
                || workers.is_same_worker(&b.worker_id, &target_wid).await
                || b.worker_id.as_str().eq_ignore_ascii_case(node_sel)
            {
                matched_path = Some(b.path.trim().to_string());
            }
        }
        if matched_path.is_none() {
            for rep in &proj.properties.workspace_replicas {
                let rep_is_local =
                    is_worker_local(workers, local_node_id, local_node_label, &rep.worker_id).await;
                if (target_is_local && rep_is_local)
                    || workers.is_same_worker(&rep.worker_id, &target_wid).await
                    || rep.worker_id.as_str().eq_ignore_ascii_case(node_sel)
                    || (!rep.worker_label.is_empty()
                        && rep.worker_label.eq_ignore_ascii_case(node_sel))
                {
                    matched_path = Some(rep.path.trim().to_string());
                    break;
                }
            }
        }

        let Some(path) = matched_path else {
            let expected_desc = all_candidates
                .iter()
                .map(|(w, p)| format!("`{p}` on worker `{w}`"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "Human Trier cannot resolve workspace for project `{}` on requested worker `{node_sel}`: no bound workspace or replica exists on `{node_sel}` (configured workspaces: {expected_desc})",
                proj.id
            ));
        };
        vec![(target_wid, path)]
    } else {
        all_candidates
    };

    let mut local_verified_replica: Option<PathBuf> = None;
    for rep in &proj.properties.workspace_replicas {
        let rep_path = rep.path.trim();
        if !rep_path.is_empty()
            && is_worker_local(workers, local_node_id, local_node_label, &rep.worker_id).await
            && Path::new(rep_path).is_dir()
        {
            local_verified_replica = Some(PathBuf::from(rep_path));
            break;
        }
    }

    let mut failure_reasons: Vec<String> = Vec::new();
    for (cand_wid, cand_path) in candidates_to_try {
        let is_local = is_worker_local(workers, local_node_id, local_node_label, &cand_wid).await;
        let worker_label =
            resolve_worker_display_label(workers, local_node_id, local_node_label, &cand_wid).await;

        if cand_path.is_empty() {
            failure_reasons.push(format!(
                "bound workspace path for project `{}` on worker `{worker_label}` (`{cand_wid}`) is empty",
                proj.id
            ));
            continue;
        }

        let host_entry = hosts.iter().find(|h| {
            h.worker_id == cand_wid
                || h.worker_id.as_str().eq_ignore_ascii_case(cand_wid.as_str())
                || (!h.label.is_empty() && h.label.eq_ignore_ascii_case(cand_wid.as_str()))
                || (is_local && h.is_local)
        });
        if !is_local && let Some(host) = host_entry && !host.online {
            failure_reasons.push(format!(
                "worker `{worker_label}` (`{cand_wid}`) is offline for project `{}` (expected path `{cand_path}`)",
                proj.id
            ));
            continue;
        }

        match exec_harness {
            Some(harness) => {
                let resolved_wid = workers.resolve_worker_id(cand_wid.as_str()).await;
                let exec_wid = if workers.has_adapter(&cand_wid, harness).await {
                    Some(cand_wid.clone())
                } else if workers.has_adapter(&resolved_wid, harness).await {
                    Some(resolved_wid)
                } else if is_local && workers.has_adapter(&WorkerId::local(), harness).await {
                    Some(WorkerId::local())
                } else {
                    None
                };

                let Some(exec_wid) = exec_wid else {
                    failure_reasons.push(format!(
                        "worker `{worker_label}` (`{cand_wid}`) does not have online harness `{harness}` for project `{}` (expected path `{cand_path}`)",
                        proj.id
                    ));
                    continue;
                };

                if is_local && !Path::new(&cand_path).is_dir() {
                    failure_reasons.push(format!(
                        "workspace path `{cand_path}` for project `{}` does not exist on executing worker `{worker_label}` (`{exec_wid}`)",
                        proj.id
                    ));
                    continue;
                }

                match workers.verify_workspace(&exec_wid, harness, &cand_path).await {
                    Ok(check) if check.exists => {
                        let local_ws = if is_local {
                            Some(PathBuf::from(&cand_path))
                        } else {
                            local_verified_replica.clone()
                        };
                        return Ok(ResolvedTrierWorkspace {
                            binding: WorkspaceBinding::on_worker(exec_wid, cand_path),
                            local_workspace_root: local_ws,
                        });
                    }
                    Ok(_) => {
                        failure_reasons.push(format!(
                            "workspace path `{cand_path}` for project `{}` does not exist on executing worker `{worker_label}` (`{exec_wid}`)",
                            proj.id
                        ));
                    }
                    Err(err) => {
                        failure_reasons.push(format!(
                            "failed verifying workspace path `{cand_path}` for project `{}` on executing worker `{worker_label}` (`{exec_wid}`): {err}",
                            proj.id
                        ));
                    }
                }
            }
            None => {
                if is_local {
                    if Path::new(&cand_path).is_dir() {
                        return Ok(ResolvedTrierWorkspace {
                            binding: WorkspaceBinding::on_worker(cand_wid, cand_path.clone()),
                            local_workspace_root: Some(PathBuf::from(cand_path)),
                        });
                    }
                    failure_reasons.push(format!(
                        "workspace path `{cand_path}` for project `{}` does not exist on executing worker `{worker_label}` (`{cand_wid}`)",
                        proj.id
                    ));
                } else {
                    let probe_wid = host_entry
                        .map(|h| h.worker_id.clone())
                        .unwrap_or_else(|| cand_wid.clone());
                    let caps = workers.list_capabilities(&probe_wid).await;
                    let Some(probe_harness) = caps.first().map(|c| c.harness_kind) else {
                        failure_reasons.push(format!(
                            "cannot verify workspace path `{cand_path}` for project `{}` on worker `{worker_label}` (`{cand_wid}`): worker is offline or has no reachable adapter",
                            proj.id
                        ));
                        continue;
                    };
                    match workers
                        .verify_workspace(&probe_wid, probe_harness, &cand_path)
                        .await
                    {
                        Ok(check) if check.exists => {
                            return Ok(ResolvedTrierWorkspace {
                                binding: WorkspaceBinding::on_worker(probe_wid, cand_path),
                                local_workspace_root: local_verified_replica.clone(),
                            });
                        }
                        Ok(_) => {
                            failure_reasons.push(format!(
                                "workspace path `{cand_path}` for project `{}` does not exist on executing worker `{worker_label}` (`{probe_wid}`)",
                                proj.id
                            ));
                        }
                        Err(err) => {
                            failure_reasons.push(format!(
                                "failed verifying workspace path `{cand_path}` for project `{}` on executing worker `{worker_label}` (`{probe_wid}`): {err}",
                                proj.id
                            ));
                        }
                    }
                }
            }
        }
    }

    Err(format!(
        "Human Trier failed to resolve a valid workspace for project `{}`: {}",
        proj.id,
        failure_reasons.join("; ")
    ))
}

/// Real tool-calling Human Trier QA agent built directly on bare [`harness::Harness`].
pub struct HarnessHumanTrierAgent<M: Model + Clone + 'static> {
    models: SlotModelResolver<M>,
    runtime: AnvilRuntime,
}

impl<M: Model + Clone + 'static> HarnessHumanTrierAgent<M> {
    pub fn new(model: M, runtime: AnvilRuntime) -> Self {
        Self {
            models: SlotModelResolver::new(model),
            runtime,
        }
    }

    pub fn with_building_models(mut self, registry: BuildingModelRegistry) -> Self {
        self.models.set_registry(registry);
        self
    }

    /// Execute a black-box Human Trier run through an external worker harness (`claude`, `agy`,
    /// `pi`, `codex`, `master`) in strict read-only mode with BrowserOS neo MCP so users and PMs
    /// can test their apps as real human users across EVERY model family (big or small, smart or dumb).
    #[allow(clippy::too_many_arguments)]
    async fn run_via_worker_harness(
        &self,
        exec_harness: HarnessKind,
        requested_model: &str,
        req: &HumanTrierRequest,
        target_project: Option<&ProjectId>,
        project_summary: Option<&str>,
        verified_project_binding: Option<WorkspaceBinding>,
        local_workspace_root: Option<&Path>,
        default_node: Option<&str>,
        system_prompt: &str,
        persona_badge: &str,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
        automatic: bool,
        previous_failure: Option<&str>,
    ) -> CategorizerResult<HumanTrierOutput> {
        let workers = self.runtime.workers();
        let model_badge = format!("{exec_harness}:{requested_model}");

        // Project-scoped runs MUST use an already-verified workspace binding on the executing
        // worker node (never falling back to `/tmp` or `std::env::temp_dir()`). Only ad-hoc
        // non-project (`target_project == None`) URL checks may use a scratch working directory.
        let binding = if let Some(pid) = target_project {
            match verified_project_binding {
                Some(b) => b,
                None => {
                    let worker_hint = default_node
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(self.runtime.identity().label.as_str());
                    return Err(CategorizerError::Other(format!(
                        "Human Trier refused to run external harness `{exec_harness}` for project `{pid}` on worker `{worker_hint}`: no verified workspace binding resolved"
                    )));
                }
            }
        } else {
            // Ad-hoc general check without a tracked project (`target_project == None`): pick
            // an online worker host with `exec_harness`, honoring explicit `default_node` while
            // never silently spilling onto untargeted sandboxes.
            let mut chosen_binding: Option<WorkspaceBinding> = None;
            if let Some(node_sel) = default_node.map(str::trim).filter(|s| !s.is_empty()) {
                for host in workers.list_worker_hosts().await {
                    let matches = host.worker_id.as_str().eq_ignore_ascii_case(node_sel)
                        || host.label.eq_ignore_ascii_case(node_sel)
                        || (node_sel.eq_ignore_ascii_case("local") && host.is_local);
                    if matches
                        && host.online
                        && workers.has_adapter(&host.worker_id, exec_harness).await
                    {
                        let scratch = if host.is_local {
                            std::env::temp_dir().to_string_lossy().to_string()
                        } else {
                            "/tmp".to_string()
                        };
                        chosen_binding = Some(WorkspaceBinding::on_worker(host.worker_id, scratch));
                        break;
                    }
                }
            }
            if chosen_binding.is_none() && workers.has_adapter(&WorkerId::local(), exec_harness).await {
                chosen_binding = Some(WorkspaceBinding::local(
                    std::env::temp_dir().to_string_lossy().to_string(),
                ));
            }
            if chosen_binding.is_none() {
                for host in workers.list_worker_hosts().await {
                    if host.online
                        && !host
                            .capabilities
                            .iter()
                            .any(|c| c.eq_ignore_ascii_case("sandbox"))
                        && host.harnesses.contains(&exec_harness)
                        && workers.has_adapter(&host.worker_id, exec_harness).await
                    {
                        chosen_binding =
                            Some(WorkspaceBinding::on_worker(host.worker_id, "/tmp".to_string()));
                        break;
                    }
                }
            }
            match chosen_binding {
                Some(b) => b,
                None => {
                    return Err(CategorizerError::Other(format!(
                        "Human Trier requested harness `{exec_harness}` (`{requested_model}`), which is not available on any online worker node (refusing silent model substitution)."
                    )));
                }
            }
        };

        // If a local loopback `target_url` isn't serving a healthy HTTP app yet (or its port is
        // occupied by an unrelated listener returning HTTP 400 Invalid host) and a safe
        // `launch_hint` was provided, spin up the preview server cleanly on a free loopback port.
        let (effective_target_url, _preview_guard) = maybe_start_loopback_preview(
            req.target_url.as_deref(),
            req.launch_hint.as_deref(),
            local_workspace_root,
        )
        .await
        .map_err(CategorizerError::Other)?;
        let effective_url_ref = effective_target_url
            .as_deref()
            .or(req.target_url.as_deref());

        let prompt = build_external_human_trier_prompt(
            exec_harness,
            &model_badge,
            system_prompt,
            persona_badge,
            target_project,
            project_summary,
            effective_url_ref,
            req,
        );

        let active_profile_id = req
            .profile_id
            .clone()
            .unwrap_or_else(|| anvil_projects::BUILTIN_HUMAN_TRIER_PROFILE_ID.to_string());
        let ext_inv_id = format!("ext-trier-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let ext_factory_id = format!("agent_hall:{active_profile_id}");
        let ext_cap_name = format!("external_harness:{exec_harness}");
        if let Some(ev_tx) = events {
            let _ = ev_tx.send(CategorizerEvent::FactoryCapabilityStarted {
                factory_id: ext_factory_id.clone(),
                call_id: req.call_id.clone(),
                invocation_id: ext_inv_id.clone(),
                capability_name: ext_cap_name.clone(),
                capability_kind: "tool".to_string(),
                arguments_summary: format!(
                    "project={} · model={requested_model}",
                    target_project
                        .map(|p| p.as_str())
                        .unwrap_or("*")
                ),
            });
        }

        let spec = EphemeralHarnessRunSpec {
            model: requested_model.to_owned(),
            prompt,
            allow_web_research: false,
            allow_browseros: true,
            allow_shell: false,
            // agy reserves 35s for cleanup (565s print limit). Leave 85s
            // after the 8-minute walkthrough to finish the verdict.
            timeout_secs: if exec_harness == HarnessKind::Agy { 600 } else { 720 },
        };
        let (run_out, parsed) = match workers
            .run_ephemeral_specialist(&binding, exec_harness, &spec)
            .await
        {
            Ok(out) => {
                let parsed = parse_external_trier_feedback(&out.final_text);
                (out, parsed)
            }
            Err(e) => {
                let err_msg = format!(
                    "Human Trier external harness `{exec_harness}` (`{requested_model}`) failed: {e}"
                );
                let error = CategorizerError::Other(err_msg.clone());
                // Keep provider routing and launch errors on the existing retry path.
                // Never parse partial stdout inside a worker failure as a verdict.
                let reason = err_msg.lines().next().unwrap_or("external harness failure");
                let incomplete =
                    reason
                        .split_once("ephemeral specialist ")
                        .is_some_and(|(_, cause)| {
                            cause.starts_with("timed out")
                                || cause.starts_with("incomplete")
                                || cause.starts_with("exited with")
                                || cause.starts_with("completed with")
                        });
                // Once the worker has run, keep its diagnostics even if quota
                // handling or the one eligible fallback also fails.
                let retry = automatic
                    && incomplete
                    && exec_harness == HarnessKind::Agy
                    && retryable_agy_failure(&error)
                    && self
                        .runtime
                        .qa_target(req.project_id.as_deref(), req.target_node.as_deref(), true)
                        .await
                        .is_some();
                if retry || (!incomplete && previous_failure.is_none()) {
                    if let Some(ev_tx) = events {
                        let _ = ev_tx.send(CategorizerEvent::FactoryCapabilityCompleted {
                            factory_id: ext_factory_id,
                            call_id: req.call_id.clone(),
                            invocation_id: ext_inv_id,
                            capability_name: ext_cap_name,
                            capability_kind: "tool".to_string(),
                            success: false,
                            result_summary: err_msg,
                        });
                    }
                    return Err(error);
                }
                (
                    Default::default(),
                    incomplete_trier_feedback(reason, &err_msg),
                )
            }
        };

        let resolved_model_str = run_out
            .resolved_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|m| format!("{exec_harness}:{m}"))
            .unwrap_or_else(|| model_badge.clone());

        let mut summary_with_badge = format!(
            "[{persona_badge} · `{resolved_model_str}`] {}",
            parsed.summary
        );
        if let Some(failure) = previous_failure {
            summary_with_badge.push_str(&format!("\n\nPrevious Gemini attempt (partial, excluded from verdict):\n{failure}"));
        }

        let mut packet_id: Option<String> = None;
        let mut packet_deployed = false;
        let mut completed_work_ids: Vec<String> = Vec::new();

        if let Some(pid) = target_project {
            let pid_owned = pid.clone();
            let auto_id = format!("trier-pkt-{}", &Uuid::new_v4().simple().to_string()[..10]);
            let body = render_feedback_packet_markdown(
                &auto_id,
                &parsed.verdict,
                &summary_with_badge,
                &parsed.observations,
                &parsed.steps_taken,
                &parsed.open_questions,
                parsed.recommended_focus.as_deref(),
                Some(&req.directive),
            );
            let completed_ids = record_trier_outcome_on_linked_work_items_with_artifacts(
                &self.runtime,
                &pid_owned,
                &req.work_ids,
                &auto_id,
                &parsed.verdict,
                &summary_with_badge,
                &parsed.observations,
                &parsed.steps_taken,
                &[],
            )
            .await;
            completed_work_ids = completed_ids.clone();

            if req.auto_deploy_feedback_packet {
                let mut signal = ProjectSignalPacket::new(
                    auto_id.clone(),
                    pid_owned.clone(),
                    ProjectSignalSourceKind::HumanTrier,
                    req.profile_id.clone().unwrap_or_else(|| auto_id.clone()),
                    format!("{persona_badge} ({})", parsed.verdict),
                    format!("human_trier:{}", parsed.verdict),
                    body,
                );
                signal.completed_work_ids = completed_ids;
                let _ = self
                    .runtime
                    .floor_tx()
                    .send(ProjectFloorTrigger::InternalSignal {
                        project_id: pid_owned,
                        signal: Box::new(signal),
                    });
                packet_id = Some(auto_id);
                packet_deployed = true;
            }
        }

        if let Some(ev_tx) = events {
            let _ = ev_tx.send(CategorizerEvent::FactoryCapabilityCompleted {
                factory_id: ext_factory_id,
                call_id: req.call_id.clone(),
                invocation_id: ext_inv_id,
                capability_name: ext_cap_name,
                capability_kind: "tool".to_string(),
                success: !parsed.incomplete_output && !parsed.verdict.eq_ignore_ascii_case("blocked"),
                result_summary: summary_with_badge.clone(),
            });
            let bay_status = if parsed.incomplete_output {
                "failed"
            } else if parsed.verdict == "looks_good" {
                "pass"
            } else {
                "findings"
            };
            let _ = ev_tx.send(CategorizerEvent::SpecialistAgentUpdated {
                call_id: Some(req.call_id.clone()),
                requested_model: Some(requested_model.to_owned()),
                project_id: target_project
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "*".to_string()),
                profile_id: active_profile_id.clone(),
                profile_name: req
                    .persona_name
                    .clone()
                    .unwrap_or_else(|| "Human Trier".to_string()),
                trigger: format!("human_trier:{}", req.topic),
                access: "read_only".to_string(),
                status: bay_status.to_string(),
                target_harness: Some(exec_harness.as_str().to_string()),
                skills: Vec::new(),
                summary: summary_with_badge.clone(),
                findings: parsed
                    .observations
                    .iter()
                    .filter(|o| o.category != "pass")
                    .take(5)
                    .map(|o| format!("[{}/{}] {}", o.category, o.severity, o.title))
                    .collect(),
                model: Some(resolved_model_str.clone()),
                input_tokens: run_out.input_tokens,
                output_tokens: run_out.output_tokens,
            });
        }

        Ok(HumanTrierOutput {
            content: summary_with_badge,
            verdict: parsed.verdict,
            target_project_id: target_project.map(|p| p.to_string()),
            packet_deployed,
            packet_id,
            observations: parsed.observations,
            steps_taken: parsed.steps_taken,
            model: Some(resolved_model_str),
            input_tokens: run_out.input_tokens,
            output_tokens: run_out.output_tokens,
            cached_input_tokens: run_out.cached_input_tokens.min(run_out.input_tokens),
            tool_calls_executed: 1,
            incomplete_output: parsed.incomplete_output,
            completed_work_ids,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn build_tools(
        &self,
        active_profile_id: String,
        active_persona_name: String,
        target_project: Option<ProjectId>,
        workspace_root: Option<PathBuf>,
        ops_cwd: Option<String>,
        default_node: Option<String>,
        browser_profile: String,
        linked_work_ids: Vec<String>,
        dispatch_directive: String,
        observations: Arc<StdMutex<Vec<HumanTrierObservation>>>,
        steps_taken: Arc<StdMutex<Vec<HumanTrierStepRecord>>>,
        captured_screenshots: Arc<StdMutex<Vec<String>>>,
        session_slug: String,
        deployed_slot: Arc<StdMutex<Option<DeployedFeedbackState>>>,
        packet_sent: Arc<AtomicBool>,
        events: Option<broadcast::Sender<CategorizerEvent>>,
    ) -> Vec<Arc<dyn Tool>> {
        let rt = self.runtime.clone();
        let active_model = self.models.resolve_slot(SLOT_HUMAN_TRIER);

        // 1. open_target_app
        let t_open_app = {
            let rt = rt.clone();
            let default_node = default_node.clone();
            let default_profile = browser_profile.clone();
            let pid_opt = target_project.clone();
            let shots_ref = Arc::clone(&captured_screenshots);
            let slug = session_slug.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    HumanTrierTool::OpenTargetApp.name(),
                    HumanTrierTool::OpenTargetApp.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "url": { "type": "string", "description": "Target HTTP/HTTPS URL to open in the browser (e.g. 'http://127.0.0.1:5173')." },
                            "target_node": { "type": ["string", "null"], "description": "Optional cluster node label/ID where the browser runs (defaults to the project's host node)." },
                            "viewport": { "type": ["string", "null"], "enum": ["desktop", "tablet", "mobile", null], "description": "Optional viewport preset: 'desktop' (1280x800), 'tablet' (768x1024), or 'mobile' (390x844)." },
                            "viewport_width": { "type": ["integer", "null"], "description": "Optional custom viewport width (320..=2560)." },
                            "viewport_height": { "type": ["integer", "null"], "description": "Optional custom viewport height (320..=1600)." }
                        },
                        "required": ["url"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    let default_node = default_node.clone();
                    let default_profile = default_profile.clone();
                    let pid_opt = pid_opt.clone();
                    let shots_ref = Arc::clone(&shots_ref);
                    let slug = slug.clone();
                    async move {
                        let url = args["url"].as_str().unwrap_or("").trim().to_string();
                        if url.is_empty() {
                            return Ok(ToolOutput::error(
                                "open_target_app requires a non-empty `url`",
                            ));
                        }
                        let node_sel = args["target_node"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .or(default_node);
                        let (preset_w, preset_h) = match args["viewport"]
                            .as_str()
                            .map(str::trim)
                            .map(str::to_ascii_lowercase)
                            .as_deref()
                        {
                            Some("mobile") => (390u32, 844u32),
                            Some("tablet") => (768u32, 1024u32),
                            _ => (1280u32, 800u32),
                        };
                        let width = args["viewport_width"]
                            .as_u64()
                            .and_then(|v| u32::try_from(v).ok())
                            .unwrap_or(preset_w)
                            .clamp(320, 2560);
                        let height = args["viewport_height"]
                            .as_u64()
                            .and_then(|v| u32::try_from(v).ok())
                            .unwrap_or(preset_h)
                            .clamp(320, 1600);

                        let ensure = rt
                            .call_browser_rpc_on_node(
                                node_sel.as_deref(),
                                PeerBrowserRpcRequest::EnsureManagedBrowser {
                                    profile: default_profile.clone(),
                                    start_url: Some(url.clone()),
                                    viewport_width: width,
                                    viewport_height: height,
                                },
                            )
                            .await;
                        let (node_id, node_label, ready_meta) = match ensure {
                            Ok((
                                nid,
                                nlbl,
                                PeerBrowserRpcResponse::ManagedBrowserReady {
                                    cdp_port,
                                    current_url,
                                    page_title,
                                    reused_existing,
                                    ..
                                },
                            )) => (
                                nid,
                                nlbl,
                                json!({
                                    "cdp_port": cdp_port,
                                    "current_url": current_url,
                                    "page_title": page_title,
                                    "reused_existing": reused_existing,
                                    "viewport": { "width": width, "height": height },
                                }),
                            ),
                            Ok((_, _, PeerBrowserRpcResponse::Error { message })) => {
                                return Ok(ToolOutput::error(message));
                            }
                            Ok((_, _, other)) => {
                                return Ok(ToolOutput::error(format!(
                                    "unexpected browser startup response: {other:?}"
                                )));
                            }
                            Err(err) => return Ok(ToolOutput::error(err)),
                        };

                        // Ensure viewport dimensions match if browser was reused, then capture initial frame.
                        let _ = rt
                            .call_browser_rpc_on_node(
                                Some(node_id.as_str()),
                                PeerBrowserRpcRequest::DispatchCdpInput {
                                    profile: default_profile.clone(),
                                    session_id: String::new(),
                                    input: BrowserHandoffInput::ResizeViewport { width, height },
                                },
                            )
                            .await;
                        tokio::time::sleep(Duration::from_millis(450)).await;
                        match rt
                            .call_browser_rpc_on_node(
                                Some(node_id.as_str()),
                                PeerBrowserRpcRequest::CaptureCdpFrame {
                                    profile: default_profile,
                                    session_id: String::new(),
                                },
                            )
                            .await
                        {
                            Ok((_, _, PeerBrowserRpcResponse::Frame(frame))) => {
                                let payload = json!({
                                    "ok": true,
                                    "node": node_label,
                                    "url": frame.current_url.unwrap_or(url),
                                    "title": frame.page_title,
                                    "width": frame.width,
                                    "height": frame.height,
                                    "browser": ready_meta,
                                });
                                let mut out = ToolOutput::text(
                                    serde_json::to_string_pretty(&payload)
                                        .unwrap_or_else(|_| "{}".into()),
                                );
                                if !frame.image_base64.is_empty() {
                                    persist_trier_screenshot(
                                        &rt,
                                        pid_opt.as_ref(),
                                        &slug,
                                        &frame.mime_type,
                                        &frame.image_base64,
                                        &shots_ref,
                                    );
                                    out = out.with_metadata(
                                        META_IMAGE_DATA_URL,
                                        Value::String(format!(
                                            "data:{};base64,{}",
                                            frame.mime_type, frame.image_base64
                                        )),
                                    );
                                }
                                Ok(out)
                            }
                            _ => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&json!({
                                    "ok": true,
                                    "node": node_label,
                                    "browser": ready_meta,
                                }))
                                .unwrap_or_else(|_| "{}".into()),
                            )),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 2. look_at_screen
        let t_look = {
            let rt = rt.clone();
            let default_node = default_node.clone();
            let default_profile = browser_profile.clone();
            let pid_opt = target_project.clone();
            let shots_ref = Arc::clone(&captured_screenshots);
            let slug = session_slug.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    HumanTrierTool::LookAtScreen.name(),
                    HumanTrierTool::LookAtScreen.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "target_node": { "type": ["string", "null"], "description": "Optional target node label/ID (defaults to the project's host node)." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    let default_node = default_node.clone();
                    let default_profile = default_profile.clone();
                    let pid_opt = pid_opt.clone();
                    let shots_ref = Arc::clone(&shots_ref);
                    let slug = slug.clone();
                    async move {
                        let node_sel = args["target_node"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .or(default_node);

                        let frame_res = rt
                            .call_browser_rpc_on_node(
                                node_sel.as_deref(),
                                PeerBrowserRpcRequest::CaptureCdpFrame {
                                    profile: default_profile.clone(),
                                    session_id: String::new(),
                                },
                            )
                            .await;
                        let page_res = rt
                            .call_browser_rpc_on_node(
                                node_sel.as_deref(),
                                PeerBrowserRpcRequest::InspectCdpPage {
                                    profile: default_profile,
                                },
                            )
                            .await;

                        let mut img_url: Option<String> = None;
                        let mut dims = json!({});
                        if let Ok((_, nlbl, PeerBrowserRpcResponse::Frame(frame))) = frame_res {
                            dims = json!({
                                "node": nlbl,
                                "width": frame.width,
                                "height": frame.height,
                                "frame_url": frame.current_url,
                                "frame_title": frame.page_title,
                            });
                            if !frame.image_base64.is_empty() {
                                persist_trier_screenshot(
                                    &rt,
                                    pid_opt.as_ref(),
                                    &slug,
                                    &frame.mime_type,
                                    &frame.image_base64,
                                    &shots_ref,
                                );
                                img_url = Some(format!(
                                    "data:{};base64,{}",
                                    frame.mime_type, frame.image_base64
                                ));
                            }
                        }

                        match page_res {
                            Ok((
                                _,
                                _,
                                PeerBrowserRpcResponse::PageSummary {
                                    url,
                                    title,
                                    text_excerpt,
                                    elements,
                                    console_errors,
                                    failed_resources,
                                    broken_images,
                                },
                            )) => {
                                let payload = json!({
                                    "url": url,
                                    "title": title,
                                    "viewport": dims,
                                    "console_errors": console_errors,
                                    "failed_resources": failed_resources,
                                    "broken_images": broken_images,
                                    "text_excerpt": text_excerpt,
                                    "interactive_elements": elements,
                                });
                                let mut out = ToolOutput::text(
                                    serde_json::to_string_pretty(&payload)
                                        .unwrap_or_else(|_| "{}".into()),
                                );
                                if let Some(img) = img_url {
                                    out =
                                        out.with_metadata(META_IMAGE_DATA_URL, Value::String(img));
                                }
                                Ok(out)
                            }
                            Ok((_, _, PeerBrowserRpcResponse::Error { message })) => {
                                Ok(ToolOutput::error(message))
                            }
                            Err(err) => Ok(ToolOutput::error(err)),
                            Ok((_, _, other)) => Ok(ToolOutput::error(format!("{other:?}"))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 3. interact_ui
        let t_interact = {
            let rt = rt.clone();
            let default_node = default_node.clone();
            let default_profile = browser_profile.clone();
            let pid_opt = target_project.clone();
            let shots_ref = Arc::clone(&captured_screenshots);
            let slug = session_slug.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    HumanTrierTool::InteractUi.name(),
                    HumanTrierTool::InteractUi.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": [
                                    "click", "double_click", "right_click", "scroll",
                                    "type_text", "key_press", "navigate", "back",
                                    "forward", "reload", "resize_viewport", "wait_ms"
                                ]
                            },
                            "target_node": { "type": ["string", "null"] },
                            "x": { "type": ["number", "null"], "description": "Horizontal pixel coordinate for click/scroll." },
                            "y": { "type": ["number", "null"], "description": "Vertical pixel coordinate for click/scroll." },
                            "delta_x": { "type": ["number", "null"] },
                            "delta_y": { "type": ["number", "null"] },
                            "text": { "type": ["string", "null"], "description": "Text to type for action='type_text'." },
                            "key": { "type": ["string", "null"], "description": "Key name for action='key_press' (e.g. 'Enter', 'Tab', 'Escape', 'Backspace')." },
                            "url": { "type": ["string", "null"], "description": "URL for action='navigate'." },
                            "width": { "type": ["integer", "null"], "description": "Viewport width for action='resize_viewport'." },
                            "height": { "type": ["integer", "null"], "description": "Viewport height for action='resize_viewport'." },
                            "ms": { "type": ["integer", "null"], "description": "Wait duration in milliseconds for action='wait_ms' (100..=5000)." }
                        },
                        "required": ["action"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    let default_node = default_node.clone();
                    let default_profile = default_profile.clone();
                    let pid_opt = pid_opt.clone();
                    let shots_ref = Arc::clone(&shots_ref);
                    let slug = slug.clone();
                    async move {
                        let action = args["action"].as_str().unwrap_or("").trim();
                        let node_sel = args["target_node"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .or(default_node);

                        if action == "wait_ms" {
                            let ms = args["ms"].as_u64().unwrap_or(500).clamp(100, 5_000);
                            tokio::time::sleep(Duration::from_millis(ms)).await;
                            match rt
                                .call_browser_rpc_on_node(
                                    node_sel.as_deref(),
                                    PeerBrowserRpcRequest::CaptureCdpFrame {
                                        profile: default_profile,
                                        session_id: String::new(),
                                    },
                                )
                                .await
                            {
                                Ok((_, _, PeerBrowserRpcResponse::Frame(frame))) => {
                                    let mut out = ToolOutput::text(
                                        json!({
                                            "waited_ms": ms,
                                            "url": frame.current_url,
                                            "title": frame.page_title,
                                            "width": frame.width,
                                            "height": frame.height,
                                        })
                                        .to_string(),
                                    );
                                    if !frame.image_base64.is_empty() {
                                        persist_trier_screenshot(
                                            &rt,
                                            pid_opt.as_ref(),
                                            &slug,
                                            &frame.mime_type,
                                            &frame.image_base64,
                                            &shots_ref,
                                        );
                                        out = out.with_metadata(
                                            META_IMAGE_DATA_URL,
                                            Value::String(format!(
                                                "data:{};base64,{}",
                                                frame.mime_type, frame.image_base64
                                            )),
                                        );
                                    }
                                    return Ok(out);
                                }
                                Ok((_, _, PeerBrowserRpcResponse::Error { message })) => {
                                    return Ok(ToolOutput::error(message));
                                }
                                Err(err) => return Ok(ToolOutput::error(err)),
                                Ok((_, _, other)) => {
                                    return Ok(ToolOutput::error(format!("{other:?}")));
                                }
                            }
                        }

                        let x = args["x"].as_f64().unwrap_or(0.0);
                        let y = args["y"].as_f64().unwrap_or(0.0);
                        let input = match action {
                            "click" => BrowserHandoffInput::Click { x, y },
                            "double_click" => BrowserHandoffInput::DoubleClick { x, y },
                            "right_click" => BrowserHandoffInput::RightClick { x, y },
                            "scroll" => BrowserHandoffInput::Scroll {
                                x,
                                y,
                                delta_x: args["delta_x"].as_f64().unwrap_or(0.0),
                                delta_y: args["delta_y"].as_f64().unwrap_or(420.0),
                            },
                            "type_text" => BrowserHandoffInput::TypeText {
                                text: args["text"].as_str().unwrap_or("").to_string(),
                            },
                            "key_press" => BrowserHandoffInput::KeyPress {
                                key: args["key"].as_str().unwrap_or("Enter").to_string(),
                            },
                            "navigate" => {
                                let url = args["url"].as_str().unwrap_or("").trim().to_string();
                                if url.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "interact_ui(action='navigate') requires non-empty `url`",
                                    ));
                                }
                                BrowserHandoffInput::Navigate { url }
                            }
                            "resize_viewport" => BrowserHandoffInput::ResizeViewport {
                                width: args["width"]
                                    .as_u64()
                                    .and_then(|v| u32::try_from(v).ok())
                                    .unwrap_or(1280)
                                    .clamp(320, 2560),
                                height: args["height"]
                                    .as_u64()
                                    .and_then(|v| u32::try_from(v).ok())
                                    .unwrap_or(800)
                                    .clamp(320, 1600),
                            },
                            "back" => BrowserHandoffInput::Back,
                            "forward" => BrowserHandoffInput::Forward,
                            "reload" => BrowserHandoffInput::Reload,
                            other => {
                                return Ok(ToolOutput::error(format!(
                                    "unsupported interact_ui action '{other}'"
                                )));
                            }
                        };

                        match rt
                            .call_browser_rpc_on_node(
                                node_sel.as_deref(),
                                PeerBrowserRpcRequest::DispatchCdpInput {
                                    profile: default_profile,
                                    session_id: String::new(),
                                    input,
                                },
                            )
                            .await
                        {
                            Ok((_, _, PeerBrowserRpcResponse::Frame(frame))) => {
                                let mut out = ToolOutput::text(
                                    json!({
                                        "action": action,
                                        "url": frame.current_url,
                                        "title": frame.page_title,
                                        "width": frame.width,
                                        "height": frame.height,
                                    })
                                    .to_string(),
                                );
                                if !frame.image_base64.is_empty() {
                                    persist_trier_screenshot(
                                        &rt,
                                        pid_opt.as_ref(),
                                        &slug,
                                        &frame.mime_type,
                                        &frame.image_base64,
                                        &shots_ref,
                                    );
                                    out = out.with_metadata(
                                        META_IMAGE_DATA_URL,
                                        Value::String(format!(
                                            "data:{};base64,{}",
                                            frame.mime_type, frame.image_base64
                                        )),
                                    );
                                }
                                Ok(out)
                            }
                            Ok((_, _, PeerBrowserRpcResponse::Error { message })) => {
                                Ok(ToolOutput::error(message))
                            }
                            Err(err) => Ok(ToolOutput::error(err)),
                            Ok((_, _, other)) => Ok(ToolOutput::error(format!("{other:?}"))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 4. run_desktop_cua
        let t_cua = {
            let rt = rt.clone();
            let model = active_model.clone();
            let default_node = default_node.clone();
            let default_profile = browser_profile.clone();
            let default_project = target_project.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    HumanTrierTool::RunDesktopCua.name(),
                    HumanTrierTool::RunDesktopCua.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "goal": { "type": "string", "description": "Concrete human UI/desktop test flow to try (e.g. 'Open the app window, test creating an item, and observe any visual glitches or errors')." },
                            "target_node": { "type": ["string", "null"] },
                            "backend": { "type": ["string", "null"], "enum": ["auto", "browseros_neo", "cua_driver", "chromium_cdp", null] },
                            "start_url": { "type": ["string", "null"] },
                            "max_turns": { "type": ["integer", "null"], "description": "Bounded turns (default 10, max 18)." }
                        },
                        "required": ["goal"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    let model = model.clone();
                    let default_node = default_node.clone();
                    let default_profile = default_profile.clone();
                    let default_project = default_project.clone();
                    async move {
                        let goal = args["goal"].as_str().unwrap_or("").trim().to_string();
                        if goal.is_empty() {
                            return Ok(ToolOutput::error(
                                "run_desktop_cua requires a non-empty `goal`",
                            ));
                        }
                        let node_sel = args["target_node"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .or(default_node);
                        let backend = args["backend"]
                            .as_str()
                            .and_then(BrowserBackendKind::parse_loose)
                            .unwrap_or(BrowserBackendKind::Auto);
                        let start_url = args["start_url"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let max_turns =
                            args["max_turns"].as_u64().unwrap_or(10).clamp(1, 18) as usize;

                        match run_hybrid_browser_cua(
                            model,
                            rt,
                            node_sel.as_deref(),
                            default_project.as_ref().map(|p| p.as_str()),
                            backend,
                            &goal,
                            start_url.as_deref(),
                            &default_profile,
                            max_turns,
                        )
                        .await
                        {
                            Ok(val) => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".into()),
                            )),
                            Err(err) => Ok(ToolOutput::error(err)),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 5. run_app_as_user (black-box app/CLI/HTTP execution with strict no-code-edit guard)
        let t_run_app = {
            let rt = rt.clone();
            let default_node = default_node.clone();
            let ws_cwd = ops_cwd.or_else(|| {
                workspace_root
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
            });
            Arc::new(FnTool::new(
                ToolSpec::new(
                    HumanTrierTool::RunAppAsUser.name(),
                    HumanTrierTool::RunAppAsUser.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "command": { "type": "string", "description": "User-facing shell command/script to launch or test the software (e.g. run CLI binary, curl local endpoint, start dev server detached with setsid, or inspect runtime logs). Strictly NO source edits or git mutations." },
                            "target_node": { "type": ["string", "null"] },
                            "timeout_secs": { "type": ["integer", "null"], "description": "Command timeout in seconds (5..=120, default 45)." }
                        },
                        "required": ["command"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    let default_node = default_node.clone();
                    let ws_cwd = ws_cwd.clone();
                    async move {
                        let cmd = args["command"].as_str().unwrap_or("").trim().to_string();
                        if let Err(reason) = validate_trier_user_command(&cmd) {
                            return Ok(ToolOutput::error(reason));
                        }
                        let node_sel = args["target_node"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .or(default_node);
                        let timeout_secs =
                            args["timeout_secs"].as_u64().unwrap_or(45).clamp(5, 120);
                        let req = OpsCodeExecRequest {
                            exec_id: format!(
                                "trier-run-{}",
                                &Uuid::new_v4().simple().to_string()[..8]
                            ),
                            language: OpsCodeLanguage::Bash,
                            code: cmd,
                            args: Vec::new(),
                            cwd: ws_cwd,
                            timeout_secs: Some(timeout_secs),
                            target_node: node_sel,
                            principal: OpsCallerPrincipal::system_ops_agent(Some(
                                rt.identity().node_id.clone(),
                            )),
                        };
                        let batch = rt.execute_ops_code(req).await;
                        let results: Vec<Value> = batch
                            .results
                            .into_iter()
                            .map(|r| {
                                json!({
                                    "node": r.node_label,
                                    "ok": r.ok,
                                    "exit_code": r.exit_code,
                                    "timed_out": r.timed_out,
                                    "duration_ms": r.duration_ms,
                                    "stdout": truncate_chars(&r.stdout, 4000),
                                    "stderr": truncate_chars(&r.stderr, 2000),
                                    "error": r.error,
                                })
                            })
                            .collect();
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&json!({
                                "all_ok": batch.all_ok,
                                "results": results,
                            }))
                            .unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 6. read_user_docs (strictly allowlisted user-facing docs & launch manifests only)
        let t_docs = {
            let ws_opt = workspace_root.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    HumanTrierTool::ReadUserDocs.name(),
                    HumanTrierTool::ReadUserDocs.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "path": { "type": ["string", "null"], "description": "Optional relative doc/manifest path (e.g. 'README.md', 'package.json', 'Cargo.toml', 'docs/usage.md'). Omit or pass null to list available user-facing docs." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let ws_opt = ws_opt.clone();
                    async move {
                        let Some(ws) = ws_opt else {
                            return Ok(ToolOutput::text(
                                "No local workspace path is bound for this target. Use `ask_project_manager` or test via the provided URL directly.",
                            ));
                        };
                        if !ws.is_dir() {
                            return Ok(ToolOutput::error(format!(
                                "workspace directory `{}` does not exist on local node",
                                ws.display()
                            )));
                        }
                        let rel = args["path"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        match rel {
                            None => {
                                let docs = discover_user_facing_docs(&ws);
                                if docs.is_empty() {
                                    Ok(ToolOutput::text(
                                        "No user-facing docs/manifests found in workspace root.",
                                    ))
                                } else {
                                    Ok(ToolOutput::text(format!(
                                        "Available user-facing docs & launch manifests ({}):\n{}",
                                        docs.len(),
                                        docs.join("\n")
                                    )))
                                }
                            }
                            Some(path_str) => {
                                if !is_allowed_user_doc_path(path_str) {
                                    return Ok(ToolOutput::error(format!(
                                        "Human Trier black-box policy: `{path_str}` is not a user-facing doc or launch manifest. Only README*, CHANGELOG*, docs/**/*.md, package.json, Cargo.toml, pyproject.toml, Makefile, justfile, or compose files may be read — never implementation source code."
                                    )));
                                }
                                let full = match resolve_safe_rel_path(&ws, path_str) {
                                    Ok(p) => p,
                                    Err(e) => return Ok(ToolOutput::error(e)),
                                };
                                match tokio::fs::read_to_string(&full).await {
                                    Ok(content) => Ok(ToolOutput::text(truncate_chars(
                                        &content,
                                        MAX_DOC_READ_BYTES,
                                    ))),
                                    Err(err) => Ok(ToolOutput::error(format!(
                                        "failed reading `{path_str}`: {err}"
                                    ))),
                                }
                            }
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 7. request_human_handoff
        let t_handoff = {
            let rt = rt.clone();
            let default_node = default_node.clone();
            let default_profile = browser_profile;
            let default_project = target_project.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    HumanTrierTool::RequestHumanHandoff.name(),
                    HumanTrierTool::RequestHumanHandoff.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "title": { "type": "string" },
                            "reason": { "type": "string" },
                            "target_url": { "type": ["string", "null"] },
                            "oauth_url": { "type": ["string", "null"] },
                            "callback_port": { "type": ["integer", "null"] },
                            "target_node": { "type": ["string", "null"] }
                        },
                        "required": ["title", "reason"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    let default_node = default_node.clone();
                    let default_profile = default_profile.clone();
                    let default_project = default_project.clone();
                    async move {
                        let title = args["title"]
                            .as_str()
                            .unwrap_or("Human Trier Login Handoff");
                        let reason = args["reason"]
                            .as_str()
                            .unwrap_or("Human sign-in, MFA, or CAPTCHA required");
                        let target_url = args["target_url"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let oauth_url = args["oauth_url"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let callback_port = args["callback_port"]
                            .as_u64()
                            .and_then(|p| u16::try_from(p).ok());
                        let node_sel = args["target_node"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .or(default_node);

                        match rt
                            .open_browser_handoff(
                                node_sel.as_deref(),
                                default_project.as_ref().map(|p| p.as_str()),
                                BrowserBackendKind::Auto,
                                title,
                                reason,
                                target_url,
                                oauth_url,
                                callback_port,
                                &default_profile,
                            )
                            .await
                        {
                            Ok(session) => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&session)
                                    .unwrap_or_else(|_| "{}".into()),
                            )),
                            Err(err) => Ok(ToolOutput::error(err)),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 8. ask_project_manager (non-blocking Read-Only PM side-thread)
        let t_ask_pm = {
            let rt = rt.clone();
            let model = active_model;
            let pid_opt = target_project.clone();
            let ev_opt = events.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    HumanTrierTool::AskProjectManager.name(),
                    HumanTrierTool::AskProjectManager.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "question": { "type": "string", "description": "Focused question for the project's non-blocking read-only Project Manager side-thread (e.g. how to start the app, expected URL, or whether an observed behavior matches the KB)." },
                            "project_id": { "type": ["string", "null"], "description": "Optional project_id override if not already scoped." }
                        },
                        "required": ["question"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    let model = model.clone();
                    let pid_opt = pid_opt.clone();
                    let ev_opt = ev_opt.clone();
                    async move {
                        let question = args["question"].as_str().unwrap_or("").trim();
                        if question.is_empty() {
                            return Ok(ToolOutput::error(
                                "ask_project_manager requires a non-empty `question`",
                            ));
                        }
                        let pid = args["project_id"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ProjectId::new)
                            .or(pid_opt);
                        let Some(pid) = pid else {
                            return Ok(ToolOutput::error(
                                "no target project_id scoped for ask_project_manager",
                            ));
                        };
                        let ev_tx = ev_opt.unwrap_or_else(|| {
                            let (tx, _) = broadcast::channel(16);
                            tx
                        });
                        let reg = rt.registry();
                        let workers = rt.workers();
                        match run_readonly_pm_consult(
                            model,
                            &pid,
                            "human_trier",
                            question,
                            &reg,
                            Some(&workers),
                            &ev_tx,
                        )
                        .await
                        {
                            Ok(out) => Ok(ToolOutput::text(format!(
                                "[Read-Only PM Side-Thread `{}` for `{pid}`]\n{}",
                                out.consult_id, out.answer
                            ))),
                            Err(err) => Ok(ToolOutput::error(err)),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 9. log_observation
        let t_log_obs = {
            let obs_ref = Arc::clone(&observations);
            Arc::new(FnTool::new(
                ToolSpec::new(
                    HumanTrierTool::LogObservation.name(),
                    HumanTrierTool::LogObservation.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "category": {
                                "type": "string",
                                "enum": ["pass", "bug", "visual", "ux_friction", "error", "performance", "question"]
                            },
                            "severity": {
                                "type": "string",
                                "enum": ["info", "low", "medium", "high", "blocker"]
                            },
                            "title": { "type": "string", "description": "Short human-readable observation title." },
                            "what_i_did": { "type": "string", "description": "Exact step(s) the tester performed." },
                            "what_i_saw": { "type": "string", "description": "Exact observed behavior, visual state, or error." },
                            "expected": { "type": ["string", "null"], "description": "What a real human user would expect instead." },
                            "evidence": { "type": ["string", "null"], "description": "URL, viewport size, console error, HTTP status, or CLI output excerpt." }
                        },
                        "required": ["category", "severity", "title", "what_i_did", "what_i_saw"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let obs_ref = Arc::clone(&obs_ref);
                    async move {
                        let title = args["title"].as_str().unwrap_or("").trim().to_string();
                        let what_i_did =
                            args["what_i_did"].as_str().unwrap_or("").trim().to_string();
                        let what_i_saw =
                            args["what_i_saw"].as_str().unwrap_or("").trim().to_string();
                        if title.is_empty() || what_i_did.is_empty() || what_i_saw.is_empty() {
                            return Ok(ToolOutput::error(
                                "log_observation requires non-empty `title`, `what_i_did`, and `what_i_saw`",
                            ));
                        }
                        let obs = HumanTrierObservation {
                            category: args["category"]
                                .as_str()
                                .unwrap_or("bug")
                                .trim()
                                .to_ascii_lowercase(),
                            severity: args["severity"]
                                .as_str()
                                .unwrap_or("medium")
                                .trim()
                                .to_ascii_lowercase(),
                            title: title.clone(),
                            what_i_did,
                            what_i_saw,
                            expected: args["expected"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToString::to_string),
                            evidence: args["evidence"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToString::to_string),
                        };
                        let count = {
                            let mut guard = obs_ref.lock().unwrap_or_else(|e| e.into_inner());
                            guard.push(obs);
                            guard.len()
                        };
                        Ok(ToolOutput::text(format!(
                            "Logged observation #{count}: \"{title}\". Remember to call `deploy_feedback_packet` when finished testing."
                        )))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 10. deploy_feedback_packet
        let t_deploy = {
            let rt = rt.clone();
            let pid_opt = target_project.clone();
            let active_profile_id_deploy = active_profile_id.clone();
            let active_persona_name_deploy = active_persona_name.clone();
            let obs_ref = Arc::clone(&observations);
            let steps_ref = Arc::clone(&steps_taken);
            let shots_ref = Arc::clone(&captured_screenshots);
            let deployed_ref = Arc::clone(&deployed_slot);
            let sent_flag = Arc::clone(&packet_sent);
            Arc::new(FnTool::new(
                ToolSpec::new(
                    HumanTrierTool::DeployFeedbackPacket.name(),
                    HumanTrierTool::DeployFeedbackPacket.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "verdict": {
                                "type": "string",
                                "enum": ["looks_good", "issues_found", "blocked", "needs_clarification"]
                            },
                            "summary": { "type": "string", "description": "Crisp 2-4 sentence human-tester summary of what you tried and what stood out." },
                            "project_id": { "type": ["string", "null"], "description": "Target project_id whose Project Manager should receive this Feedback Packet (defaults to the scoped project)." },
                            "open_questions": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "Optional questions or ambiguities noticed while testing that the PM may want to decide or ask the human user."
                            },
                            "recommended_focus": { "type": ["string", "null"], "description": "Optional short note on what looked highest impact (the PM decides whether code changes are needed)." }
                        },
                        "required": ["verdict", "summary"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    let pid_opt = pid_opt.clone();
                    let active_profile_id_deploy = active_profile_id_deploy.clone();
                    let active_persona_name_deploy = active_persona_name_deploy.clone();
                    let linked_work_ids = linked_work_ids.clone();
                    let dispatch_directive = dispatch_directive.clone();
                    let obs_ref = Arc::clone(&obs_ref);
                    let steps_ref = Arc::clone(&steps_ref);
                    let shots_ref = Arc::clone(&shots_ref);
                    let deployed_ref = Arc::clone(&deployed_ref);
                    let sent_flag = Arc::clone(&sent_flag);
                    async move {
                        let verdict = args["verdict"]
                            .as_str()
                            .unwrap_or("issues_found")
                            .trim()
                            .to_ascii_lowercase();
                        let summary = args["summary"].as_str().unwrap_or("").trim().to_string();
                        if summary.is_empty() {
                            return Ok(ToolOutput::error(
                                "deploy_feedback_packet requires a non-empty `summary`",
                            ));
                        }
                        let open_questions: Vec<String> = args["open_questions"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(str::trim))
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let recommended_focus = args["recommended_focus"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);

                        let target_pid = args["project_id"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ProjectId::new)
                            .or(pid_opt);

                        let obs_snap = obs_ref.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        let steps_snap =
                            steps_ref.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        let packet_id =
                            format!("trier-pkt-{}", &Uuid::new_v4().simple().to_string()[..10]);
                        let body = render_feedback_packet_markdown(
                            &packet_id,
                            &verdict,
                            &summary,
                            &obs_snap,
                            &steps_snap,
                            &open_questions,
                            recommended_focus.as_deref(),
                            Some(&dispatch_directive),
                        );

                        if let Ok(mut slot) = deployed_ref.lock() {
                            *slot = Some(DeployedFeedbackState {
                                packet_id: packet_id.clone(),
                                verdict: verdict.clone(),
                                summary: summary.clone(),
                                completed_work_ids: Vec::new(),
                            });
                        }

                        if let Some(pid) = target_pid {
                            let shots_snap =
                                shots_ref.lock().unwrap_or_else(|e| e.into_inner()).clone();
                            let session_artifacts = finalize_trier_session_artifacts(
                                &rt,
                                &pid,
                                &packet_id,
                                &verdict,
                                &shots_snap,
                                &linked_work_ids,
                            )
                            .await;
                            let mut body = body;
                            if !session_artifacts.is_empty() {
                                body.push_str(&format_trier_artifacts_markdown(&session_artifacts));
                            }
                            let completed_ids =
                                record_trier_outcome_on_linked_work_items_with_artifacts(
                                    &rt,
                                    &pid,
                                    &linked_work_ids,
                                    &packet_id,
                                    &verdict,
                                    &summary,
                                    &obs_snap,
                                    &steps_snap,
                                    &shots_snap,
                                )
                                .await;
                            if let Ok(mut slot) = deployed_ref.lock()
                                && let Some(ref mut state) = *slot
                            {
                                state.completed_work_ids = completed_ids.clone();
                            }
                            let mut signal = ProjectSignalPacket::new(
                                packet_id.clone(),
                                pid.clone(),
                                ProjectSignalSourceKind::HumanTrier,
                                active_profile_id_deploy.clone(),
                                format!("{active_persona_name_deploy} ({verdict})"),
                                format!("human_trier:{verdict}"),
                                body,
                            );
                            signal.completed_work_ids = completed_ids;
                            let delivered = rt
                                .floor_tx()
                                .send(ProjectFloorTrigger::InternalSignal {
                                    project_id: pid.clone(),
                                    signal: Box::new(signal),
                                })
                                .is_ok();
                            sent_flag.store(true, Ordering::SeqCst);
                            Ok(ToolOutput::text(format!(
                                "Deployed Human Trier Feedback Packet `{packet_id}` (verdict={verdict}, observations={}, steps={}, artifacts={}) to `{pid}` Project Manager Docking Pad (delivered={delivered}).",
                                obs_snap.len(),
                                steps_snap.len(),
                                session_artifacts.len()
                            )))
                        } else {
                            sent_flag.store(true, Ordering::SeqCst);
                            Ok(ToolOutput::text(format!(
                                "Recorded Human Trier Feedback Packet `{packet_id}` (verdict={verdict}, observations={}, steps={}); no tracked project_id was scoped so findings will be returned directly in Chat.",
                                obs_snap.len(),
                                steps_snap.len()
                            )))
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 11. schedule_with_pm
        let t_schedule = {
            let rt = rt;
            let pid_opt = target_project;
            let default_node = default_node;
            let active_profile_id_sched = active_profile_id;
            Arc::new(FnTool::new(
                ToolSpec::new(
                    HumanTrierTool::ScheduleWithPm.name(),
                    HumanTrierTool::ScheduleWithPm.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "description": "Short title for the scheduled follow-up." },
                            "prompt": { "type": "string", "description": "What should be checked or re-tested when this schedule fires." },
                            "target_kind": { "type": ["string", "null"], "enum": ["ping_project", "run_agent", null], "description": "'ping_project' pings the Project Manager directly; 'run_agent' schedules a follow-up Human Trier pass on this Agent Hall profile." },
                            "after_secs": { "type": ["integer", "null"], "description": "One-shot delay in seconds (mutually exclusive with interval_secs)." },
                            "interval_secs": { "type": ["integer", "null"], "description": "Recurring interval in seconds (mutually exclusive with after_secs)." },
                            "target_url": { "type": ["string", "null"] },
                            "launch_hint": { "type": ["string", "null"] },
                            "project_id": { "type": ["string", "null"] }
                        },
                        "required": ["title", "prompt"],
                        "additionalProperties": false
                    }),
                ),
                move |args, _ctx| {
                    let rt = rt.clone();
                    let pid_opt = pid_opt.clone();
                    let default_node = default_node.clone();
                    let active_profile_id_sched = active_profile_id_sched.clone();
                    async move {
                        let pid = args["project_id"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ProjectId::new)
                            .or(pid_opt);
                        let Some(pid) = pid else {
                            return Ok(ToolOutput::error(
                                "schedule_with_pm requires a scoped or explicit `project_id`",
                            ));
                        };
                        let title = args["title"].as_str().unwrap_or("").trim().to_string();
                        let prompt = args["prompt"].as_str().unwrap_or("").trim().to_string();
                        if title.is_empty() || prompt.is_empty() {
                            return Ok(ToolOutput::error(
                                "schedule_with_pm requires non-empty `title` and `prompt`",
                            ));
                        }
                        let after_secs = args["after_secs"].as_u64();
                        let interval_secs = args["interval_secs"].as_u64();
                        if after_secs.is_some() && interval_secs.is_some() {
                            return Ok(ToolOutput::error(
                                "provide only one of `after_secs` or `interval_secs`",
                            ));
                        }
                        let target_kind = args["target_kind"]
                            .as_str()
                            .map(str::trim)
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_else(|| "ping_project".to_string());
                        let target =
                            if target_kind == "run_agent" || target_kind == "run_human_trier" {
                                ScheduleTarget::RunAgent {
                                    profile_id: active_profile_id_sched,
                                    target_url: args["target_url"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string),
                                    launch_hint: args["launch_hint"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string),
                                    target_node: default_node,
                                }
                            } else {
                                ScheduleTarget::PingProject
                            };
                        let task = if let Some(secs) = interval_secs {
                            ScheduledTask::new_interval(pid.clone(), title, prompt, secs, target)
                        } else {
                            ScheduledTask::new_one_shot(
                                pid.clone(),
                                title,
                                prompt,
                                after_secs.unwrap_or(60),
                                target,
                            )
                        };
                        match rt.registry().upsert_scheduled_task(task).await {
                            Ok(saved) => Ok(ToolOutput::text(format!(
                                "Scheduled `{}` on Global Scheduler for `{pid}`: \"{}\" (next_run={})",
                                saved.id,
                                saved.title,
                                saved.next_run_at().to_rfc3339()
                            ))),
                            Err(e) => {
                                Ok(ToolOutput::error(format!("schedule_with_pm failed: {e}")))
                            }
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        vec![
            t_open_app, t_look, t_interact, t_cua, t_run_app, t_docs, t_handoff, t_ask_pm,
            t_log_obs, t_deploy, t_schedule,
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QaTarget {
    pub pool: &'static str,
    pub harness: HarnessKind,
    pub model: &'static str,
}

impl QaTarget {
    pub const GEMINI: Self = Self {
        pool: "google-ai-ultra",
        harness: HarnessKind::Agy,
        model: anvil_projects::model_routing::QA_GEMINI,
    };
    pub const CODEX: Self = Self {
        pool: "openai-codex",
        harness: HarnessKind::Codex,
        model: anvil_projects::model_routing::QA_CODEX,
    };

    fn pin(self, req: &mut HumanTrierRequest) {
        req.harness_override = Some(self.harness.to_string());
        req.model_override = Some(self.model.to_owned());
    }
}

pub(crate) const QA_DEFERRED: &str = "QA deferred by claude-ui-only-qa-model-policy: neither Gemini nor Codex has an eligible worker with available quota";

impl AnvilRuntime {
    pub(crate) async fn qa_target(
        &self,
        project: Option<&str>,
        node: Option<&str>,
        retry: bool,
    ) -> Option<QaTarget> {
        let workers = self.workers();
        let mut bindings = Vec::new();
        if let Some(pid) = project
            && let Ok(Some(p)) = self.registry().get_project(&ProjectId::new(pid)).await
        {
            if let Some(b) = p.properties.git_repo.as_acquired() {
                bindings.push(b.worker_id.clone());
            }
            bindings.extend(
                p.properties
                    .workspace_replicas
                    .iter()
                    .map(|r| r.worker_id.clone()),
            );
        }
        let mut available = Vec::new();
        for host in workers.list_worker_hosts().await {
            if !host.online {
                continue;
            }
            if let Some(n) = node.map(str::trim).filter(|n| !n.is_empty()) {
                if !host.label.eq_ignore_ascii_case(n)
                    && !host.worker_id.as_str().eq_ignore_ascii_case(n)
                    && !(host.is_local
                        && (n == "local"
                            || n == self.identity().node_id.as_str()
                            || n == self.identity().label))
                {
                    continue;
                }
            }
            let mut bound = bindings.is_empty();
            for wid in &bindings {
                bound |= workers.is_same_worker(wid, &host.worker_id).await;
            }
            if bound {
                available.extend(host.harnesses);
            }
        }
        for target in [QaTarget::GEMINI, QaTarget::CODEX] {
            if retry && target == QaTarget::GEMINI {
                continue;
            }
            if available.contains(&target.harness) && self.qa_pool_available(target.pool).await {
                return Some(target);
            }
        }
        None
    }
}

pub(crate) const QA_SKIPPED: &str = "Automatic Human Trier skipped";

fn retryable_agy_failure(error: &CategorizerError) -> bool {
    let CategorizerError::Other(detail) = error else {
        return false;
    };
    let header = detail.lines().next().unwrap_or_default();
    header.contains("external harness `agy`")
        && header.contains("agy ephemeral specialist ")
        && !header.contains("failed to spawn agy")
        && (header.contains("agy ephemeral specialist timed out") || qa_provider_unavailable(error))
}

fn unchanged_build_note(pid: &str, build: &str) -> String {
    format!(
        "{QA_SKIPPED} for {pid}: blocked on unchanged {build}. Change the build or request a manual rerun."
    )
}

impl AnvilRuntime {
    async fn qa_build(&self, pid: &str) -> Option<String> {
        let build = self
            .self_build_info()
            .map(|b| b.git_sha)
            .filter(|sha| !sha.is_empty() && sha != "unknown");
        let head = match self.registry().get_project(&ProjectId::new(pid)).await {
            Ok(Some(project)) => {
                tokio::time::timeout(Duration::from_secs(5), self.review_head(&project))
                    .await
                    .ok()
                    .flatten()
            }
            _ => None,
        };
        if build.is_none() && head.is_none() {
            return None;
        }
        Some(format!(
            "build={} HEAD={}",
            build.as_deref().unwrap_or("?"),
            head.as_deref().unwrap_or("?")
        ))
    }

    pub(crate) async fn qa_skip_reason(&self, pid: &str) -> Option<String> {
        if let Some(lock) = self.qa_runs.lock().await.get(pid)
            && lock.try_lock().is_err()
        {
            return Some(format!("{QA_SKIPPED} for {pid}: a run is already active"));
        }
        let blocked = self
            .store()
            .get_meta(&format!("qa:blocked:{pid}"))
            .ok()
            .flatten()
            .filter(|value| !value.is_empty())?;
        let current = self.qa_build(pid).await?;
        (blocked == current).then(|| unchanged_build_note(pid, &current))
    }
}

// A successful QA verdict about a site's login wall belongs to wi-66 auth backoff.
fn qa_provider_unavailable(err: &CategorizerError) -> bool {
    // Assistant output may describe an app-side 429 or unavailable model.
    // Only classify the harness diagnostic, never the salvaged scorecard.
    let detail = err.to_string();
    let end = [
        "\nstdout: ",
        "\npre-tool text: ",
        "\nlast assistant text: ",
        "\nresult: ",
    ]
    .iter()
    .filter_map(|marker| detail.find(marker))
    .min()
    .unwrap_or(detail.len());
    let msg = detail[..end].to_ascii_lowercase();
    ["agy", "codex"].iter().any(|h| {
        msg.contains(&format!("does not have online harness `{h}`"))
            || (msg.contains(&format!("external harness `{h}`"))
                && (anvil_categorizer::classify_quota_exhaustion_error(&msg).is_some()
                    || msg.contains(&format!("failed to spawn {h}"))
                    || msg.contains(&format!("{h} not found"))
                    || [
                        "no such file or directory",
                        "not installed",
                        "model unavailable",
                        "model is unavailable",
                        "provider unavailable",
                        "http 503",
                    ]
                    .iter()
                    .any(|term| msg.contains(term))))
    })
}

#[async_trait]
impl<M: Model + Clone + 'static> HumanTrierAgent for HarnessHumanTrierAgent<M> {
    fn model_name(&self) -> Option<&str> {
        self.models.fallback_model_name()
    }

    fn resolved_model_name(&self) -> Option<String> {
        self.models.effective_model_name(SLOT_HUMAN_TRIER)
    }

    async fn handle_operator_request(
        &self,
        req: HumanTrierRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<HumanTrierOutput> {
        self.run_guarded(req, events, true).await
    }

    async fn handle(
        &self,
        req: HumanTrierRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<HumanTrierOutput> {
        let manual = req.reply_context.is_some();
        self.run_guarded(req, events, manual).await
    }
}

impl<M: Model + Clone + 'static> HarnessHumanTrierAgent<M> {
    async fn run_guarded(
        &self,
        req: HumanTrierRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
        manual: bool,
    ) -> CategorizerResult<HumanTrierOutput> {
        let Some(pid) = req.project_id.clone() else {
            return self.run_routed(req, events, manual).await;
        };
        // The lock covers both attempts and drops on cancellation. Different
        // projects can still run concurrently, including on the same worker.
        let lock = self
            .runtime
            .qa_runs
            .lock()
            .await
            .entry(pid.clone())
            .or_default()
            .clone();
        let _guard = lock.try_lock().map_err(|_| {
            CategorizerError::Other(format!("{QA_SKIPPED} for {pid}: a run is already active"))
        })?;
        let key = format!("qa:blocked:{pid}");
        let build = self.runtime.qa_build(&pid).await;
        let blocked = self
            .runtime
            .store()
            .get_meta(&key)
            .ok()
            .flatten()
            .filter(|s| !s.is_empty());
        if !manual
            && let Some(current) = &build
            && blocked.as_ref() == Some(current)
        {
            return Err(CategorizerError::Other(unchanged_build_note(&pid, current)));
        }
        let result = self.run_routed(req, events, manual).await;
        let hold = !manual
            && match &result {
                Ok(out) => out.verdict.eq_ignore_ascii_case("blocked"),
                Err(err) => retryable_agy_failure(err),
            };
        if (hold || blocked.is_some())
            && let Err(err) = self.runtime.store().set_meta(
                &key,
                if hold {
                    build.as_deref().unwrap_or_default()
                } else {
                    ""
                },
            )
        {
            tracing::warn!(%pid, %err, "Failed to save Human Trier retry state");
        }
        result
    }

    async fn run_routed(
        &self,
        mut req: HumanTrierRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
        manual: bool,
    ) -> CategorizerResult<HumanTrierOutput> {
        if manual
            && (req
                .model_override
                .as_deref()
                .is_some_and(|m| !m.trim().is_empty())
                || req
                    .harness_override
                    .as_deref()
                    .is_some_and(|h| !h.trim().is_empty()))
        {
            if req
                .model_override
                .as_deref()
                .is_none_or(|m| m.trim().is_empty())
            {
                let harness = req
                    .harness_override
                    .as_deref()
                    .and_then(HarnessKind::parse_loose);
                for target in [QaTarget::GEMINI, QaTarget::CODEX] {
                    if harness == Some(target.harness) {
                        target.pin(&mut req);
                    }
                }
            }
            return self.handle_once(req, events, false, None).await;
        }
        if !self.runtime.registry().model_routing().active() {
            return self.handle_once(req, events, false, None).await;
        }
        let target = self
            .runtime
            .qa_target(req.project_id.as_deref(), req.target_node.as_deref(), false)
            .await
            .ok_or_else(|| CategorizerError::Other(QA_DEFERRED.into()))?;
        target.pin(&mut req);
        let mut previous_failure = None;
        if target == QaTarget::GEMINI {
            match self.handle_once(req.clone(), events, true, None).await {
                Err(err) if retryable_agy_failure(&err) => {
                    // Eligibility was checked at the failure site. Never retry a fallback.
                    previous_failure = Some(err.to_string());
                    QaTarget::CODEX.pin(&mut req);
                }
                Err(err) if qa_provider_unavailable(&err) => {
                    let next = self
                        .runtime
                        .qa_target(req.project_id.as_deref(), req.target_node.as_deref(), true)
                        .await
                        .ok_or_else(|| CategorizerError::Other(QA_DEFERRED.into()))?;
                    next.pin(&mut req);
                }
                other => return other,
            }
        }
        self.handle_once(req, events, true, previous_failure.as_deref())
            .await
    }
}

impl<M: Model + Clone + 'static> HarnessHumanTrierAgent<M> {
    async fn handle_once(
        &self,
        mut req: HumanTrierRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
        automatic: bool,
        previous_failure: Option<&str>,
    ) -> CategorizerResult<HumanTrierOutput> {
        let target_project = req
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ProjectId::new);

        // Normalize & default `profile_id` to the built-in Shared Agent Hall `human-trier` profile
        // so ad-hoc runs inherit operator customizations and light up the unified Agent Hall bay!
        let active_profile_id = match req.profile_id.as_deref().map(str::trim) {
            Some(id) if !id.is_empty() && !id.eq_ignore_ascii_case("human_trier") => id.to_string(),
            _ => anvil_projects::BUILTIN_HUMAN_TRIER_PROFILE_ID.to_string(),
        };
        req.profile_id = Some(active_profile_id.clone());

        let identity_for_lookup = self.runtime.identity();
        let default_worker_hint = if identity_for_lookup.label.trim().is_empty() {
            identity_for_lookup.node_id.as_str()
        } else {
            identity_for_lookup.label.as_str()
        };
        let lookup_worker_hint = req
            .target_node
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_worker_hint);
        let project_lookup: CategorizerResult<Option<Project>> = match target_project.as_ref() {
            Some(pid) => load_trier_project(&self.runtime.registry(), pid, lookup_worker_hint)
                .await
                .map(Some),
            None => Ok(None),
        };
        let project_record_preview = project_lookup.as_ref().ok().and_then(|p| p.as_ref());
        let project_tuning = project_record_preview
            .and_then(|p| p.properties.tuning_for_agent(&active_profile_id))
            .cloned();

        // Hydrate any unset persona, origin, URL, launch_hint, node, harness, and model defaults
        // with strict precedence: per-call arg -> per-project agent tuning -> project preview/launch
        // default -> Shared Agent Hall profile default (zero cross-project bleed!).
        // Never allow a lower-precedence layer's harness to override a higher-precedence model's
        // inferred harness, nor pull a lower-precedence model across a higher-precedence harness switch.
        let parse_layer_harness = |h: Option<&str>, m: Option<&str>| -> Option<Option<HarnessKind>> {
            if let Some(raw) = h.map(str::trim).filter(|s| !s.is_empty()) {
                if raw.eq_ignore_ascii_case("native") || raw.eq_ignore_ascii_case("default") {
                    return Some(None);
                }
                return HarnessKind::parse_loose(raw).map(Some);
            }
            if let Some(raw_m) = m.map(str::trim).filter(|s| !s.is_empty()) {
                let lower = raw_m.to_ascii_lowercase();
                if lower.starts_with("local/") || lower.starts_with("ollama/") {
                    return Some(None);
                }
                if let Some(inferred) = infer_specialist_harness_from_model(Some(raw_m)) {
                    return Some(Some(inferred));
                }
            }
            None
        };

        if let Some(ref tuning) = project_tuning {
            let higher_harness_target = parse_layer_harness(
                req.harness_override.as_deref(),
                req.model_override.as_deref(),
            );
            let tuning_harness_target = parse_layer_harness(
                tuning.harness_override.as_deref(),
                tuning.model_override.as_deref(),
            );
            if req.target_url.is_none() {
                req.target_url = tuning.target_url.clone();
            }
            if req.launch_hint.is_none() {
                req.launch_hint = tuning.launch_hint.clone();
            }
            if req.target_node.is_none() {
                req.target_node = tuning.target_node.clone();
            }
            if req.harness_override.is_none() && higher_harness_target.is_none() {
                req.harness_override = tuning.harness_override.clone();
            }
            let same_or_unset_harness = higher_harness_target.is_none()
                || tuning_harness_target.is_none()
                || higher_harness_target == tuning_harness_target;
            if req.model_override.is_none() && same_or_unset_harness {
                req.model_override = tuning.model_override.clone();
            }
        }
        if let Some(proj) = project_record_preview {
            if req.target_url.is_none() {
                req.target_url = proj.properties.preview_url.clone();
            }
            if req.launch_hint.is_none() {
                req.launch_hint = proj.properties.launch_hint.clone();
            }
        }
        {
            let lookup_pid = target_project
                .clone()
                .unwrap_or_else(|| ProjectId::new(anvil_projects::GLOBAL_AGENT_SCOPE));
            if let Ok(Some(profile)) = self
                .runtime
                .registry()
                .get_agent_profile(&lookup_pid, &active_profile_id)
                .await
            {
                let higher_harness_target = parse_layer_harness(
                    req.harness_override.as_deref(),
                    req.model_override.as_deref(),
                );
                let profile_harness_target = parse_layer_harness(
                    profile.harness.map(|h| h.as_str()),
                    profile.model.as_deref(),
                );
                if req.persona_name.is_none() {
                    req.persona_name = Some(profile.name.clone());
                }
                if req.persona_instructions.is_none() && !profile.job_instructions.trim().is_empty()
                {
                    req.persona_instructions = Some(profile.job_instructions.clone());
                }
                if req.origin.is_none() {
                    req.origin = Some(profile.origin.as_str().to_string());
                }
                if req.target_url.is_none() {
                    req.target_url = profile.target_url.clone();
                }
                if req.launch_hint.is_none() {
                    req.launch_hint = profile.launch_hint.clone();
                }
                if req.harness_override.is_none() && higher_harness_target.is_none() {
                    req.harness_override = profile.harness.map(|h| h.as_str().to_string());
                }
                let same_or_unset_harness = higher_harness_target.is_none()
                    || profile_harness_target.is_none()
                    || higher_harness_target == profile_harness_target;
                if req.model_override.is_none() && same_or_unset_harness {
                    req.model_override = profile.model.clone();
                }
            }
        }

        let explicit_target_node = req
            .target_node
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let browser_profile = sanitize_profile_slug(&format!(
            "trier-{}",
            target_project
                .as_ref()
                .map(|p| p.as_str())
                .unwrap_or("general")
        ));

        let composed = compose_project_contexts_for_agent(
            &self.runtime.registry(),
            target_project.as_ref(),
            &[],
            &[],
            CompositionRole::HumanTrier,
            req.harness_override.as_deref(),
            req.model_override.as_deref(),
            Some(&active_profile_id),
        )
        .await;

        let origin_tag = req
            .origin
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("builtin");
        let persona_badge = match req
            .persona_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(name) => format!("Human Trier · {name} [{origin_tag}]"),
            None => "Human Trier".to_string(),
        };

        // Route to an external worker harness (`claude`, `agy`, `pi`, `codex`, `master`) whenever
        // requested explicitly or implied by a non-OpenAI/non-local model slug. Resolve the target
        // BEFORE constructing the base system prompt so external worker harnesses NEVER inherit
        // Anvil-native tool instructions (`open_target_app`, `deploy_feedback_packet`, etc.).
        let (external_harness, effective_model_override) = resolve_trier_execution_target(
            req.harness_override.as_deref(),
            req.model_override.as_deref(),
        )
        .map_err(CategorizerError::Other)?;

        let base_trier_prompt = if external_harness.is_some() {
            self.runtime
                .resolve_live_prompt("human_trier_external", HUMAN_TRIER_EXTERNAL_SYSTEM_PROMPT)
        } else {
            self.runtime
                .resolve_live_prompt("human_trier", HUMAN_TRIER_SYSTEM_PROMPT)
        };
        let mut system_prompt = if composed.prompt_markdown.is_empty() {
            base_trier_prompt
        } else {
            format!("{base_trier_prompt}\n\n{}", composed.prompt_markdown)
        };
        if let Some(persona_instr) = req
            .persona_instructions
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            system_prompt.push_str(&format!(
                "\n\n## Active User Persona ({persona_badge})\n\
                 Adopt this exact human-user mindset, level of expertise, and evaluation priorities while strictly maintaining the zero-code-edit black-box boundary:\n\
                 {persona_instr}\n"
            ));
        }
        if let Some(proj_id_str) = target_project.as_ref().map(|p| p.as_str())
            && let Some(tuning_instr) = project_tuning
                .as_ref()
                .and_then(|t| t.instructions.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            system_prompt.push_str(&format!(
                "\n\n## Project-Specific QA Tuning (`{proj_id_str}` × `{active_profile_id}` — Strictly Scoped)\n\
                 These standing instructions apply ONLY to `{proj_id_str}` and never carry over to other projects:\n\
                 {tuning_instr}\n"
            ));
        }

        let worker_model = external_harness.map(|harness| {
            resolve_harness_model_slug(harness, effective_model_override.as_deref())
        });
        let native_model = external_harness.is_none().then(|| {
            self.models
                .resolve_with_override(effective_model_override.as_deref(), SLOT_HUMAN_TRIER)
        });
        let requested_model = worker_model
            .clone()
            .or_else(|| effective_model_override.clone());
        let execution_model = external_harness
            .zip(worker_model.as_deref())
            .map(|(harness, model)| format!("{harness}:{model}"))
            .or_else(|| native_model.as_ref().map(|model| model.name().to_owned()));
        let active_persona_name = req
            .persona_name
            .clone()
            .unwrap_or_else(|| "Human Trier".to_string());
        let bay_project_id = target_project
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| "*".to_string());
        let trigger = format!("human_trier:{}", req.topic);
        let hall_call_id = req.call_id.clone();
        let hall_update =
            |status: &str, summary: String| CategorizerEvent::SpecialistAgentUpdated {
                call_id: Some(hall_call_id.clone()),
                requested_model: requested_model.clone(),
                project_id: bay_project_id.clone(),
                profile_id: active_profile_id.clone(),
                profile_name: active_persona_name.clone(),
                trigger: trigger.clone(),
                access: "read_only".to_string(),
                status: status.to_string(),
                target_harness: external_harness.map(|h| h.as_str().to_string()),
                skills: Vec::new(),
                summary,
                findings: Vec::new(),
                model: execution_model.clone(),
                input_tokens: 0,
                output_tokens: 0,
            };
        let reply_context = req.reply_context.clone();
        let project_id = req.project_id.clone();
        let call_id = req.call_id.clone();
        let burst_id = req.burst_id.clone();
        if let Some(events) = events {
            let _ = events.send(CategorizerEvent::ResponderStarted {
                call_id: call_id.clone(),
                burst_id: burst_id.clone(),
                lane: "human_trier".to_string(),
                project_id: project_id.clone(),
                model: execution_model.clone(),
                uses_global_context: reply_context.is_some(),
                input_preview: req.directive.clone(),
                context_preview: req.global_context.render_for_prompt(),
            });
        }
        if let Some(events) = events {
            let _ = events.send(hall_update(
                "running",
                format!("Testing {} ({})", bay_project_id, req.topic),
            ));
        }
        let result = async {
            let project_record = project_lookup?;
            if let Some(ref proj) = project_record
                && proj.properties.is_agent_disabled(&active_profile_id)
            {
                return Err(CategorizerError::Other(format!(
                    "Human Trier profile `{active_profile_id}` is disabled for project `{}` in per-project tuning",
                    proj.id
                )));
            }

            let resolved_project_ws = if let Some(ref proj) = project_record {
                let workers = self.runtime.workers();
                let identity = self.runtime.identity();
                Some(
                    resolve_and_verify_trier_project_workspace(
                        &workers,
                        identity.node_id.as_str(),
                        identity.label.as_str(),
                        proj,
                        explicit_target_node.as_deref(),
                        external_harness,
                    )
                    .await
                    .map_err(CategorizerError::Other)?,
                )
            } else {
                None
            };

            let workspace_root: Option<PathBuf> = resolved_project_ws
                .as_ref()
                .and_then(|ws| ws.local_workspace_root.clone());
            let ops_cwd: Option<String> = resolved_project_ws
                .as_ref()
                .map(|ws| ws.binding.path.clone());
            let default_node: Option<String> = resolved_project_ws
                .as_ref()
                .map(|ws| ws.binding.worker_id.to_string())
                .or_else(|| explicit_target_node.clone());

            if let (Some(exec_harness), Some(worker_model)) =
                (external_harness, worker_model.as_deref())
            {
                return self
                    .run_via_worker_harness(
                        exec_harness,
                        worker_model,
                        &req,
                        target_project.as_ref(),
                        project_record.as_ref().map(|p| p.summary.as_str()),
                        resolved_project_ws.map(|ws| ws.binding),
                        workspace_root.as_deref(),
                        default_node.as_deref(),
                        &system_prompt,
                        &persona_badge,
                        events,
                        automatic,
                        previous_failure,
                    )
                    .await;
            }

            let tool_calls_executed = Arc::new(AtomicUsize::new(0));
            let observations: Arc<StdMutex<Vec<HumanTrierObservation>>> =
                Arc::new(StdMutex::new(Vec::new()));
            let steps_taken: Arc<StdMutex<Vec<HumanTrierStepRecord>>> =
                Arc::new(StdMutex::new(Vec::new()));
            let captured_screenshots: Arc<StdMutex<Vec<String>>> =
                Arc::new(StdMutex::new(Vec::new()));
            let session_slug = format!("trier-{}", &Uuid::new_v4().simple().to_string()[..10]);
            let deployed_slot: Arc<StdMutex<Option<DeployedFeedbackState>>> =
                Arc::new(StdMutex::new(None));
            let packet_sent = Arc::new(AtomicBool::new(false));

            let steps_taken_hook = Arc::clone(&steps_taken);
            let hook = FactoryToolCapabilityHook::new(
                "anvil-human-trier-capability-hook",
                format!("agent_hall:{active_profile_id}"),
                req.call_id.clone(),
                events.cloned(),
            )
            .with_counter(Arc::clone(&tool_calls_executed))
            .with_clips(180, 220)
            .with_after_tool(move |obs: ToolExecutionObservation<'_>| {
                if obs.tool_name != HumanTrierTool::DeployFeedbackPacket.name()
                    && let Ok(mut trace) = steps_taken_hook.lock()
                {
                    trace.push(HumanTrierStepRecord {
                        step: obs.step_num,
                        tool_name: obs.tool_name.to_string(),
                        action_summary: obs.args_summary.to_string(),
                        outcome_summary: obs.output_summary.to_string(),
                        success: !obs.is_error,
                    });
                }
            });

            let active_model = native_model.expect("native Trier execution target");
            let fallback_name = active_model.name().trim().to_owned();

            // Auto-start a local loopback preview server when `target_url` isn't serving a healthy app
            // yet (including falling back to a free loopback port when the default port is occupied by
            // an unrelated host service).
            let (native_effective_url, _native_preview_guard) = maybe_start_loopback_preview(
                req.target_url.as_deref(),
                req.launch_hint.as_deref(),
                workspace_root.as_deref(),
            )
            .await
            .map_err(CategorizerError::Other)?;
            if let Some(resolved_url) = native_effective_url {
                req.target_url = Some(resolved_url);
            }

            let cache_hook = anvil_categorizer::CachedTokensHook::new("anvil:building:human_trier");
            let cached_tokens = cache_hook.counter();
            let mut builder = Harness::builder(active_model)
                .system_prompt(system_prompt)
                .hook(cache_hook)
                .hook(hook)
                .max_turns(HUMAN_TRIER_MAX_TURNS)
                .parallel_tool_calls(false)
                .tool_timeout(Some(Duration::from_secs(180)));

            for tool in self.build_tools(
                active_profile_id.clone(),
                active_persona_name.clone(),
                target_project.clone(),
                workspace_root.clone(),
                ops_cwd.clone(),
                default_node.clone(),
                browser_profile,
                req.work_ids.clone(),
                req.directive.clone(),
                Arc::clone(&observations),
                Arc::clone(&steps_taken),
                Arc::clone(&captured_screenshots),
                session_slug,
                Arc::clone(&deployed_slot),
                Arc::clone(&packet_sent),
                events.cloned(),
            ) {
                builder = builder.tool_arc(tool);
            }

            let harness = builder.build().map_err(CategorizerError::Harness)?;

            let mut prompt = String::new();
            prompt.push_str("## Human Trier Testing Assignment\n");
            if let Some(ref pid) = target_project {
                prompt.push_str(&format!("- Target Project: `{pid}`"));
                if let Some(ref p) = project_record
                    && !p.summary.trim().is_empty()
                {
                    prompt.push_str(&format!(" — {}", p.summary.trim()));
                }
                prompt.push('\n');
            }
            if let Some(ref node) = default_node {
                prompt.push_str(&format!("- Target Host Node: `{node}`\n"));
            }
            if let Some(ref url) = req.target_url {
                prompt.push_str(&format!("- Starting URL: `{url}`\n"));
            }
            if let Some(ref hint) = req.launch_hint {
                prompt.push_str(&format!("- Launch Hint: `{hint}`\n"));
            }
            if !req.focus_areas.is_empty() {
                prompt.push_str(&format!("- Focus Areas: {}\n", req.focus_areas.join("; ")));
            }
            if let Some(ref q) = req.question {
                prompt.push_str(&format!("- Specific Question To Test & Answer: {q}\n"));
            }
            if !req.work_ids.is_empty() {
                prompt.push_str(&format!(
                    "- Linked Stack Review Checkpoint Work ID(s): [{}]\n",
                    req.work_ids.join(", ")
                ));
            }
            prompt.push_str(&format!(
                "\n### Testing Directive (topic=`{}`)\n{}\n",
                req.topic, req.directive
            ));

            if !req.history_tail.is_empty() {
                prompt.push_str("\n### Recent Conversation Context\n");
                for m in req.history_tail.iter().rev().take(4).rev() {
                    prompt.push_str(&format!("- [{}] {}\n", m.sender, m.content));
                }
            }

            let out = harness
                .run(prompt)
                .await
                .map_err(CategorizerError::Harness)?;

            let mut obs_snap = observations
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let steps_snap = steps_taken
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let deployed = deployed_slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();

            let mut native_incomplete = false;
            let (mut verdict, mut packet_id, mut packet_deployed, deployed_summary, mut completed_work_ids) =
                match deployed {
                    Some(d) => (
                        if d.verdict.trim().is_empty() {
                            native_incomplete = true;
                            "blocked".to_string()
                        } else {
                            d.verdict
                        },
                        Some(d.packet_id),
                        packet_sent.load(Ordering::SeqCst),
                        Some(d.summary),
                        d.completed_work_ids,
                    ),
                    None => {
                    let inferred_verdict = if obs_snap
                        .iter()
                        .any(|o| matches!(o.severity.as_str(), "blocker"))
                    {
                        "blocked".to_string()
                    } else if obs_snap.iter().any(|o| {
                        matches!(
                            o.category.as_str(),
                            "bug" | "visual" | "ux_friction" | "error" | "performance"
                        )
                    }) {
                        "issues_found".to_string()
                    } else if obs_snap.iter().any(|o| o.category == "question") {
                        "needs_clarification".to_string()
                    } else if obs_snap.iter().any(|o| o.category == "pass") {
                        "looks_good".to_string()
                    } else {
                        let fallback_parsed =
                            parse_external_trier_feedback(&out.final_message.content);
                        if fallback_parsed.structured_verdict {
                            fallback_parsed.verdict
                        } else {
                            native_incomplete = true;
                            if obs_snap.is_empty() {
                                obs_snap.push(HumanTrierObservation {
                                    category: "error".to_string(),
                                    severity: "blocker".to_string(),
                                    title: "Incomplete Human Trier run (no deployed packet or passing observations)".to_string(),
                                    what_i_did: "Ran native Human Trier session".to_string(),
                                    what_i_saw: {
                                        let trimmed = out.final_message.content.trim();
                                        if trimmed.is_empty() {
                                            "Session finished without calling deploy_feedback_packet, logging any passing observation, or returning a structured JSON verdict.".to_string()
                                        } else {
                                            trimmed.to_owned()
                                        }
                                    },
                                    expected: Some(
                                        "Call deploy_feedback_packet or record explicit passing observations before completing QA.".to_string(),
                                    ),
                                    evidence: None,
                                });
                            }
                            "blocked".to_string()
                        }
                    };
                    (inferred_verdict, None, false, None, Vec::new())
                }
            };

            // Guaranteed auto-deploy if the Trier finished turns without explicitly calling
            // `deploy_feedback_packet`, so the target Project Manager ALWAYS receives full context!
            if req.auto_deploy_feedback_packet
                && !packet_deployed
                && let Some(ref pid) = target_project
            {
                let auto_id = format!("trier-pkt-{}", &Uuid::new_v4().simple().to_string()[..10]);
                let fallback_summary = {
                    let trimmed = out.final_message.content.trim();
                    if trimmed.is_empty() {
                        format!(
                            "Human Trier completed {} step(s) with {} observation(s).",
                            steps_snap.len(),
                            obs_snap.len()
                        )
                    } else {
                        trimmed.to_owned()
                    }
                };
                let mut body = render_feedback_packet_markdown(
                    &auto_id,
                    &verdict,
                    &fallback_summary,
                    &obs_snap,
                    &steps_snap,
                    &[],
                    None,
                    Some(&req.directive),
                );
                let shots_snap = captured_screenshots
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let session_artifacts = finalize_trier_session_artifacts(
                    &self.runtime,
                    pid,
                    &auto_id,
                    &verdict,
                    &shots_snap,
                    &req.work_ids,
                )
                .await;
                if !session_artifacts.is_empty() {
                    body.push_str(&format_trier_artifacts_markdown(&session_artifacts));
                }
                let completed_ids = record_trier_outcome_on_linked_work_items_with_artifacts(
                    &self.runtime,
                    pid,
                    &req.work_ids,
                    &auto_id,
                    &verdict,
                    &fallback_summary,
                    &obs_snap,
                    &steps_snap,
                    &shots_snap,
                )
                .await;
                completed_work_ids = completed_ids.clone();
                let mut signal = ProjectSignalPacket::new(
                    auto_id.clone(),
                    pid.clone(),
                    ProjectSignalSourceKind::HumanTrier,
                    req.profile_id.clone().unwrap_or_else(|| auto_id.clone()),
                    format!("{persona_badge} ({verdict})"),
                    format!("human_trier:{verdict}"),
                    body,
                );
                signal.completed_work_ids = completed_ids;
                let _ = self
                    .runtime
                    .floor_tx()
                    .send(ProjectFloorTrigger::InternalSignal {
                        project_id: pid.clone(),
                        signal: Box::new(signal),
                    });
                packet_id = Some(auto_id);
                packet_deployed = true;
            } else if !packet_deployed && let Some(ref pid) = target_project {
                // Sync mode (`auto_deploy_feedback_packet = false`): persist session media artifacts
                // and (if work_ids linked) record ANV-23 QA observation evidence (`ANV-31`).
                let sync_pkt_id =
                    format!("trier-sync-{}", &Uuid::new_v4().simple().to_string()[..8]);
                let shots_snap = captured_screenshots
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let _ = finalize_trier_session_artifacts(
                    &self.runtime,
                    pid,
                    &sync_pkt_id,
                    &verdict,
                    &shots_snap,
                    &req.work_ids,
                )
                .await;
                if !req.work_ids.is_empty() {
                    completed_work_ids = record_trier_outcome_on_linked_work_items_with_artifacts(
                        &self.runtime,
                        pid,
                        &req.work_ids,
                        &sync_pkt_id,
                        &verdict,
                        out.final_message.content.trim(),
                        &obs_snap,
                        &steps_snap,
                        &shots_snap,
                    )
                    .await;
                }
            }

            if verdict.trim().is_empty() {
                native_incomplete = true;
                verdict = "blocked".to_string();
            }

            let model = response_model(&out.final_message)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| (!fallback_name.is_empty()).then_some(fallback_name));

            let final_content = {
                let trimmed = out.final_message.content.trim();
                if trimmed.is_empty() {
                    deployed_summary.unwrap_or_default()
                } else {
                    trimmed.to_string()
                }
            };

            if let Some(ev_tx) = events {
                let bay_status = if native_incomplete {
                    "failed"
                } else if verdict == "looks_good" {
                    "pass"
                } else {
                    "findings"
                };
                let _ = ev_tx.send(CategorizerEvent::SpecialistAgentUpdated {
                    call_id: Some(req.call_id.clone()),
                    requested_model: requested_model.clone(),
                    project_id: bay_project_id.clone(),
                    profile_id: active_profile_id.clone(),
                    profile_name: active_persona_name.clone(),
                    trigger: format!("human_trier:{}", req.topic),
                    access: "read_only".to_string(),
                    status: bay_status.to_string(),
                    target_harness: None,
                    skills: Vec::new(),
                    summary: final_content.clone(),
                    findings: obs_snap
                        .iter()
                        .filter(|o| o.category != "pass")
                        .take(5)
                        .map(|o| format!("[{}/{}] {}", o.category, o.severity, o.title))
                        .collect(),
                    model: model.clone(),
                    input_tokens: out.usage.input_tokens,
                    output_tokens: out.usage.output_tokens,
                });
            }

            Ok(HumanTrierOutput {
                content: final_content,
                verdict,
                target_project_id: target_project.map(|p| p.to_string()),
                packet_deployed,
                packet_id,
                observations: obs_snap,
                steps_taken: steps_snap,
                model,
                input_tokens: out.usage.input_tokens,
                output_tokens: out.usage.output_tokens,
                cached_input_tokens: cached_tokens
                    .load(Ordering::SeqCst)
                    .min(out.usage.input_tokens),
                tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
                incomplete_output: native_incomplete,
                completed_work_ids,
            })
        }
        .await;
        if automatic && result.as_ref().is_err_and(retryable_agy_failure) {
            return result;
        }
        let result = if let Some(failure) = previous_failure {
            result.map_err(|err| CategorizerError::Other(format!("{failure}\nCodex fallback failed: {err}")))
        } else if automatic && result.as_ref().is_err_and(qa_provider_unavailable) {
            if external_harness == Some(HarnessKind::Agy)
                && self.runtime.qa_target(project_id.as_deref(), explicit_target_node.as_deref(), true).await.is_some()
            {
                // Do not end this Hall run or emit a terminal failure before its retry.
                return result;
            }
            Err(CategorizerError::Other(QA_DEFERRED.into()))
        } else {
            result
        };
        if let Err(error) = &result
            && let Some(events) = events
        {
            let _ = events.send(hall_update("failed", error.to_string()));
        }
        if let Some(events) = events {
            if let Ok(out) = &result {
                let cached = out.cached_input_tokens.min(out.input_tokens);
                let _ = events.send(CategorizerEvent::ContextMeasured {
                    call_id: call_id.clone(),
                    lane: "human_trier".to_string(),
                    project_id: project_id.clone(),
                    cached_input_tokens: cached,
                    uncached_input_tokens: out.input_tokens - cached,
                    context_report_json: None,
                    latency_json: None,
                });
            }
            let event = match &result {
                Ok(out) if out.incomplete_output => CategorizerEvent::ResponderFailed {
                    call_id,
                    burst_id,
                    lane: "human_trier".to_string(),
                    project_id,
                    model: out.model.clone().or(execution_model),
                    error: format!(
                        "Human Trier returned incomplete output (verdict={}): {}",
                        out.verdict,
                        out.content
                    ),
                    destination: reply_context
                        .as_ref()
                        .map(|(destination, _)| destination.clone()),
                    message_ids: reply_context.map(|(_, ids)| ids).unwrap_or_default(),
                },
                Ok(out) => CategorizerEvent::ResponderCompleted {
                    call_id,
                    burst_id,
                    lane: "human_trier".to_string(),
                    project_id,
                    model: out.model.clone().or(execution_model),
                    input_tokens: out.input_tokens,
                    output_tokens: out.output_tokens,
                    output_preview: out.content.clone(),
                },
                Err(error) => CategorizerEvent::ResponderFailed {
                    call_id,
                    burst_id,
                    lane: "human_trier".to_string(),
                    project_id,
                    model: execution_model,
                    error: error.to_string(),
                    destination: reply_context
                        .as_ref()
                        .map(|(destination, _)| destination.clone()),
                    message_ids: reply_context.map(|(_, ids)| ids).unwrap_or_default(),
                },
            };
            let _ = events.send(event);
        }
        result
    }
}

/// Canonical runtime bridge wiring Project Manager `dispatch_human_trier` calls straight into
/// the live [`HumanTrierAgent`] (`human_trier`) with real Studio telemetry and async
/// Feedback Packet delivery back to the calling project's Docking Pad (`DOCK`) & PM Inbox Queue.
pub(crate) struct RuntimeProjectHumanTrierBridge {
    runtime: AnvilRuntime,
    trier_agent: Arc<dyn HumanTrierAgent>,
    recent_async_packets: crate::autonomy::SlidingWindowBudget,
}

impl RuntimeProjectHumanTrierBridge {
    pub(crate) fn new(runtime: AnvilRuntime, trier_agent: Arc<dyn HumanTrierAgent>) -> Self {
        Self {
            runtime,
            trier_agent,
            recent_async_packets: crate::autonomy::SlidingWindowBudget::new(
                "async human_trier",
                3,
                Duration::from_secs(60),
            ),
        }
    }

    fn check_async_budget(&self, project_id: &ProjectId) -> std::result::Result<(), String> {
        self.recent_async_packets
            .check_and_record(project_id.as_str())
    }

    async fn run_trier_once(
        runtime: AnvilRuntime,
        trier_agent: Arc<dyn HumanTrierAgent>,
        req: ProjectHumanTrierRequest,
        packet_id: String,
        auto_deploy_feedback_packet: bool,
        events: broadcast::Sender<CategorizerEvent>,
    ) -> std::result::Result<HumanTrierOutput, String> {
        let mut scoped_context = runtime
            .registry()
            .global_context()
            .await
            .unwrap_or_default();
        scoped_context.projects.retain(|p| {
            p.project
                .id
                .as_str()
                .eq_ignore_ascii_case(req.project_id.as_str())
        });
        scoped_context.nodes = runtime.cluster_node_summaries().await;
        scoped_context.quota_summary = None;
        let burst_id = anvil_messages::BurstId::generate();
        let call_id = format!(
            "trier-pm-{}-{}",
            req.project_id,
            &packet_id[..packet_id.len().min(12)]
        );
        let trier_req = HumanTrierRequest {
            reply_context: None,
            call_id: call_id.clone(),
            burst_id: burst_id.clone(),
            project_id: Some(req.project_id.to_string()),
            topic: "pm_qa_dispatch".to_string(),
            directive: req.goal,
            target_url: req.target_url,
            launch_hint: req.launch_hint,
            target_node: req.target_node,
            focus_areas: req.focus_areas,
            question: req.question,
            work_ids: req.work_ids,
            harness_override: req.harness_override,
            model_override: req.model_override,
            profile_id: req.profile_id,
            persona_name: req.persona_name,
            persona_instructions: req.persona_instructions,
            origin: req.origin,
            auto_deploy_feedback_packet,
            history_tail: Vec::new(),
            global_context: scoped_context,
        };

        trier_agent
            .handle(trier_req, Some(&events))
            .await
            .map_err(|err| err.to_string())
    }
}

#[async_trait]
impl ProjectHumanTrierPort for RuntimeProjectHumanTrierBridge {
    async fn automatic_skip_reason(&self, project_id: &ProjectId) -> Option<String> {
        self.runtime.qa_skip_reason(project_id.as_str()).await
    }

    async fn dispatch_human_trier(
        &self,
        req: ProjectHumanTrierRequest,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> std::result::Result<ProjectHumanTrierReport, String> {
        let packet_id = format!("trier-pkt-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let is_sync = req.delivery_mode.eq_ignore_ascii_case("sync");

        if let Some(reason) = self.runtime.qa_skip_reason(req.project_id.as_str()).await {
            return Err(reason);
        }
        let admission = self.runtime.admit_agent_hall()?;
        if !is_sync {
            self.check_async_budget(&req.project_id)?;
            let runtime = self.runtime.clone();
            let trier_agent = Arc::clone(&self.trier_agent);
            let ev_tx = events.clone();
            let pid = req.project_id.clone();
            let pid_display = pid.to_string();
            let pkt_id = packet_id.clone();
            let linked_work_ids = req.work_ids.clone();

            let runtime_track = self.runtime.clone();
            runtime_track.spawn_tracked_agent_hall_task(async move {
                let _admission = admission;
                let outcome = Self::run_trier_once(
                    runtime.clone(),
                    trier_agent,
                    req,
                    pkt_id.clone(),
                    true,
                    ev_tx,
                )
                .await;
                if let Err(err) = outcome {
                    if err.starts_with(QA_SKIPPED) {
                        tracing::info!("{err}");
                        crate::artifact_producer::revert_unassigned_active_work_items(
                            &runtime,
                            &pid,
                            &linked_work_ids,
                            &format!("returned to queue (human_trier skipped: {err})"),
                        )
                        .await;
                        return;
                    }
                    let _ = record_trier_outcome_on_linked_work_items(
                        &runtime,
                        &pid,
                        &linked_work_ids,
                        &pkt_id,
                        "blocked",
                        &format!("Human Trier error: {err}"),
                        &[],
                        &[],
                    )
                    .await;
                    let mut signal = ProjectSignalPacket::new(
                        pkt_id.clone(),
                        pid.clone(),
                        ProjectSignalSourceKind::HumanTrier,
                        pkt_id,
                        "Human Trier (error)",
                        "human_trier:error",
                        format!("Human Trier failed during testing session: {err}"),
                    );
                    signal.completed_work_ids = Vec::new();
                    let _ = runtime
                        .floor_tx()
                        .send(ProjectFloorTrigger::InternalSignal {
                            project_id: pid,
                            signal: Box::new(signal),
                        });
                }
            });

            return Ok(ProjectHumanTrierReport {
                packet_id: packet_id.clone(),
                dispatched_async: true,
                verdict: "running".to_string(),
                summary: format!(
                    "Dispatched Human Trier (`{packet_id}`) to test `{pid_display}` asynchronously. When finished, its full Feedback Packet (steps taken, observations, visual/UX notes) will automatically dock at `{pid_display}`'s PM Inbox Queue."
                ),
                model: self.trier_agent.resolved_model_name(),
                tool_calls_executed: 0,
            });
        }

        // Synchronous delegation: wait for Human Trier and return the full feedback inline while
        // emitting a visual Docking Pad receipt for Iso Studio (without waking a duplicate PM turn).
        let pid = req.project_id.clone();
        let linked_work_ids = req.work_ids.clone();
        let goal_for_packet = req.goal.clone();
        let out = match Self::run_trier_once(
            self.runtime.clone(),
            Arc::clone(&self.trier_agent),
            req,
            packet_id.clone(),
            false,
            events.clone(),
        )
        .await
        {
            Ok(out) => out,
            Err(err) if err.starts_with(QA_SKIPPED) => return Err(err),
            Err(err) => {
                let _ = record_trier_outcome_on_linked_work_items(
                    &self.runtime,
                    &pid,
                    &linked_work_ids,
                    &packet_id,
                    "blocked",
                    &format!("Human Trier error: {err}"),
                    &[],
                    &[],
                )
                .await;
                return Err(err);
            }
        };

        let final_pkt_id = out.packet_id.clone().unwrap_or(packet_id);
        let full_report = render_feedback_packet_markdown(
            &final_pkt_id,
            &out.verdict,
            &out.content,
            &out.observations,
            &out.steps_taken,
            &[],
            None,
            Some(&goal_for_packet),
        );
        let _ = events.send(CategorizerEvent::ProjectSignalEmitted {
            signal_id: final_pkt_id.clone(),
            project_id: pid.to_string(),
            source_kind: ProjectSignalSourceKind::HumanTrier.as_str().to_string(),
            source_id: final_pkt_id.clone(),
            source_label: format!("Human Trier ({})", out.verdict),
            trigger_reason: format!("human_trier_sync:{}", out.verdict),
            summary: full_report.clone(),
            completed_work_ids: if out.verdict.eq_ignore_ascii_case("looks_good") {
                out.completed_work_ids.clone()
            } else {
                Vec::new()
            },
            proposed_work_titles: Vec::new(),
        });

        Ok(ProjectHumanTrierReport {
            packet_id: final_pkt_id,
            dispatched_async: false,
            verdict: out.verdict,
            summary: full_report,
            model: out.model,
            tool_calls_executed: out.tool_calls_executed,
        })
    }
}

/// Record structured ANV-23 Human Trier QA observation evidence on linked work items and
/// transition ONLY eligible items to `Completed` (`ANV-31`).
///
/// Rules enforced here:
/// - Always attaches `WorkVerificationEvidence { kind: "human_trier", ... }` (preserving any
///   existing completion summary independently).
/// - A passing QA observation (`verdict == "looks_good"`) closes `qa_only` work items immediately
///   AND closes `implementation` work items ONLY when `can_qa_close_as_completed()` passes (i.e.
///   required code/test file changes and passing test evidence are already present).
/// - A transient QA run on an undelivered coding item leaves that coding item OPEN so the Project
///   Manager dispatches a builder to deliver the required change.
/// - Non-passing verdicts (`issues_found`, `blocked`) never mark linked work items `Completed`.
fn persist_trier_screenshot(
    runtime: &AnvilRuntime,
    project_id: Option<&ProjectId>,
    session_slug: &str,
    mime_type: &str,
    image_base64: &str,
    screenshots: &Arc<StdMutex<Vec<String>>>,
) {
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(image_base64.trim()) else {
        return;
    };
    if bytes.is_empty() {
        return;
    }
    let ext = if mime_type.contains("jpeg") || mime_type.contains("jpg") {
        "jpg"
    } else if mime_type.contains("webp") {
        "webp"
    } else {
        "png"
    };
    let proj_seg = sanitize_profile_slug(project_id.map(|p| p.as_str()).unwrap_or("general"));
    let base_dir = runtime
        .data_dir()
        .cloned()
        .unwrap_or_else(|| std::env::temp_dir().join("anvil-agentd"))
        .join("evidence")
        .join(proj_seg)
        .join(sanitize_profile_slug(session_slug));
    if std::fs::create_dir_all(&base_dir).is_err() {
        return;
    }
    let next_idx = screenshots.lock().map(|g| g.len() + 1).unwrap_or(1);
    let file_path = base_dir.join(format!("shot-{next_idx:02}.{ext}"));
    if std::fs::write(&file_path, &bytes).is_ok()
        && let Ok(mut guard) = screenshots.lock()
    {
        guard.push(file_path.to_string_lossy().to_string());
    }
}

pub async fn record_trier_outcome_on_linked_work_items(
    runtime: &AnvilRuntime,
    project_id: &ProjectId,
    work_ids: &[String],
    packet_id: &str,
    verdict: &str,
    summary: &str,
    observations: &[HumanTrierObservation],
    steps_taken: &[HumanTrierStepRecord],
) -> Vec<String> {
    record_trier_outcome_on_linked_work_items_with_artifacts(
        runtime,
        project_id,
        work_ids,
        packet_id,
        verdict,
        summary,
        observations,
        steps_taken,
        &[],
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn record_trier_outcome_on_linked_work_items_with_artifacts(
    runtime: &AnvilRuntime,
    project_id: &ProjectId,
    work_ids: &[String],
    packet_id: &str,
    verdict: &str,
    summary: &str,
    observations: &[HumanTrierObservation],
    steps_taken: &[HumanTrierStepRecord],
    screenshots: &[String],
) -> Vec<String> {
    let mut completed_ids = Vec::new();
    if work_ids.is_empty() {
        return completed_ids;
    }
    let reg = runtime.registry();
    let passed = verdict.trim().eq_ignore_ascii_case("looks_good");
    let ev_status = if passed {
        "passed"
    } else if verdict.trim().eq_ignore_ascii_case("issues_found")
        || verdict.trim().eq_ignore_ascii_case("blocked")
    {
        "failed"
    } else {
        "info"
    };
    let clean_summary = if ev_status == "failed" {
        summary.trim().to_owned()
    } else {
        truncate_chars(summary.trim(), 320)
    };
    let obs_detail = format!(
        "Packet {packet_id}: verdict={verdict}, steps={}, observations={}, screenshots={}",
        steps_taken.len(),
        observations.len(),
        screenshots.len()
    );
    let before_shot = if screenshots.len() >= 2 {
        screenshots.first().cloned()
    } else {
        None
    };
    let after_shot = screenshots.last().cloned();

    for wid in work_ids {
        let trimmed = wid.trim();
        if trimmed.is_empty() {
            continue;
        }
        let item_id = WorkItemId::new(trimmed.to_string());
        let mut ev = anvil_projects::WorkVerificationEvidence::new(
            "human_trier",
            format!("Human Trier QA ({verdict})"),
            if clean_summary.is_empty() {
                obs_detail.clone()
            } else {
                clean_summary.clone()
            },
            ev_status,
        );
        ev.before_artifact = before_shot.clone();
        ev.after_artifact = after_shot.clone();
        ev.observed_behavior = Some(obs_detail.clone());
        ev.recorded_by = Some("human_trier".to_string());

        let mut updated_item = match reg
            .record_verification_evidence(project_id, &item_id, ev)
            .await
        {
            Ok(it) => it,
            Err(_) => match reg
                .store()
                .get_work_item(project_id, &item_id)
                .await
                .ok()
                .flatten()
            {
                Some(it) => it,
                None => continue,
            },
        };
        if after_shot.is_some() {
            let mut shot_ev = anvil_projects::WorkVerificationEvidence::new(
                "screenshot_pair",
                if before_shot.is_some() {
                    "UI Before & After Screenshots (Human Trier)".to_string()
                } else {
                    "UI Verification Screenshot (Human Trier)".to_string()
                },
                format!(
                    "Captured {} browser screenshot(s) during QA verification ({verdict}).",
                    screenshots.len()
                ),
                ev_status,
            );
            shot_ev.before_artifact = before_shot.clone();
            shot_ev.after_artifact = after_shot.clone();
            shot_ev.observed_behavior = Some(obs_detail.clone());
            shot_ev.recorded_by = Some("human_trier".to_string());
            if let Ok(it2) = reg
                .record_verification_evidence(project_id, &item_id, shot_ev)
                .await
            {
                updated_item = it2;
            }
        }

        // Attach the evidence without replacing an already failed item's original error.
        if updated_item.status == WorkItemStatus::Failed {
            continue;
        }
        if passed {
            match updated_item.can_qa_close_as_completed() {
                Ok(()) => {
                    let completion_note = format!("[{verdict}] {clean_summary}");
                    if reg
                        .sync_work_status(
                            project_id,
                            &item_id,
                            WorkItemStatus::Completed,
                            Some(completion_note),
                        )
                        .await
                        .is_ok()
                    {
                        completed_ids.push(trimmed.to_string());
                    }
                }
                Err(guard_reason) => {
                    // ANV-31: Transient QA observation passed, but coding/test delivery is still
                    // missing — keep the coding item OPEN (Queued if previously Activated only for QA,
                    // or preserve Active/Queued) and log an explicit lifecycle note.
                    let note = format!(
                        "QA observation recorded ([{verdict}]): {guard_reason}. Coding work remains open until required files/tests are delivered and verified."
                    );
                    let keep_status = if updated_item.status == WorkItemStatus::Active
                        && updated_item.assigned_thread_id.is_none()
                    {
                        WorkItemStatus::Queued
                    } else {
                        updated_item.status
                    };
                    if !matches!(
                        keep_status,
                        WorkItemStatus::Completed | WorkItemStatus::Cancelled
                    ) {
                        let _ = reg
                            .sync_work_status(project_id, &item_id, keep_status, Some(note))
                            .await;
                    }
                }
            }
        } else {
            // Non-passing QA verdict (`issues_found` / `blocked`): leave coding work open for fix.
            let note = format!(
                "Human Trier QA [{verdict}]: {clean_summary}. Item remains open for follow-up."
            );
            let keep_status = if updated_item.status == WorkItemStatus::Active
                && updated_item.assigned_thread_id.is_none()
            {
                WorkItemStatus::Queued
            } else {
                updated_item.status
            };
            if !matches!(
                keep_status,
                WorkItemStatus::Completed | WorkItemStatus::Cancelled
            ) {
                let _ = reg
                    .sync_work_status(project_id, &item_id, keep_status, Some(note))
                    .await;
            }
        }
    }
    completed_ids
}

/// Persist captured screenshots + stitched H.264 MP4 walkthrough video for a Human Trier review
/// into the project's dedicated artifact storage (`Ephemeral` 48h TTL by default so routine QA
/// recordings auto-purge unless saved/pinned by the operator in Chat).
async fn finalize_trier_session_artifacts(
    runtime: &AnvilRuntime,
    project_id: &ProjectId,
    packet_id: &str,
    verdict: &str,
    screenshots: &[String],
    work_ids: &[String],
) -> Vec<anvil_projects::ProjectArtifact> {
    let valid_paths: Vec<PathBuf> = screenshots
        .iter()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .collect();
    if valid_paths.is_empty() {
        return Vec::new();
    }

    let mut stored = Vec::new();
    let work_id = work_ids.first().cloned();
    let store = runtime.artifact_store();
    let registry = runtime.registry();

    // 1. Stitch >= 2 captured frames into an interactive H.264 MP4 walkthrough video via ffmpeg.
    if valid_paths.len() >= 2
        && let Some((mp4_bytes, duration_ms)) =
            crate::artifacts::stitch_screenshots_to_mp4(&valid_paths).await
    {
        let title = format!("Human Trier Walkthrough ({verdict})");
        let caption = format!(
            "{} captured browser frames stitched into walkthrough video for packet `{packet_id}`.",
            valid_paths.len()
        );
        if let Ok(art) = store
            .ingest_bytes(
                &registry,
                &mp4_bytes,
                "mp4",
                Some("video/mp4"),
                crate::artifacts::NewArtifactInput {
                    project_id: project_id.clone(),
                    title,
                    caption: Some(caption),
                    source_kind: anvil_projects::ArtifactSourceKind::HumanTrier,
                    source_id: Some(packet_id.to_string()),
                    backing_project_id: None,
                    work_item_id: work_id.clone(),
                    requested_by_user: false,
                    retention_override: None,
                    duration_ms: Some(duration_ms),
                },
            )
            .await
        {
            stored.push(art);
        }
    }

    // 2. Also ingest up to 6 evenly-spaced key screenshots (always including first & last) so
    //    the operator can inspect crisp full-resolution frames in the Chat Lightbox.
    let selected_indices: Vec<usize> = if valid_paths.len() <= 6 {
        (0..valid_paths.len()).collect()
    } else {
        let mut idxs = Vec::with_capacity(6);
        let last = valid_paths.len() - 1;
        for step in 0..6 {
            let idx = (step * last) / 5;
            if !idxs.contains(&idx) {
                idxs.push(idx);
            }
        }
        idxs
    };
    for (slot, idx) in selected_indices.into_iter().enumerate() {
        let path = &valid_paths[idx];
        let label = if slot == 0 {
            format!("Screenshot #{} (Start)", idx + 1)
        } else if idx == valid_paths.len() - 1 {
            format!("Screenshot #{} (Final)", idx + 1)
        } else {
            format!("Screenshot #{}", idx + 1)
        };
        if let Ok(art) = store
            .ingest_file(
                &registry,
                path,
                crate::artifacts::NewArtifactInput {
                    project_id: project_id.clone(),
                    title: label,
                    caption: Some(format!("Human Trier session `{packet_id}` ({verdict})")),
                    source_kind: anvil_projects::ArtifactSourceKind::HumanTrier,
                    source_id: Some(packet_id.to_string()),
                    backing_project_id: None,
                    work_item_id: work_id.clone(),
                    requested_by_user: false,
                    retention_override: None,
                    duration_ms: None,
                },
            )
            .await
        {
            stored.push(art);
        }
    }

    stored
}

fn format_trier_artifacts_markdown(artifacts: &[anvil_projects::ProjectArtifact]) -> String {
    if artifacts.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n#### Recorded Session Artifacts (Auto-Purges in 48h unless Saved/Pinned)\n\
         The following recordings and key screenshots were saved to this project's dedicated artifact store.\n\
         Call `share_artifact(action=\"publish\", artifact_ids=[...], title=..., summary=...)` to send them directly to the operator in Chat as an interactive media gallery:\n",
    );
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
        "- Quick share hint: `share_artifact(action=\"publish\", artifact_ids=[{}])`\n",
        ids.join(", ")
    ));
    out
}

/// Format a deterministic, context-rich Feedback Packet Markdown document capturing everything the
/// Human Trier just did, saw, and questioned so the Project Manager can decide on changes cleanly.
pub fn render_feedback_packet_markdown(
    packet_id: &str,
    verdict: &str,
    summary: &str,
    observations: &[HumanTrierObservation],
    steps_taken: &[HumanTrierStepRecord],
    open_questions: &[String],
    recommended_focus: Option<&str>,
    dispatch_directive: Option<&str>,
) -> String {
    let mut out = format!(
        "### Human Trier Feedback Packet `{packet_id}` — verdict=`{verdict}`\n\
         - **Tester Summary:** {}\n",
        summary.trim()
    );
    if let Some(scope) = dispatch_directive.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!(
            "- **Original Dispatch Scope / Constraints:** {}\n",
            truncate_chars(scope, 420)
        ));
    }
    if let Some(focus) = recommended_focus.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!("- **Recommended Focus:** {focus}\n"));
    }

    if !observations.is_empty() {
        out.push_str(&format!("\n#### Observations ({})\n", observations.len()));
        for (idx, obs) in observations.iter().enumerate() {
            out.push_str(&format!(
                "{}. **[{} / {}] {}**\n   - What I did: {}\n   - What I saw: {}\n",
                idx + 1,
                obs.severity.to_ascii_uppercase(),
                obs.category,
                obs.title,
                obs.what_i_did,
                obs.what_i_saw
            ));
            if let Some(ref exp) = obs.expected {
                out.push_str(&format!("   - Expected: {exp}\n"));
            }
            if let Some(ref ev) = obs.evidence {
                out.push_str(&format!("   - Evidence: {ev}\n"));
            }
        }
    }

    if !open_questions.is_empty() {
        out.push_str("\n#### Open Questions For Project Manager / Human User\n");
        for q in open_questions {
            out.push_str(&format!("- {q}\n"));
        }
    }

    if !steps_taken.is_empty() {
        out.push_str(&format!(
            "\n#### Chronological Activity Trace ({} step(s) taken by Human Trier)\n",
            steps_taken.len()
        ));
        for step in steps_taken.iter().take(25) {
            let status = if step.success { "ok" } else { "err" };
            out.push_str(&format!(
                "- Step {} [`{}` · {status}] args={} -> {}\n",
                step.step,
                step.tool_name,
                truncate_chars(&step.action_summary.replace('\n', " "), 120),
                truncate_chars(&step.outcome_summary.replace('\n', " "), 160),
            ));
        }
    }

    out
}

/// Strict black-box guard on `run_app_as_user` preventing source-code edits or destructive git/fs
/// mutations while allowing real human app launches, CLI invocations, HTTP probes, and log reads.
pub fn validate_trier_user_command(raw: &str) -> std::result::Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("run_app_as_user requires a non-empty `command`".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    const FORBIDDEN_PATTERNS: &[(&str, &str)] = &[
        ("git commit", "git commit is forbidden for Human Trier"),
        ("git push", "git push is forbidden for Human Trier"),
        ("git reset", "git reset is forbidden for Human Trier"),
        ("git checkout", "git checkout is forbidden for Human Trier"),
        ("git apply", "git apply is forbidden for Human Trier"),
        ("git rebase", "git rebase is forbidden for Human Trier"),
        ("git merge", "git merge is forbidden for Human Trier"),
        (
            "sed -i",
            "in-place file editing (sed -i) is forbidden for Human Trier",
        ),
        (
            "perl -i",
            "in-place file editing (perl -i) is forbidden for Human Trier",
        ),
        (
            "perl -pi",
            "in-place file editing (perl -pi) is forbidden for Human Trier",
        ),
        ("rm -rf /", "destructive rm -rf is forbidden"),
        ("rm -rf .", "destructive rm -rf is forbidden"),
        (
            "cargo fmt",
            "source formatting/editing is forbidden for Human Trier",
        ),
        (
            "cargo fix",
            "source auto-fixing is forbidden for Human Trier",
        ),
    ];
    for (needle, reason) in FORBIDDEN_PATTERNS {
        if lower.contains(needle) {
            return Err(format!("Human Trier black-box policy: {reason}"));
        }
    }
    Ok(())
}

/// Allowlist strictly user-facing documentation and launch manifests for `read_user_docs`.
pub fn is_allowed_user_doc_path(raw: &str) -> bool {
    let norm = raw.trim().replace('\\', "/");
    let clean = norm.trim_start_matches("./");
    if clean.is_empty() || clean.starts_with('/') || clean.contains("..") {
        return false;
    }
    let lower = clean.to_ascii_lowercase();
    let file_name = Path::new(&lower)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if lower.starts_with("docs/") && (lower.ends_with(".md") || lower.ends_with(".txt")) {
        return true;
    }
    if file_name.starts_with("readme")
        || file_name.starts_with("changelog")
        || file_name.starts_with("contributing")
        || file_name.starts_with("usage")
        || file_name.starts_with("docker-compose")
    {
        return true;
    }
    matches!(
        file_name,
        "package.json" | "cargo.toml" | "pyproject.toml" | "makefile" | "justfile" | "dockerfile"
    )
}

fn resolve_safe_rel_path(root: &Path, rel: &str) -> std::result::Result<PathBuf, String> {
    let trimmed = rel.trim().replace('\\', "/");
    let rel_path = Path::new(&trimmed);
    if rel_path.is_absolute() {
        return Err("path must be relative to the project workspace".to_string());
    }
    for comp in rel_path.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err("path traversal outside the project workspace is not allowed".to_string());
        }
    }
    Ok(root.join(rel_path))
}

fn discover_user_facing_docs(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
                continue;
            };
            if path.is_file() && is_allowed_user_doc_path(&name) {
                found.push(name);
            } else if path.is_dir() && name.eq_ignore_ascii_case("docs") {
                if let Ok(doc_entries) = std::fs::read_dir(&path) {
                    for de in doc_entries.flatten() {
                        if let Some(dn) = de.file_name().to_str() {
                            let rel = format!("{name}/{dn}");
                            if de.path().is_file() && is_allowed_user_doc_path(&rel) {
                                found.push(rel);
                            }
                        }
                    }
                }
            }
        }
    }
    found.sort();
    found.truncate(40);
    found
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}…")
}

/// Resolve whether a Human Trier request executes via an external worker harness (`Some(h)`) or
/// via Anvil's in-process `HazyForge/harness` (`None`, supporting OpenAI/Codex `gpt-*`, `local/*`,
/// `ollama/*`, and the configured `SLOT_HUMAN_TRIER` default).
pub fn resolve_trier_execution_target(
    harness_override: Option<&str>,
    model_override: Option<&str>,
) -> std::result::Result<(Option<HarnessKind>, Option<String>), String> {
    let clean_model = model_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(raw_h) = harness_override.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw_h.to_ascii_lowercase();
        if lower == "native" || lower == "default" {
            return Ok((None, clean_model));
        }
        let parsed = HarnessKind::parse_loose(&lower).ok_or_else(|| {
            format!(
                "unsupported Human Trier harness_override `{raw_h}` (expected native|codex|claude|agy|pi|master)"
            )
        })?;
        return Ok((Some(parsed), clean_model));
    }
    if let Some(ref m) = clean_model {
        let lower = m.to_ascii_lowercase();
        if lower.starts_with("local/") || lower.starts_with("ollama/") {
            return Ok((None, Some(m.clone())));
        }
        if let Some(inferred) = infer_specialist_harness_from_model(Some(m.as_str())) {
            return Ok((Some(inferred), Some(m.clone())));
        }
    }
    Ok((None, clean_model))
}

fn resolve_harness_model_slug(harness: HarnessKind, model_override: Option<&str>) -> String {
    let mut profile = anvil_projects::AgentProfile::new_global("_trier", "_trier", "", "");
    if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
        profile = profile.with_model(m);
    }
    profile.effective_model_for_harness(harness)
}

pub struct ParsedExternalTrierFeedback {
    pub verdict: String,
    pub summary: String,
    pub recommended_focus: Option<String>,
    pub open_questions: Vec<String>,
    pub observations: Vec<HumanTrierObservation>,
    pub steps_taken: Vec<HumanTrierStepRecord>,
    /// True only when an explicit valid structured JSON verdict object was parsed.
    pub structured_verdict: bool,
    /// True when output was empty, truncated, mid-turn narration, or missing a required verdict.
    pub incomplete_output: bool,
}

fn incomplete_trier_feedback(reason: &str, raw: &str) -> ParsedExternalTrierFeedback {
    let diagnostic = if raw.is_empty() {
        "(empty output)"
    } else {
        raw
    };
    ParsedExternalTrierFeedback {
        verdict: "blocked".into(),
        summary: format!(
            "Incomplete Human Trier session ({reason} — refusing false-green looks_good):\n{diagnostic}"
        ),
        recommended_focus: None,
        open_questions: Vec::new(),
        observations: vec![HumanTrierObservation {
            category: "error".into(),
            severity: "blocker".into(),
            title: format!("Incomplete Human Trier output ({reason})"),
            what_i_did: "Checked the external Human Trier response".into(),
            what_i_saw: diagnostic.to_owned(),
            expected: Some("A complete fenced JSON verdict and QA summary.".into()),
            evidence: None,
        }],
        steps_taken: Vec::new(),
        structured_verdict: false,
        incomplete_output: true,
    }
}

/// Only a complete, explicit verdict can pass. In particular "0 errors" in a
/// prose scorecard is neither proof of success nor a structured issue report.
pub fn parse_external_trier_feedback(raw: &str) -> ParsedExternalTrierFeedback {
    let trimmed = raw.trim();
    let val = match extract_trier_verdict_json(trimmed) {
        Ok(val) => val,
        Err(reason) => return incomplete_trier_feedback(&reason, raw),
    };
    let Some(verdict) = val["verdict"].as_str() else {
        return incomplete_trier_feedback("JSON schema error: missing or non-string verdict", raw);
    };
    let verdict = verdict.trim().to_ascii_lowercase();
    if !matches!(
        verdict.as_str(),
        "looks_good" | "issues_found" | "blocked" | "needs_clarification"
    ) {
        return incomplete_trier_feedback(
            &format!("JSON schema error: unknown verdict {verdict:?}"),
            raw,
        );
    }
    for key in ["summary", "observations", "steps_taken", "open_questions"] {
        let field = &val[key];
        let (valid, expected) = if key == "summary" {
            (field.is_string(), "a string")
        } else {
            (field.is_array(), "an array")
        };
        if !field.is_null() && !valid {
            return incomplete_trier_feedback(
                &format!("JSON schema error: {key} must be {expected}"),
                raw,
            );
        }
    }
    let explicit_summary = val["summary"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let recommended_focus = val["recommended_focus"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let open_questions = val["open_questions"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let observations: Vec<HumanTrierObservation> = val["observations"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    let title = v["title"].as_str()?.trim();
                    if title.is_empty() {
                        return None;
                    }
                    Some(HumanTrierObservation {
                        category: v["category"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("ux_friction")
                            .to_string(),
                        severity: v["severity"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("medium")
                            .to_string(),
                        title: title.to_string(),
                        what_i_did: v["what_i_did"].as_str().unwrap_or("").trim().to_string(),
                        what_i_saw: v["what_i_saw"].as_str().unwrap_or("").trim().to_string(),
                        expected: v["expected"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                        evidence: v["evidence"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let steps_taken: Vec<HumanTrierStepRecord> = val["steps_taken"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .enumerate()
                .filter_map(|(i, v)| {
                    let action = v["action_summary"].as_str()?.trim();
                    if action.is_empty() {
                        return None;
                    }
                    Some(HumanTrierStepRecord {
                        step: v["step"].as_u64().map(|n| n as usize).unwrap_or(i + 1),
                        tool_name: v["tool_name"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("browser")
                            .to_string(),
                        action_summary: action.to_string(),
                        outcome_summary: v["outcome_summary"]
                            .as_str()
                            .unwrap_or("")
                            .trim()
                            .to_string(),
                        success: v["success"].as_bool().unwrap_or(true),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    if verdict == "looks_good"
        && explicit_summary.is_none()
        && observations.is_empty()
        && steps_taken.is_empty()
    {
        return incomplete_trier_feedback(
            "JSON schema error: looks_good requires a summary or evidence",
            raw,
        );
    }
    ParsedExternalTrierFeedback {
        verdict,
        summary: explicit_summary.unwrap_or_else(|| trimmed.to_owned()),
        recommended_focus,
        open_questions,
        observations,
        steps_taken,
        structured_verdict: true,
        incomplete_output: false,
    }
}

// Normalize only the report keys. Reject duplicates before a later value can
// overwrite a conflicting verdict (including identical spellings).
struct ReportFields;

impl<'de> serde::de::Visitor<'de> for ReportFields {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a Human Trier JSON object")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Value, A::Error> {
        let mut fields = serde_json::Map::new();
        while let Some((key, value)) = map.next_entry::<String, Value>()? {
            let key = key.trim().to_ascii_lowercase();
            if fields.insert(key.clone(), value).is_some() {
                return Err(serde::de::Error::custom(format!("duplicate field {key:?}")));
            }
        }
        Ok(Value::Object(fields))
    }
}

fn parse_report_object(body: &str) -> std::result::Result<Value, String> {
    use serde::Deserializer;
    let mut de = serde_json::Deserializer::from_str(body);
    de.deserialize_map(ReportFields)
        .and_then(|value| de.end().map(|_| value))
        .map_err(|err| format!("JSON parse error: {err}"))
}

fn extract_trier_verdict_json(raw: &str) -> std::result::Result<Value, String> {
    if raw.is_empty() || (raw.starts_with('(') && raw.contains("completed with no assistant text"))
    {
        return Err("empty harness output".into());
    }
    // Pair fences by line so inline backticks (even in a JSON string) do
    // not consume the next opening fence. Never parse inside an unclosed fence.
    let mut blocks = Vec::new();
    let mut open: Option<(usize, bool)> = None;
    let mut offset = 0;
    let mut tail_start = 0;
    for line in raw.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let Some(info) = line.trim().strip_prefix("```") else {
            continue;
        };
        if let Some((body_start, eligible)) = open {
            if info.is_empty() {
                if eligible {
                    blocks.push(raw[body_start..start].trim());
                }
                open = None;
                tail_start = offset;
            }
        } else {
            open = Some((
                offset,
                info.trim().is_empty() || info.trim().eq_ignore_ascii_case("json"),
            ));
        }
    }
    if let Some((start, true)) = open
        && let Err(err) = parse_report_object(raw[start..].trim())
    {
        return Err(format!("truncated output: unclosed code fence, {err}"));
    }
    if open.is_some() {
        return Err("truncated output: unclosed code fence".into());
    }

    // A bare report must consume the entire suffix. Walk from the outside
    // in source order so a nested object in a truncated envelope cannot pass.
    let mut tail = &raw[tail_start..];
    while let Some(start) = tail.find('{') {
        if tail[..start].trim_end().ends_with('[') {
            return Err("JSON schema error: expected a report object, not an array".into());
        }
        let candidate = &tail[start..];
        let mut stream = serde_json::Deserializer::from_str(candidate).into_iter::<Value>();
        match stream.next() {
            Some(Ok(_)) => {
                tail = &candidate[stream.byte_offset()..];
                if tail.trim().is_empty() {
                    return parse_report_object(candidate);
                }
            }
            _ if candidate[1..].trim_start().starts_with('"') => {
                return parse_report_object(candidate);
            }
            _ => tail = &candidate[1..],
        }
    }
    let mut reason = "missing final structured JSON verdict".to_owned();
    for body in blocks.into_iter().rev() {
        if !body.starts_with('{') && !body.to_ascii_lowercase().contains("\"verdict\"") {
            continue;
        }
        match parse_report_object(body) {
            Ok(val) if val.get("verdict").is_some() || val.get("summary").is_some() => {
                return Ok(val);
            }
            // An invalid final report must not resurrect an earlier example pass.
            Err(err) if body.to_ascii_lowercase().contains("verdict") => return Err(err),
            Err(err) => reason = err,
            _ => {}
        }
    }
    Err(reason)
}

struct LoopbackPreviewGuard {
    // Dropped BEFORE `child.start_kill()` so `kill_process_group` discovers all child/grandchild
    // processes (`npm`, `vite`, `node`, `cargo`, `python3`) via `/proc/<pid>/stat` before `sh` exits.
    pgid_guard: Option<anvil_cli_runtime::ProcessGroupKillGuard>,
    child: tokio::process::Child,
}

impl LoopbackPreviewGuard {
    fn spawn(hint: &str, ws: &Path) -> std::io::Result<Self> {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-lc")
            .arg(hint)
            .current_dir(ws)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        anvil_cli_runtime::configure_process_group(&mut cmd);
        let child = cmd.spawn()?;
        let pgid_guard = anvil_cli_runtime::ProcessGroupKillGuard::new(child.id());
        Ok(Self {
            pgid_guard: Some(pgid_guard),
            child,
        })
    }
}

impl std::fmt::Debug for LoopbackPreviewGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopbackPreviewGuard")
            .field("pid", &self.child.id())
            .finish()
    }
}

impl Drop for LoopbackPreviewGuard {
    fn drop(&mut self) {
        if let Some(mut g) = self.pgid_guard.take() {
            g.kill_now();
            drop(g);
        }
        let _ = self.child.start_kill();
    }
}

fn parse_loopback_host_port(raw_url: &str) -> Option<(String, u16)> {
    let trimmed = raw_url.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?.split('?').next()?;
    let (host, port_str) = authority.rsplit_once(':')?;
    let host_norm = host.trim().to_ascii_lowercase();
    if host_norm != "127.0.0.1" && host_norm != "localhost" {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    Some((host_norm, port))
}

fn rewrite_port_in_launch_hint(hint: &str, old_port: u16, new_port: u16) -> Option<String> {
    let old_s = old_port.to_string();
    let new_s = new_port.to_string();
    for (pat, rep) in [
        (format!("--port {old_s}"), format!("--port {new_s}")),
        (format!("--port={old_s}"), format!("--port={new_s}")),
        (format!("-p {old_s}"), format!("-p {new_s}")),
        (format!("PORT={old_s}"), format!("PORT={new_s}")),
        (format!(":{old_s}"), format!(":{new_s}")),
    ] {
        if hint.contains(&pat) {
            return Some(hint.replacen(&pat, &rep, 1));
        }
    }
    None
}

async fn probe_loopback_http_healthy(url: &str) -> bool {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(600))
        .no_proxy()
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    match client.get(url).send().await {
        Ok(resp) => resp.status().is_success() || resp.status().is_redirection(),
        Err(_) => false,
    }
}

async fn maybe_start_loopback_preview(
    target_url: Option<&str>,
    launch_hint: Option<&str>,
    workspace_root: Option<&Path>,
) -> std::result::Result<(Option<String>, Option<LoopbackPreviewGuard>), String> {
    let Some(raw_url) = target_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, None));
    };
    let Some((host, mut port)) = parse_loopback_host_port(raw_url) else {
        return Ok((None, None));
    };
    let tcp_open = tokio::time::timeout(
        Duration::from_millis(350),
        tokio::net::TcpStream::connect((host.as_str(), port)),
    )
    .await
    .is_ok_and(|r| r.is_ok());

    if tcp_open && probe_loopback_http_healthy(raw_url).await {
        // Already serving a healthy HTTP 2xx/3xx app — reuse cleanly without spawning a duplicate!
        return Ok((None, None));
    }

    let Some(hint_raw) = launch_hint.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, None));
    };
    if validate_trier_user_command(hint_raw).is_err() {
        return Ok((None, None));
    }
    let Some(ws) = workspace_root else {
        return Ok((None, None));
    };
    if !ws.is_dir() {
        return Err(format!(
            "Human Trier cannot launch loopback preview `{hint_raw}` for `{raw_url}`: expected workspace directory `{}` does not exist on local node",
            ws.display()
        ));
    }

    let mut effective_hint = hint_raw.to_string();
    let mut effective_url: Option<String> = None;
    if tcp_open {
        // Port is occupied by an unrelated listener (e.g. HTTP 400 Invalid host on :8080).
        // Pick a free ephemeral loopback port and rewrite the launch hint & target URL cleanly!
        let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", 0)) else {
            return Ok((None, None));
        };
        let Ok(addr) = listener.local_addr() else {
            return Ok((None, None));
        };
        let free_port = addr.port();
        drop(listener);
        let Some(rewritten) = rewrite_port_in_launch_hint(hint_raw, port, free_port) else {
            return Ok((None, None));
        };
        effective_hint = rewritten;
        effective_url = Some(raw_url.replacen(&format!(":{port}"), &format!(":{free_port}"), 1));
        port = free_port;
    }

    let Ok(guard) = LoopbackPreviewGuard::spawn(&effective_hint, ws) else {
        return Ok((None, None));
    };
    for _ in 0..35 {
        if tokio::time::timeout(
            Duration::from_millis(200),
            tokio::net::TcpStream::connect((host.as_str(), port)),
        )
        .await
        .is_ok_and(|r| r.is_ok())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    Ok((effective_url, Some(guard)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_box_guards_allow_human_testing_and_block_source_access() {
        assert!(validate_trier_user_command("curl -sS http://127.0.0.1:8080/health").is_ok());
        assert!(validate_trier_user_command("./target/debug/my-cli --help").is_ok());
        assert!(validate_trier_user_command("git commit -m 'hack'").is_err());
        assert!(validate_trier_user_command("sed -i 's/a/b/' src/main.rs").is_err());
        assert!(validate_trier_user_command("rm -rf .").is_err());

        assert!(is_allowed_user_doc_path("README.md"));
        assert!(is_allowed_user_doc_path("docs/getting-started.md"));
        assert!(is_allowed_user_doc_path("package.json"));
        assert!(is_allowed_user_doc_path("Cargo.toml"));
        assert!(!is_allowed_user_doc_path("src/main.rs"));
        assert!(!is_allowed_user_doc_path(
            "crates/anvil-runtime/src/runtime.rs"
        ));
        assert!(!is_allowed_user_doc_path("../secrets.env"));
    }

    #[test]
    fn feedback_packet_markdown_includes_summary_observations_questions_and_steps() {
        let md = render_feedback_packet_markdown(
            "trier-pkt-abc123",
            "issues_found",
            "Tested checkout on desktop and mobile; Submit button clips on 390px.",
            &[HumanTrierObservation {
                category: "visual".into(),
                severity: "high".into(),
                title: "Submit button clipped on mobile".into(),
                what_i_did: "Resized to 390x844 and scrolled to checkout footer".into(),
                what_i_saw: "Right edge of Pay button is cut off".into(),
                expected: Some("Full button visible with comfortable padding".into()),
                evidence: Some("http://127.0.0.1:5173/checkout @ 390x844".into()),
            }],
            &[HumanTrierStepRecord {
                step: 1,
                tool_name: "open_target_app".into(),
                action_summary: "{\"url\":\"http://127.0.0.1:5173\"}".into(),
                outcome_summary: "loaded Checkout".into(),
                success: true,
            }],
            &["Should guest checkout remain enabled without email verification?".into()],
            Some("Fix mobile button overflow first"),
            Some("Report findings only; do not edit files yet."),
        );
        assert!(md.contains("trier-pkt-abc123"));
        assert!(md.contains("Original Dispatch Scope / Constraints"));
        assert!(md.contains("do not edit files yet"));
        assert!(md.contains("Submit button clipped on mobile"));
        assert!(md.contains("Should guest checkout remain enabled"));
        assert!(md.contains("Step 1 [`open_target_app` · ok]"));
    }

    #[test]
    fn resolves_any_model_and_harness_and_parses_external_trier_feedback() {
        // 1. Native models (default, OpenAI small/big, local/Ollama) stay on native HazyForge/harness.
        assert_eq!(
            resolve_trier_execution_target(None, None).unwrap(),
            (None, None)
        );
        assert_eq!(
            resolve_trier_execution_target(None, Some("gpt-6-luna")).unwrap(),
            (None, Some("gpt-6-luna".into()))
        );
        assert_eq!(
            resolve_trier_execution_target(None, Some("local/qwen2.5:3b")).unwrap(),
            (None, Some("local/qwen2.5:3b".into()))
        );
        assert_eq!(
            resolve_trier_execution_target(Some("native"), Some("gpt-6.3-astra")).unwrap(),
            (None, Some("gpt-6.3-astra".into()))
        );

        // 2. Non-OpenAI models automatically route to their owning worker harness (big & small!).
        assert_eq!(
            resolve_trier_execution_target(None, Some("claude-haiku-5-5")).unwrap(),
            (Some(HarnessKind::Claude), Some("claude-haiku-5-5".into()))
        );
        assert_eq!(
            resolve_trier_execution_target(None, Some("google-ai-ultra/gemini-3.5-flash-lite"))
                .unwrap(),
            (
                Some(HarnessKind::Pi),
                Some("google-ai-ultra/gemini-3.5-flash-lite".into())
            )
        );
        assert_eq!(
            resolve_trier_execution_target(None, Some("gemini-4-neon-high")).unwrap(),
            (Some(HarnessKind::Agy), Some("gemini-4-neon-high".into()))
        );
        assert_eq!(
            resolve_trier_execution_target(Some("codex"), Some("gpt-6-luna")).unwrap(),
            (Some(HarnessKind::Codex), Some("gpt-6-luna".into()))
        );

        // 3. Unknown harness fails closed.
        assert!(resolve_trier_execution_target(Some("bogus_harness"), None).is_err());

        // 4. Structured fenced JSON feedback packet parses cleanly.
        let fenced = r#"Here are my findings after testing the globe:
```json
{
  "verdict": "issues_found",
  "summary": "Globe loaded cleanly, but mobile filter drawer overlaps the search box.",
  "recommended_focus": "Fix filter drawer z-index on 390px viewport",
  "open_questions": ["Should zoom reset when switching packs?"],
  "observations": [
    {
      "category": "visual",
      "severity": "high",
      "title": "Mobile filter drawer overlaps search input",
      "what_i_did": "Resized to 390x844 and clicked Filters",
      "what_i_saw": "Filter drawer covered the search text box",
      "expected": "Search box shifts or collapses cleanly",
      "evidence": "http://127.0.0.1:8080/ @ 390x844"
    }
  ],
  "steps_taken": [
    { "step": 1, "tool_name": "browser", "action_summary": "Opened atlas", "outcome_summary": "Loaded 1112 businesses", "success": true }
  ]
}
```"#;
        let parsed = parse_external_trier_feedback(fenced);
        assert_eq!(parsed.verdict, "issues_found");
        assert!(parsed.summary.contains("mobile filter drawer"));
        assert_eq!(parsed.observations.len(), 1);
        assert_eq!(parsed.observations[0].severity, "high");
        assert_eq!(parsed.open_questions.len(), 1);
        assert_eq!(parsed.steps_taken.len(), 1);

        // 5. Prose alone cannot establish a verdict.
        let prose = parse_external_trier_feedback(
            "I clicked the globe zoom button and got a confusing error popup when searching empty text.",
        );
        assert_eq!(prose.verdict, "blocked");
        assert!(prose.summary.contains("confusing error"));
    }

    #[tokio::test]
    async fn trier_load_project_propagates_registry_storage_error_and_missing_project() {
        use anvil_projects::{
            AgentProfile, ComposableContext, GlobalProjectContext, HarnessEventRecord,
            InMemoryKnowledgeBase, InMemoryProjectStore, LeaseState, LocalGitLogReader,
            NewHarnessEvent, NewWorkItem, ProjectError, ProjectProperties, ProjectRegistry,
            ProjectSnapshot, ProjectStack, ProjectStore, ScheduledTask, StackLease, TrackedThread,
            WorkItem,
        };

        struct FailingGetProjectStore {
            inner: InMemoryProjectStore,
            fail_get: bool,
        }

        #[async_trait]
        impl ProjectStore for FailingGetProjectStore {
            async fn upsert_project(&self, project: &Project) -> anvil_projects::Result<()> {
                self.inner.upsert_project(project).await
            }
            async fn get_project(&self, id: &ProjectId) -> anvil_projects::Result<Option<Project>> {
                if self.fail_get {
                    return Err(ProjectError::Store("simulated db outage".into()));
                }
                self.inner.get_project(id).await
            }
            async fn list_projects(&self) -> anvil_projects::Result<Vec<Project>> {
                self.inner.list_projects().await
            }
            async fn touch_project(&self, id: &ProjectId) -> anvil_projects::Result<()> {
                self.inner.touch_project(id).await
            }
            async fn update_project_summary(
                &self,
                project_id: &ProjectId,
                summary: &str,
            ) -> anvil_projects::Result<()> {
                self.inner.update_project_summary(project_id, summary).await
            }
            async fn update_project_properties(
                &self,
                project_id: &ProjectId,
                properties: &ProjectProperties,
            ) -> anvil_projects::Result<Project> {
                self.inner
                    .update_project_properties(project_id, properties)
                    .await
            }
            async fn upsert_thread(&self, thread: &TrackedThread) -> anvil_projects::Result<()> {
                self.inner.upsert_thread(thread).await
            }
            async fn list_threads(
                &self,
                project_id: &ProjectId,
            ) -> anvil_projects::Result<Vec<TrackedThread>> {
                self.inner.list_threads(project_id).await
            }
            async fn upsert_lease(&self, lease: &StackLease) -> anvil_projects::Result<()> {
                self.inner.upsert_lease(lease).await
            }
            async fn get_active_lease(
                &self,
                project_id: &ProjectId,
            ) -> anvil_projects::Result<Option<StackLease>> {
                self.inner.get_active_lease(project_id).await
            }
            async fn list_active_leases(
                &self,
                project_id: &ProjectId,
            ) -> anvil_projects::Result<Vec<StackLease>> {
                self.inner.list_active_leases(project_id).await
            }
            async fn list_leases(
                &self,
                project_id: &ProjectId,
                limit: usize,
            ) -> anvil_projects::Result<Vec<StackLease>> {
                self.inner.list_leases(project_id, limit).await
            }
            async fn upsert_agent_profile(
                &self,
                profile: &AgentProfile,
            ) -> anvil_projects::Result<()> {
                self.inner.upsert_agent_profile(profile).await
            }
            async fn get_agent_profile(
                &self,
                project_id: &ProjectId,
                profile_id: &str,
            ) -> anvil_projects::Result<Option<AgentProfile>> {
                self.inner.get_agent_profile(project_id, profile_id).await
            }
            async fn list_agent_profiles(
                &self,
                project_id: &ProjectId,
            ) -> anvil_projects::Result<Vec<AgentProfile>> {
                self.inner.list_agent_profiles(project_id).await
            }
            async fn list_all_agent_profiles(&self) -> anvil_projects::Result<Vec<AgentProfile>> {
                self.inner.list_all_agent_profiles().await
            }
            async fn delete_agent_profile(
                &self,
                project_id: &ProjectId,
                profile_id: &str,
            ) -> anvil_projects::Result<bool> {
                self.inner.delete_agent_profile(project_id, profile_id).await
            }
            async fn upsert_scheduled_task(
                &self,
                task: &ScheduledTask,
            ) -> anvil_projects::Result<()> {
                self.inner.upsert_scheduled_task(task).await
            }
            async fn get_scheduled_task(
                &self,
                id: &str,
            ) -> anvil_projects::Result<Option<ScheduledTask>> {
                self.inner.get_scheduled_task(id).await
            }
            async fn list_scheduled_tasks(
                &self,
                project_id: Option<&ProjectId>,
            ) -> anvil_projects::Result<Vec<ScheduledTask>> {
                self.inner.list_scheduled_tasks(project_id).await
            }
            async fn delete_scheduled_task(&self, id: &str) -> anvil_projects::Result<bool> {
                self.inner.delete_scheduled_task(id).await
            }
            async fn upsert_composable_context(
                &self,
                ctx: &ComposableContext,
            ) -> anvil_projects::Result<()> {
                self.inner.upsert_composable_context(ctx).await
            }
            async fn get_composable_context(
                &self,
                id: &str,
            ) -> anvil_projects::Result<Option<ComposableContext>> {
                self.inner.get_composable_context(id).await
            }
            async fn list_composable_contexts(
                &self,
            ) -> anvil_projects::Result<Vec<ComposableContext>> {
                self.inner.list_composable_contexts().await
            }
            async fn delete_composable_context(&self, id: &str) -> anvil_projects::Result<bool> {
                self.inner.delete_composable_context(id).await
            }
            async fn get_stack_drain_watermark(
                &self,
                project_id: &ProjectId,
            ) -> anvil_projects::Result<Option<String>> {
                self.inner.get_stack_drain_watermark(project_id).await
            }
            async fn set_stack_drain_watermark(
                &self,
                project_id: &ProjectId,
                work_item_id: &str,
            ) -> anvil_projects::Result<()> {
                self.inner
                    .set_stack_drain_watermark(project_id, work_item_id)
                    .await
            }
            async fn append_harness_event(
                &self,
                event: NewHarnessEvent,
            ) -> anvil_projects::Result<HarnessEventRecord> {
                self.inner.append_harness_event(event).await
            }
            async fn upsert_harness_event(
                &self,
                record: &HarnessEventRecord,
            ) -> anvil_projects::Result<()> {
                self.inner.upsert_harness_event(record).await
            }
            async fn list_harness_events(
                &self,
                project_id: &ProjectId,
                after_seq: u64,
                limit: usize,
            ) -> anvil_projects::Result<Vec<HarnessEventRecord>> {
                self.inner
                    .list_harness_events(project_id, after_seq, limit)
                    .await
            }
            async fn list_recent_harness_events(
                &self,
                project_id: &ProjectId,
                limit: usize,
            ) -> anvil_projects::Result<(Vec<HarnessEventRecord>, u64)> {
                self.inner.list_recent_harness_events(project_id, limit).await
            }
            async fn enqueue_work(
                &self,
                project_id: &ProjectId,
                input: NewWorkItem,
            ) -> anvil_projects::Result<WorkItem> {
                self.inner.enqueue_work(project_id, input).await
            }
            async fn activate_next_work(
                &self,
                project_id: &ProjectId,
            ) -> anvil_projects::Result<Option<WorkItem>> {
                self.inner.activate_next_work(project_id).await
            }
            async fn get_work_item(
                &self,
                project_id: &ProjectId,
                id: &WorkItemId,
            ) -> anvil_projects::Result<Option<WorkItem>> {
                self.inner.get_work_item(project_id, id).await
            }
            async fn update_work_item(&self, item: &WorkItem) -> anvil_projects::Result<()> {
                self.inner.update_work_item(item).await
            }
            async fn settle_work_for_lease(
                &self,
                project_id: &ProjectId,
                lease_id: &str,
                expected_thread_id: Option<&str>,
                work_ids: &[WorkItemId],
                target_status: WorkItemStatus,
                note: Option<&str>,
                release_state: Option<LeaseState>,
            ) -> anvil_projects::Result<(Vec<WorkItem>, StackLease)> {
                self.inner
                    .settle_work_for_lease(
                        project_id,
                        lease_id,
                        expected_thread_id,
                        work_ids,
                        target_status,
                        note,
                        release_state,
                    )
                    .await
            }
            async fn upsert_work_item(&self, item: &WorkItem) -> anvil_projects::Result<()> {
                self.inner.upsert_work_item(item).await
            }
            async fn list_work_items(
                &self,
                project_id: &ProjectId,
            ) -> anvil_projects::Result<Vec<WorkItem>> {
                self.inner.list_work_items(project_id).await
            }
            async fn project_stack(
                &self,
                project_id: &ProjectId,
                recent_terminal_limit: usize,
            ) -> anvil_projects::Result<ProjectStack> {
                self.inner
                    .project_stack(project_id, recent_terminal_limit)
                    .await
            }
            async fn project_snapshot(
                &self,
                project_id: &ProjectId,
                recent_terminal_limit: usize,
            ) -> anvil_projects::Result<Option<ProjectSnapshot>> {
                self.inner
                    .project_snapshot(project_id, recent_terminal_limit)
                    .await
            }
            async fn global_context(
                &self,
                recent_terminal_limit: usize,
            ) -> anvil_projects::Result<GlobalProjectContext> {
                self.inner.global_context(recent_terminal_limit).await
            }
            async fn clear_all(&self) -> anvil_projects::Result<()> {
                self.inner.clear_all().await
            }
        }

        let failing_reg = ProjectRegistry::new(
            Arc::new(FailingGetProjectStore {
                inner: InMemoryProjectStore::new(),
                fail_get: true,
            }),
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(LocalGitLogReader::new()),
        );
        let pid = ProjectId::new("ops-app");
        let storage_err = load_trier_project(&failing_reg, &pid, "trier-host")
            .await
            .unwrap_err()
            .to_string();
        assert!(storage_err.contains("ops-app"), "missing project name: {storage_err}");
        assert!(storage_err.contains("trier-host"), "missing worker name: {storage_err}");
        assert!(
            storage_err.contains("simulated db outage"),
            "get_project storage error must not be swallowed: {storage_err}"
        );

        let missing_reg = ProjectRegistry::new(
            Arc::new(FailingGetProjectStore {
                inner: InMemoryProjectStore::new(),
                fail_get: false,
            }),
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(LocalGitLogReader::new()),
        );
        let missing_err = load_trier_project(&missing_reg, &pid, "trier-host")
            .await
            .unwrap_err()
            .to_string();
        assert!(missing_err.contains("ops-app"), "missing project name: {missing_err}");
        assert!(missing_err.contains("trier-host"), "missing worker name: {missing_err}");
        assert!(
            missing_err.contains("not registered"),
            "missing project error should explain missing registration: {missing_err}"
        );
    }

    #[tokio::test]
    async fn trier_fails_fast_on_unresolved_workspace_and_propagates_blocked_and_error_signal() {
        use anvil_categorizer::{
            ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
        };
        use anvil_projects::{NewWorkItem, TrackedThread};
        use anvil_workers::{
            BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, EphemeralHarnessRunOutput,
            ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit, ThreadSnapshot,
            WorkerHarnessAdapter, WorkspaceCheckResult, WorkspaceEvidence,
        };

        #[derive(Clone)]
        struct CountingModel {
            calls: Arc<AtomicUsize>,
        }
        #[async_trait]
        impl Model for CountingModel {
            fn name(&self) -> &str {
                "counting-mock"
            }
            async fn complete(
                &self,
                _request: ModelRequest,
                _ctx: &RunContext,
            ) -> harness::Result<ModelResponse> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(ModelResponse::text("should never run on unresolved workspace"))
            }
        }

        struct RecordingEphemeralAdapter {
            worker_id: WorkerId,
            harness: HarnessKind,
            calls: Arc<StdMutex<Vec<String>>>,
            reply_text: String,
        }
        #[async_trait]
        impl WorkerHarnessAdapter for RecordingEphemeralAdapter {
            fn worker_id(&self) -> &WorkerId {
                &self.worker_id
            }
            fn harness_kind(&self) -> HarnessKind {
                self.harness
            }
            fn capabilities(&self) -> HarnessCapabilities {
                HarnessCapabilities {
                    harness_kind: self.harness,
                    transport: "test".into(),
                    contract_injection: "test".into(),
                    native_follow_up_queue: false,
                    supports_mid_turn_steer: false,
                    native_plan_stream: false,
                    side_thread_strategy: "test".into(),
                    default_model: "claude-haiku-5-5".into(),
                    persist_external_sessions: None,
                }
            }
            fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
                let (tx, rx) = broadcast::channel(8);
                let _ = tx;
                rx
            }
            fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
                let (tx, rx) = broadcast::channel(8);
                let _ = tx;
                rx
            }
            async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
                let exists = Path::new(path).is_dir();
                Ok(WorkspaceCheckResult {
                    exists,
                    is_git_repo: exists,
                    default_branch: Some("master".into()),
                    git_remote: None,
                })
            }
            async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
                Ok(WorkspaceEvidence {
                    workspace_path: path.into(),
                    exists: Path::new(path).is_dir(),
                    is_git_repo: true,
                    branch: Some("master".into()),
                    head_commit: None,
                    status_short: String::new(),
                    diff_stat: String::new(),
                    changed_files: Vec::new(),
                    recent_commits: Vec::new(),
                    worktrees: Vec::new(),
                })
            }
            async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
                Ok(WorkspaceBinding::on_worker(self.worker_id.clone(), path.to_string()))
            }
            async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn configure_launch_scope(
                &self,
                _: &ProjectId,
                _: BuilderLaunchScope,
            ) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn consult_side_thread(
                &self,
                _: &WorkspaceBinding,
                _: &str,
                _: &str,
            ) -> anvil_workers::Result<String> {
                Ok("unused".into())
            }
            async fn run_ephemeral_specialist(
                &self,
                binding: &WorkspaceBinding,
                spec: &EphemeralHarnessRunSpec,
            ) -> anvil_workers::Result<EphemeralHarnessRunOutput> {
                self.calls.lock().unwrap().push(binding.path.clone());
                Ok(EphemeralHarnessRunOutput {
                    final_text: self.reply_text.clone(),
                    resolved_model: Some(spec.model.clone()),
                    input_tokens: 120,
                    output_tokens: 45,
                    cached_input_tokens: 0,
                })
            }
            async fn discover_external_sessions(
                &self,
                _: &ProjectId,
                _: &WorkspaceBinding,
                _: usize,
            ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
                Ok(Vec::new())
            }
            async fn ensure_managed_thread(
                &self,
                _: &ProjectId,
                _: &WorkspaceBinding,
                _: &str,
            ) -> anvil_workers::Result<TrackedThread> {
                unreachable!()
            }
            async fn dispatch(
                &self,
                _: &ProjectId,
                _: DispatchMode,
                _: &str,
            ) -> anvil_workers::Result<String> {
                unreachable!()
            }
            async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn thread_snapshot(&self, _: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> {
                Ok(None)
            }
            async fn take_delta_since_last_check(
                &self,
                _: &ProjectId,
            ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
                Ok(None)
            }
            async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> {
                Ok(())
            }
        }

        struct CaptureSignalsOrganizer {
            captured: Arc<StdMutex<Vec<(String, ProjectSignalSourceKind, String, String, Vec<String>)>>>,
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
                        signal.completed_work_ids,
                    ));
                }
                Ok(None)
            }
        }

        let tmp = std::env::temp_dir().join(format!(
            "anvil-trier-ws-guard-{}",
            Uuid::new_v4().simple()
        ));
        let real_ws = tmp.join("real-repo");
        std::fs::create_dir_all(&real_ws).unwrap();
        let stale_ws = tmp.join("does-not-exist-stale-repo");

        let captured_signals = Arc::new(StdMutex::new(Vec::new()));
        let runtime = AnvilRuntime::start_with_overrides(
            crate::runtime::AnvilRuntimeConfig {
                data_dir: Some(tmp.clone()),
                node_id: Some("node-trier-guard".into()),
                node_label: Some("trier-host".into()),
                enable_live_llm: false,
                ..crate::runtime::AnvilRuntimeConfig::default()
            },
            crate::runtime::AnvilRuntimeOverrides {
                organizer: Some(Arc::new(CaptureSignalsOrganizer {
                    captured: Arc::clone(&captured_signals),
                })),
                ..crate::runtime::AnvilRuntimeOverrides::default()
            },
        )
        .await
        .unwrap();

        let ephemeral_calls = Arc::new(StdMutex::new(Vec::new()));
        let fake_claude = Arc::new(RecordingEphemeralAdapter {
            worker_id: WorkerId::local(),
            harness: HarnessKind::Claude,
            calls: Arc::clone(&ephemeral_calls),
            reply_text: "```json\n{\"verdict\":\"blocked\",\"summary\":\"Preview port unreachable.\"}\n```"
                .into(),
        });
        runtime.workers().register(fake_claude).await;

        let model_calls = Arc::new(AtomicUsize::new(0));
        let agent = Arc::new(HarnessHumanTrierAgent::new(
            CountingModel {
                calls: Arc::clone(&model_calls),
            },
            runtime.clone(),
        ));
        let bridge = RuntimeProjectHumanTrierBridge::new(
            runtime.clone(),
            Arc::clone(&agent) as Arc<dyn HumanTrierAgent>,
        );

        let reg = runtime.registry();
        reg.register_project(Project::new("unbound-app", "Unbound App"))
            .await
            .unwrap();
        reg.register_project(
            Project::new("stale-app", "Stale App").with_workspace(
                WorkspaceBinding::local(stale_ws.to_string_lossy().to_string())
                    .with_git_verified(true),
            ),
        )
        .await
        .unwrap();
        reg.register_project(
            Project::new("valid-app", "Valid App").with_workspace(
                WorkspaceBinding::local(real_ws.to_string_lossy().to_string())
                    .with_git_verified(true),
            ),
        )
        .await
        .unwrap();

        let make_req = |project_id: &str, harness_override: Option<&str>, target_node: Option<&str>| {
            HumanTrierRequest {
                reply_context: None,
                call_id: format!("call-{}", &Uuid::new_v4().simple().to_string()[..8]),
                burst_id: anvil_messages::BurstId::generate(),
                project_id: Some(project_id.to_string()),
                topic: "qa_check".into(),
                directive: "Verify live app behavior".into(),
                target_url: Some("http://127.0.0.1:4177".into()),
                launch_hint: None,
                target_node: target_node.map(str::to_string),
                focus_areas: Vec::new(),
                question: None,
                work_ids: Vec::new(),
                harness_override: harness_override.map(str::to_string),
                model_override: None,
                profile_id: None,
                persona_name: None,
                persona_instructions: None,
                origin: None,
                auto_deploy_feedback_packet: true,
                history_tail: Vec::new(),
                global_context: anvil_projects::GlobalProjectContext::default(),
            }
        };

        let assert_failed_events_only = |ev_rx: &mut broadcast::Receiver<CategorizerEvent>| {
            let mut saw_failed = false;
            let mut saw_hall_failed = false;
            while let Ok(ev) = ev_rx.try_recv() {
                match ev {
                    CategorizerEvent::ResponderFailed { lane, .. } if lane == "human_trier" => {
                        saw_failed = true;
                    }
                    CategorizerEvent::SpecialistAgentUpdated { status, .. }
                        if status == "failed" =>
                    {
                        saw_hall_failed = true;
                    }
                    CategorizerEvent::ResponderCompleted { lane, .. } if lane == "human_trier" => {
                        panic!("unresolved workspace must NEVER emit ResponderCompleted");
                    }
                    CategorizerEvent::FactoryCapabilityCompleted { success: true, .. } => {
                        panic!("unresolved workspace must NEVER emit FactoryCapabilityCompleted(success=true)");
                    }
                    _ => {}
                }
            }
            assert!(saw_failed, "expected ResponderFailed event");
            assert!(saw_hall_failed, "expected SpecialistAgentUpdated(status=failed)");
        };

        // 1. Missing project (external harness + native) fails fast with project + worker details.
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let err = agent
            .handle(make_req("ghost-app", Some("claude"), None), Some(&ev_tx))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("ghost-app"), "expected project name in error: {err}");
        assert!(err.contains("trier-host"), "expected worker name in error: {err}");
        assert_failed_events_only(&mut ev_rx);

        // 2. Registered project with git_repo=Missing fails fast without /tmp or temp_dir fallback.
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let err = agent
            .handle(make_req("unbound-app", Some("claude"), None), Some(&ev_tx))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("unbound-app"), "expected project name: {err}");
        assert!(err.contains("trier-host"), "expected worker name: {err}");
        assert!(err.contains("missing"), "expected missing binding detail: {err}");
        assert_failed_events_only(&mut ev_rx);

        // 3. Stale/nonexistent local bound path fails fast for BOTH native and external harness.
        for harness_opt in [None, Some("claude")] {
            let (ev_tx, mut ev_rx) = broadcast::channel(64);
            let err = agent
                .handle(make_req("stale-app", harness_opt, None), Some(&ev_tx))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("stale-app"), "expected project name: {err}");
            assert!(
                err.contains(&stale_ws.to_string_lossy().to_string()),
                "expected stale workspace path in error: {err}"
            );
            assert!(err.contains("trier-host"), "expected worker name: {err}");
            assert_failed_events_only(&mut ev_rx);
        }

        // 4. Explicit target_node with no workspace replica fails fast instead of falling back to /tmp.
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let err = agent
            .handle(
                make_req("valid-app", Some("claude"), Some("archlinux")),
                Some(&ev_tx),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("valid-app"), "expected project name: {err}");
        assert!(err.contains("archlinux"), "expected requested worker name: {err}");
        assert!(
            err.contains(&real_ws.to_string_lossy().to_string()),
            "expected configured workspace path in error: {err}"
        );
        assert_failed_events_only(&mut ev_rx);

        // Neither native model nor external harness adapter ran for any unresolved case!
        assert_eq!(model_calls.load(Ordering::SeqCst), 0);
        assert!(
            ephemeral_calls.lock().unwrap().is_empty(),
            "external harness must never be invoked on unresolved workspace"
        );

        // 5. dispatch_human_trier (sync + async) records blocked outcome on linked work item and
        //    emits human_trier:error signal to PM (never completes linked QA item).
        let stale_pid = ProjectId::new("stale-app");
        let wi_sync = reg
            .enqueue(
                &stale_pid,
                NewWorkItem::human_trier_review("QA sync check", "Verify sync failure handling"),
            )
            .await
            .unwrap();
        reg.sync_work_status(&stale_pid, &wi_sync.id, WorkItemStatus::Active, None)
            .await
            .unwrap();

        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let sync_err = bridge
            .dispatch_human_trier(
                ProjectHumanTrierRequest {
                    project_id: stale_pid.clone(),
                    goal: "Sync QA check".into(),
                    target_url: None,
                    launch_hint: None,
                    target_node: None,
                    focus_areas: Vec::new(),
                    question: None,
                    work_ids: vec![wi_sync.id.to_string()],
                    harness_override: Some("claude".into()),
                    model_override: None,
                    profile_id: None,
                    persona_name: None,
                    persona_instructions: None,
                    origin: None,
                    delivery_mode: "sync".into(),
                },
                &ev_tx,
            )
            .await
            .unwrap_err();
        assert!(sync_err.contains("stale-app"), "sync error must name project: {sync_err}");
        assert!(
            sync_err.contains(&stale_ws.to_string_lossy().to_string()),
            "sync error must name expected path: {sync_err}"
        );
        assert_failed_events_only(&mut ev_rx);

        let sync_item_after = reg
            .store()
            .get_work_item(&stale_pid, &wi_sync.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            sync_item_after.status,
            WorkItemStatus::Queued,
            "sync unresolved workspace must NOT complete QA item"
        );
        assert!(
            sync_item_after
                .verification_evidence
                .iter()
                .any(|e| e.kind == "human_trier" && e.status == "failed" && e.title.contains("blocked")),
            "expected blocked/failed human_trier evidence on sync linked item: {:?}",
            sync_item_after.verification_evidence
        );

        let wi_async = reg
            .enqueue(
                &stale_pid,
                NewWorkItem::human_trier_review("QA async check", "Verify async error signal"),
            )
            .await
            .unwrap();
        reg.sync_work_status(&stale_pid, &wi_async.id, WorkItemStatus::Active, None)
            .await
            .unwrap();
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let async_rep = bridge
            .dispatch_human_trier(
                ProjectHumanTrierRequest {
                    project_id: stale_pid.clone(),
                    goal: "Async QA check".into(),
                    target_url: None,
                    launch_hint: None,
                    target_node: None,
                    focus_areas: Vec::new(),
                    question: None,
                    work_ids: vec![wi_async.id.to_string()],
                    harness_override: Some("claude".into()),
                    model_override: None,
                    profile_id: None,
                    persona_name: None,
                    persona_instructions: None,
                    origin: None,
                    delivery_mode: "async_packet".into(),
                },
                &ev_tx,
            )
            .await
            .unwrap();
        assert!(async_rep.dispatched_async);

        // Wait briefly for the spawned async trier task to fail fast and dock `human_trier:error`.
        for _ in 0..40 {
            if !captured_signals.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_failed_events_only(&mut ev_rx);
        let signals = captured_signals.lock().unwrap().clone();
        assert!(
            signals.iter().any(|(pid, kind, reason, body, completed)| {
                pid == "stale-app"
                    && *kind == ProjectSignalSourceKind::HumanTrier
                    && reason == "human_trier:error"
                    && body.contains(&stale_ws.to_string_lossy().to_string())
                    && completed.is_empty()
            }),
            "expected human_trier:error PM signal with stale path and empty completed_work_ids: {signals:?}"
        );
        let async_item_after = reg
            .store()
            .get_work_item(&stale_pid, &wi_async.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(async_item_after.status, WorkItemStatus::Queued);
        assert!(
            async_item_after
                .verification_evidence
                .iter()
                .any(|e| e.kind == "human_trier" && e.status == "failed" && e.title.contains("blocked")),
            "expected blocked/failed evidence on async linked item: {:?}",
            async_item_after.verification_evidence
        );

        // 6. Control check: valid local workspace runs on the exact verified path (not /tmp),
        //    and a `blocked` verdict reports FactoryCapabilityCompleted(success=false).
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let out = agent
            .handle(make_req("valid-app", Some("claude"), None), Some(&ev_tx))
            .await
            .unwrap();
        assert_eq!(out.verdict, "blocked");
        assert_eq!(
            ephemeral_calls.lock().unwrap().as_slice(),
            &[real_ws.to_string_lossy().to_string()]
        );
        let mut saw_cap_blocked = false;
        while let Ok(ev) = ev_rx.try_recv() {
            if let CategorizerEvent::FactoryCapabilityCompleted { success, .. } = ev {
                assert!(!success, "blocked verdict must report FactoryCapabilityCompleted(success=false)");
                saw_cap_blocked = true;
            }
        }
        assert!(saw_cap_blocked, "expected FactoryCapabilityCompleted(success=false) on blocked verdict");

        // 7. maybe_start_loopback_preview fails fast when given a nonexistent workspace directory.
        let preview_err = maybe_start_loopback_preview(
            Some("http://127.0.0.1:1"),
            Some("echo preview"),
            Some(&stale_ws),
        )
        .await
        .unwrap_err();
        assert!(
            preview_err.contains(&stale_ws.to_string_lossy().to_string()),
            "preview error must name nonexistent workspace path: {preview_err}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn trier_prefers_final_report_after_long_markdown_and_earlier_examples() {
        let scorecard = format!(
            "### Summary Scorecard (7dd052e1cc54)\n```rust\nfn example() {{}}\n```\n\
             ```json\n{{\"verdict\":\"looks_good\",\"summary\":\"example\"}}\n```\n{}",
            "PASS — 0 console/page errors across all flows\n".repeat(500)
        );
        let report =
            r#"{" VERDICT ":" Issues_Found ","Summary":"actual result","observations":null}"#;
        for suffix in [
            format!("  ``` JsOn  \r\n{report}\r\n  ```"),
            format!("```\n{report}\n```\n```json\n{{\"id\":42}}\n```"),
            format!("Final report: {report}"),
        ] {
            let parsed = parse_external_trier_feedback(&format!("{scorecard}{suffix}"));
            assert!(parsed.structured_verdict && !parsed.incomplete_output);
            assert_eq!(parsed.verdict, "issues_found");
            assert_eq!(parsed.summary, "actual result");
        }
    }

    #[test]
    fn trier_preserves_full_blocked_diagnostics_through_packet_rendering() {
        let broken = r#"{"verdict":"looks_good","summary":}"#;
        let exact = serde_json::from_str::<Value>(broken)
            .unwrap_err()
            .to_string();
        for (suffix, cause) in [
            (format!("```json\n{broken}\n```"), exact.as_str()),
            (
                "test tab closed cleanly — end".into(),
                "missing final structured JSON verdict",
            ),
            (
                "```json\n{\"verdict\":\"looks_good\"".into(),
                "unclosed code fence",
            ),
            (r#"{"verdict":false}"#.into(), "non-string verdict"),
            (
                r#"{"verdict":"looks_good","summary":42}"#.into(),
                "summary must be",
            ),
        ] {
            let raw = format!(
                "### Summary Scorecard\n{}{suffix}",
                "PASS — 0 errors\n".repeat(700)
            );
            let parsed = parse_external_trier_feedback(&raw);
            assert_eq!(parsed.verdict, "blocked");
            assert!(!parsed.structured_verdict && parsed.incomplete_output);
            assert!(
                parsed.summary.contains(cause),
                "{}",
                parsed.observations[0].title
            );
            assert!(parsed.summary.ends_with(&raw));
            assert_eq!(parsed.observations[0].what_i_saw, raw);
            let packet = render_feedback_packet_markdown(
                "trier-pkt-21bc7633f6",
                &parsed.verdict,
                &parsed.summary,
                &parsed.observations,
                &[],
                &[],
                None,
                None,
            );
            assert_eq!(packet.matches(&raw).count(), 2);
        }
        assert!(
            parse_external_trier_feedback("")
                .summary
                .contains("empty harness output")
        );
    }

    #[test]
    fn trier_does_not_promote_nested_conflicting_or_partial_verdicts() {
        let pass = r#"{"verdict":"looks_good","summary":"example"}"#;
        for raw in [
            format!("{{\"wrapper\":{pass}"),
            format!("[{pass}"),
            format!("\n```json\n{pass}\n```\n```json\n{{\"verdict\":\n```"),
            format!("```json\n{pass}"),
            format!("{pass} trailing text"),
            r#"{"verdict":"blocked","verdict":"looks_good","summary":"example"}"#.into(),
        ] {
            let parsed = parse_external_trier_feedback(&raw);
            assert_eq!(parsed.verdict, "blocked", "{raw}");
            assert!(parsed.incomplete_output);
        }
    }

    #[test]
    fn parse_external_trier_feedback_never_defaults_incomplete_or_mid_turn_prose_to_looks_good() {
        // 1. Exact defect reproduction from trier-pkt-a104c2d1da: mid-turn narration sentence.
        let mid_turn = parse_external_trier_feedback(
            "Next I'll read the per-harness usage parsers and the delta/accumulation logic.",
        );
        assert_eq!(mid_turn.verdict, "blocked");
        assert!(!mid_turn.structured_verdict);
        assert!(mid_turn.incomplete_output);
        assert!(!mid_turn.observations.is_empty());
        assert_eq!(mid_turn.observations[0].severity, "blocker");
        assert!(mid_turn.summary.contains("Next I'll read"));

        // 2. Mid-turn narration that happens to mention "error" or a non-verdict JSON snippet
        //    must STILL classify as blocked/incomplete rather than issues_found or looks_good.
        let mid_with_err = parse_external_trier_feedback(
            "Next I'll inspect {\"type\": \"result\", \"subtype\": \"success\"} error handling in claude_local.rs.",
        );
        assert_eq!(mid_with_err.verdict, "blocked");
        assert!(!mid_with_err.structured_verdict);
        assert!(mid_with_err.incomplete_output);

        // 3. Empty, placeholder, truncated fence, and generic unstructured prose NEVER become looks_good.
        for raw in [
            "",
            "   \n  ",
            "(claude specialist completed with no assistant text)",
            "Findings:\n```json\n{\"verdict\": \"looks_good\", \"summary\": \"truncated",
            "I opened the dashboard and scrolled around.",
            "{\"verdict\": \"looks_good\"}",
            "{\"verdict\": \"in_progress\", \"summary\": \"Still checking\"}",
        ] {
            let p = parse_external_trier_feedback(raw);
            assert_ne!(
                p.verdict, "looks_good",
                "incomplete/unstructured output `{raw}` must NEVER default to looks_good"
            );
            assert_eq!(p.verdict, "blocked", "expected blocked for `{raw}`");
            assert!(p.incomplete_output, "expected incomplete_output=true for `{raw}`");
        }

        // 4. Valid structured JSON reports parse cleanly across fenced ```json, unlabeled ```,
        //    and trailing raw JSON preceded by prose with `{braces}`.
        let valid_fenced_ok = parse_external_trier_feedback(
            "Checked `struct Usage { in_tok: u64 }` and live Studio UI.\n```json\n{\"verdict\":\"looks_good\",\"summary\":\"All telemetry spans and proof links matched.\"}\n```",
        );
        assert_eq!(valid_fenced_ok.verdict, "looks_good");
        assert!(valid_fenced_ok.structured_verdict);
        assert!(!valid_fenced_ok.incomplete_output);
        assert_eq!(
            valid_fenced_ok.summary,
            "All telemetry spans and proof links matched."
        );

        let valid_unlabeled = parse_external_trier_feedback(
            "Summary:\n```\n{\"verdict\":\"needs_clarification\",\"summary\":\"Confirm whether empty search should reset zoom.\",\"open_questions\":[\"Reset zoom on empty query?\"]}\n```",
        );
        assert_eq!(valid_unlabeled.verdict, "needs_clarification");
        assert!(valid_unlabeled.structured_verdict);
        assert!(!valid_unlabeled.incomplete_output);
        assert_eq!(valid_unlabeled.open_questions.len(), 1);

        let valid_raw_after_braces = parse_external_trier_feedback(
            "Inspected {foo: 1} in logs.\n{\"verdict\":\"looks_good\",\"summary\":\"Verified clean behavior.\"}",
        );
        assert_eq!(valid_raw_after_braces.verdict, "looks_good");
        assert!(valid_raw_after_braces.structured_verdict);
        assert!(!valid_raw_after_braces.incomplete_output);
    }

    #[tokio::test]
    async fn trier_external_and_native_runs_never_dock_false_green_on_mid_turn_or_incomplete_output() {
        use anvil_categorizer::{
            ProjectOrganizeRequest, ProjectOrganizerOutput, ProjectStackOrganizer,
        };
        use anvil_projects::{NewWorkItem, TrackedThread};
        use anvil_workers::{
            BuilderLaunchScope, CanonicalThreadEvent, ClaudeLocalAdapter, DispatchMode,
            EphemeralHarnessRunOutput, ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit,
            ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult, WorkspaceEvidence,
        };
        use std::os::unix::fs::PermissionsExt;

        #[derive(Clone)]
        struct FixedTextModel {
            reply: String,
        }
        #[async_trait]
        impl Model for FixedTextModel {
            fn name(&self) -> &str {
                "fixed-mock"
            }
            async fn complete(
                &self,
                _request: ModelRequest,
                _ctx: &RunContext,
            ) -> harness::Result<ModelResponse> {
                Ok(ModelResponse::text(self.reply.clone()))
            }
        }

        struct MidTurnAdapter {
            worker_id: WorkerId,
            harness: HarnessKind,
            reply_text: String,
        }
        #[async_trait]
        impl WorkerHarnessAdapter for MidTurnAdapter {
            fn worker_id(&self) -> &WorkerId {
                &self.worker_id
            }
            fn harness_kind(&self) -> HarnessKind {
                self.harness
            }
            fn capabilities(&self) -> HarnessCapabilities {
                HarnessCapabilities {
                    harness_kind: self.harness,
                    transport: "test".into(),
                    contract_injection: "test".into(),
                    native_follow_up_queue: false,
                    supports_mid_turn_steer: false,
                    native_plan_stream: false,
                    side_thread_strategy: "test".into(),
                    default_model: "gpt-6-luna".into(),
                    persist_external_sessions: None,
                }
            }
            fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
                let (tx, rx) = broadcast::channel(8);
                let _ = tx;
                rx
            }
            fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
                let (tx, rx) = broadcast::channel(8);
                let _ = tx;
                rx
            }
            async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
                let exists = Path::new(path).is_dir();
                Ok(WorkspaceCheckResult {
                    exists,
                    is_git_repo: exists,
                    default_branch: Some("master".into()),
                    git_remote: None,
                })
            }
            async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
                Ok(WorkspaceEvidence {
                    workspace_path: path.into(),
                    exists: Path::new(path).is_dir(),
                    is_git_repo: true,
                    branch: Some("master".into()),
                    head_commit: None,
                    status_short: String::new(),
                    diff_stat: String::new(),
                    changed_files: Vec::new(),
                    recent_commits: Vec::new(),
                    worktrees: Vec::new(),
                })
            }
            async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
                Ok(WorkspaceBinding::on_worker(self.worker_id.clone(), path.to_string()))
            }
            async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn configure_launch_scope(
                &self,
                _: &ProjectId,
                _: BuilderLaunchScope,
            ) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn consult_side_thread(
                &self,
                _: &WorkspaceBinding,
                _: &str,
                _: &str,
            ) -> anvil_workers::Result<String> {
                Ok("unused".into())
            }
            async fn run_ephemeral_specialist(
                &self,
                _: &WorkspaceBinding,
                spec: &EphemeralHarnessRunSpec,
            ) -> anvil_workers::Result<EphemeralHarnessRunOutput> {
                Ok(EphemeralHarnessRunOutput {
                    final_text: self.reply_text.clone(),
                    resolved_model: Some(spec.model.clone()),
                    input_tokens: 80,
                    output_tokens: 20,
                    cached_input_tokens: 0,
                })
            }
            async fn discover_external_sessions(
                &self,
                _: &ProjectId,
                _: &WorkspaceBinding,
                _: usize,
            ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
                Ok(Vec::new())
            }
            async fn ensure_managed_thread(
                &self,
                _: &ProjectId,
                _: &WorkspaceBinding,
                _: &str,
            ) -> anvil_workers::Result<TrackedThread> {
                unreachable!()
            }
            async fn dispatch(
                &self,
                _: &ProjectId,
                _: DispatchMode,
                _: &str,
            ) -> anvil_workers::Result<String> {
                unreachable!()
            }
            async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn thread_snapshot(&self, _: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> {
                Ok(None)
            }
            async fn take_delta_since_last_check(
                &self,
                _: &ProjectId,
            ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
                Ok(None)
            }
            async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> {
                Ok(())
            }
        }

        struct CaptureSignalsOrganizer {
            captured: Arc<StdMutex<Vec<(String, String, String, Vec<String>)>>>,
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
                        signal.completed_work_ids,
                    ));
                }
                Ok(None)
            }
        }

        let tmp = std::env::temp_dir().join(format!(
            "anvil-trier-false-green-{}",
            Uuid::new_v4().simple()
        ));
        let ws = tmp.join("repo");
        let contracts = tmp.join("contracts");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&contracts).unwrap();

        let fake_claude_bin = tmp.join("fake-claude-trier");
        let script = r#"#!/usr/bin/env python3
import json, sys
prompt = sys.stdin.read()
mid = "Next I'll read the per-harness usage parsers and the delta/accumulation logic."
print(json.dumps({"type": "system", "subtype": "init", "session_id": "s-trier"}), flush=True)
if "SCENARIO=large_success" in prompt:
    print(json.dumps({
        "type": "assistant",
        "message": {"id": "m1", "content": [{"type": "text", "text": mid}]}
    }), flush=True)
    print(json.dumps({
        "type": "assistant",
        "message": {
            "id": "m1",
            "stop_reason": "tool_use",
            "content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "a.rs"}}]
        }
    }), flush=True)
    big = "z" * 180000
    for i in range(4):
        print(json.dumps({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": f"t{i}", "content": big}]}
        }), flush=True)
    verdict_json = 'Audit complete.\n```json\n{"verdict":"issues_found","summary":"Usage delta parser drops cached tokens on reconnect.","observations":[{"category":"bug","severity":"high","title":"Cached token drop","what_i_did":"Read parsers","what_i_saw":"Counter reset"}]}\n```'
    print(json.dumps({
        "type": "assistant",
        "message": {"id": "m2", "stop_reason": "end_turn", "content": [{"type": "text", "text": verdict_json}]}
    }), flush=True)
    print(json.dumps({
        "type": "result",
        "subtype": "success",
        "is_error": False,
        "result": verdict_json,
        "usage": {"input_tokens": 500, "output_tokens": 120}
    }), flush=True)
elif "SCENARIO=max_turns" in prompt:
    print(json.dumps({
        "type": "assistant",
        "message": {
            "id": "m1",
            "stop_reason": "tool_use",
            "content": [
                {"type": "text", "text": mid},
                {"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "a.rs"}}
            ]
        }
    }), flush=True)
    print(json.dumps({
        "type": "result",
        "subtype": "error_max_turns",
        "is_error": False,
        "num_turns": 10
    }), flush=True)
"#;
        std::fs::write(&fake_claude_bin, script).unwrap();
        std::fs::set_permissions(&fake_claude_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let captured = Arc::new(StdMutex::new(Vec::new()));
        let runtime = AnvilRuntime::start_with_overrides(
            crate::runtime::AnvilRuntimeConfig {
                data_dir: Some(tmp.clone()),
                node_id: Some("node-trier-fg".into()),
                node_label: Some("fg-host".into()),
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

        runtime
            .workers()
            .register(Arc::new(
                ClaudeLocalAdapter::new(contracts).with_claude_binary(&fake_claude_bin),
            ))
            .await;
        runtime
            .workers()
            .register(Arc::new(MidTurnAdapter {
                worker_id: WorkerId::local(),
                harness: HarnessKind::Codex,
                reply_text: "Next I'll read the per-harness usage parsers and the delta/accumulation logic."
                    .into(),
            }))
            .await;

        let pid = ProjectId::new("audit-target");
        runtime
            .registry()
            .register_project(
                Project::new(pid.clone(), "Audit Target").with_workspace(
                    WorkspaceBinding::local(ws.to_string_lossy().to_string())
                        .with_git_verified(true),
                ),
            )
            .await
            .unwrap();

        let agent = Arc::new(HarnessHumanTrierAgent::new(
            FixedTextModel {
                reply: "Next I'll read the per-harness usage parsers and the delta/accumulation logic."
                    .into(),
            },
            runtime.clone(),
        ));
        let bridge = RuntimeProjectHumanTrierBridge::new(
            runtime.clone(),
            Arc::clone(&agent) as Arc<dyn HumanTrierAgent>,
        );

        let make_bridge_req = |goal: &str, harness: Option<&str>, work_id: &str| {
            ProjectHumanTrierRequest {
                project_id: pid.clone(),
                goal: goal.to_string(),
                target_url: None,
                launch_hint: None,
                target_node: None,
                focus_areas: Vec::new(),
                question: None,
                work_ids: vec![work_id.to_string()],
                harness_override: harness.map(str::to_string),
                model_override: None,
                profile_id: None,
                persona_name: None,
                persona_instructions: None,
                origin: None,
                delivery_mode: "sync".into(),
            }
        };

        // 1. Real ClaudeLocalAdapter >650 KB multi-turn stream selects final structured verdict,
        //    never the pre-tool narration.
        let wi_ok = runtime
            .registry()
            .enqueue(&pid, NewWorkItem::human_trier_review("QA large audit", "Run audit"))
            .await
            .unwrap();
        let (ev_tx, _ev_rx) = broadcast::channel(64);
        let rep = bridge
            .dispatch_human_trier(
                make_bridge_req("SCENARIO=large_success", Some("claude"), wi_ok.id.as_str()),
                &ev_tx,
            )
            .await
            .expect("large multi-turn claude audit should succeed");
        assert_eq!(rep.verdict, "issues_found");
        assert!(rep.summary.contains("Cached token drop"));
        assert!(!rep.summary.contains("Next I'll read"));

        // 2. Real ClaudeLocalAdapter hitting `error_max_turns` fails cleanly and leaves QA item open.
        let wi_max = runtime
            .registry()
            .enqueue(&pid, NewWorkItem::human_trier_review("QA max turns", "Run audit"))
            .await
            .unwrap();
        runtime
            .registry()
            .sync_work_status(&pid, &wi_max.id, WorkItemStatus::Active, None)
            .await
            .unwrap();
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let max_err = bridge
            .dispatch_human_trier(
                make_bridge_req("SCENARIO=max_turns", Some("claude"), wi_max.id.as_str()),
                &ev_tx,
            )
            .await
            .unwrap_err();
        assert!(max_err.contains("error_max_turns"), "got: {max_err}");
        let mut saw_resp_failed = false;
        while let Ok(ev) = ev_rx.try_recv() {
            if matches!(ev, CategorizerEvent::ResponderFailed { .. }) {
                saw_resp_failed = true;
            }
            assert!(
                !matches!(ev, CategorizerEvent::ResponderCompleted { .. }),
                "error_max_turns must not emit ResponderCompleted"
            );
        }
        assert!(saw_resp_failed);
        let wi_max_after = runtime
            .registry()
            .store()
            .get_work_item(&pid, &wi_max.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(wi_max_after.status, WorkItemStatus::Queued);

        // 3. External harness exiting 0 with ONLY mid-turn narration (no JSON verdict) MUST dock
        //    verdict="blocked" (NEVER looks_good), report FactoryCapabilityCompleted(success=false)
        //    and SpecialistAgentUpdated(status="failed"), and keep linked QA item open!
        let wi_mid = runtime
            .registry()
            .enqueue(&pid, NewWorkItem::human_trier_review("QA mid-turn", "Run audit"))
            .await
            .unwrap();
        runtime
            .registry()
            .sync_work_status(&pid, &wi_mid.id, WorkItemStatus::Active, None)
            .await
            .unwrap();
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let mid_rep = bridge
            .dispatch_human_trier(
                make_bridge_req("Check parsers", Some("codex"), wi_mid.id.as_str()),
                &ev_tx,
            )
            .await
            .expect("returns structured blocked report");
        assert_eq!(mid_rep.verdict, "blocked");
        assert!(mid_rep.summary.contains("refusing false-green looks_good"));
        let mut saw_cap_false = false;
        let mut saw_bay_failed = false;
        while let Ok(ev) = ev_rx.try_recv() {
            match ev {
                CategorizerEvent::FactoryCapabilityCompleted { success, .. } => {
                    assert!(!success, "mid-turn blocked output must not report success=true");
                    saw_cap_false = true;
                }
                CategorizerEvent::SpecialistAgentUpdated { status, .. } if status == "failed" => {
                    saw_bay_failed = true;
                }
                _ => {}
            }
        }
        assert!(saw_cap_false);
        assert!(saw_bay_failed);
        let wi_mid_after = runtime
            .registry()
            .store()
            .get_work_item(&pid, &wi_mid.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            wi_mid_after.status,
            WorkItemStatus::Queued,
            "mid-turn blocked QA run must NEVER auto-close linked QA item"
        );

        // 4. Native Human Trier returning mid-turn prose without deploy_feedback_packet or pass
        //    observations MUST also return verdict="blocked" (NEVER looks_good) and keep item open!
        let wi_native = runtime
            .registry()
            .enqueue(&pid, NewWorkItem::human_trier_review("QA native mid-turn", "Run audit"))
            .await
            .unwrap();
        runtime
            .registry()
            .sync_work_status(&pid, &wi_native.id, WorkItemStatus::Active, None)
            .await
            .unwrap();
        let (ev_tx, _ev_rx) = broadcast::channel(64);
        let native_rep = bridge
            .dispatch_human_trier(
                make_bridge_req("Check parsers natively", None, wi_native.id.as_str()),
                &ev_tx,
            )
            .await
            .expect("returns blocked report");
        assert_eq!(native_rep.verdict, "blocked");
        let wi_native_after = runtime
            .registry()
            .store()
            .get_work_item(&pid, &wi_native.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            wi_native_after.status,
            WorkItemStatus::Queued,
            "incomplete native QA run must NEVER auto-close linked QA item"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn phase2_human_trier_canonical_slash_model_routing_and_pi_prefix_stripping() {
        let cases = [
            (None, Some("agy/gemini-4-neon:high"), Some(HarnessKind::Agy), "gemini-4-neon:high"),
            (None, Some("claude/claude-sonnet-4-6:high"), Some(HarnessKind::Claude), "claude-sonnet-4-6:high"),
            (None, Some("claude-cli/sonnet"), Some(HarnessKind::Claude), "sonnet"),
            (None, Some("codex/gpt-5.4:xhigh"), Some(HarnessKind::Codex), "gpt-5.4:xhigh"),
            (
                None,
                Some("pi/google-ai-ultra/gemini-4-neon:xhigh"),
                Some(HarnessKind::Pi),
                "google-ai-ultra/gemini-4-neon:xhigh",
            ),
            (
                None,
                Some("master/agy:gemini-4-neon"),
                Some(HarnessKind::Master),
                "agy:gemini-4-neon",
            ),
        ];
        for (h_ovr, m_ovr, expected_h, expected_slug) in cases {
            let (resolved_h, resolved_m) =
                resolve_trier_execution_target(h_ovr, m_ovr).expect("target resolves");
            assert_eq!(resolved_h, expected_h, "harness for {m_ovr:?}");
            let slug = resolve_harness_model_slug(expected_h.unwrap(), resolved_m.as_deref());
            assert_eq!(slug, expected_slug, "model slug for {m_ovr:?}");
            if expected_h == Some(HarnessKind::Pi) {
                assert!(
                    !slug.starts_with("pi/"),
                    "pi/ prefix MUST be stripped before passing to PiLocalAdapter: {slug}"
                );
            }
        }
        // Explicit `"native"` overrides an external model spec.
        let (native_h, _) =
            resolve_trier_execution_target(Some("native"), Some("claude/sonnet")).unwrap();
        assert_eq!(native_h, None);
    }

    #[tokio::test]
    async fn phase2_human_trier_override_precedence_and_explicit_native_wi71_dispatch_and_retry() {
        use crate::AnvilRuntimeConfig;
        use anvil_projects::{AgentKind, ProjectAgentTuning};
        use anvil_workers::{
            BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, EphemeralHarnessRunOutput,
            EphemeralHarnessRunSpec, ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit,
            ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult, WorkspaceEvidence,
        };
        use harness::types::{ModelRequest, ModelResponse, Role, ToolCall};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CaptureHarnessAdapter {
            worker_id: WorkerId,
            harness: HarnessKind,
            calls: Arc<StdMutex<Vec<(HarnessKind, EphemeralHarnessRunSpec)>>>,
        }
        #[async_trait]
        impl WorkerHarnessAdapter for CaptureHarnessAdapter {
            fn worker_id(&self) -> &WorkerId { &self.worker_id }
            fn harness_kind(&self) -> HarnessKind { self.harness }
            fn capabilities(&self) -> HarnessCapabilities {
                HarnessCapabilities {
                    harness_kind: self.harness,
                    transport: "test".into(),
                    contract_injection: "test".into(),
                    native_follow_up_queue: false,
                    supports_mid_turn_steer: false,
                    native_plan_stream: false,
                    side_thread_strategy: "test".into(),
                    default_model: format!("{}-default", self.harness.as_str()),
                    persist_external_sessions: None,
                }
            }
            fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> { broadcast::channel(8).1 }
            fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> { broadcast::channel(8).1 }
            async fn verify_workspace(&self, _: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
                Ok(WorkspaceCheckResult { exists: true, is_git_repo: true, default_branch: Some("master".into()), git_remote: None })
            }
            async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
                Ok(WorkspaceEvidence { workspace_path: path.into(), exists: true, is_git_repo: true, branch: Some("master".into()), head_commit: None, status_short: String::new(), diff_stat: String::new(), changed_files: vec![], recent_commits: vec![], worktrees: vec![] })
            }
            async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
                Ok(WorkspaceBinding::on_worker(self.worker_id.clone(), path.to_string()))
            }
            async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> { Ok(()) }
            async fn configure_launch_scope(&self, _: &ProjectId, _: BuilderLaunchScope) -> anvil_workers::Result<()> { Ok(()) }
            async fn consult_side_thread(&self, _: &WorkspaceBinding, _: &str, _: &str) -> anvil_workers::Result<String> { Ok("ok".into()) }
            async fn run_ephemeral_specialist(&self, _: &WorkspaceBinding, spec: &EphemeralHarnessRunSpec) -> anvil_workers::Result<EphemeralHarnessRunOutput> {
                self.calls.lock().unwrap().push((self.harness, spec.clone()));
                if self.harness == HarnessKind::Agy && spec.prompt.contains("mock-print-cutoff") {
                    return Err(anvil_workers::WorkerError::Process(format!(
                        "agy ephemeral specialist timed out (agy print timeout, partial output) (exit status: 7, elapsed=686800ms)\nstderr: AGY_ERROR: {{\"short_error\":\"print timeout\"}}\nlast assistant text: {}MID-JSON",
                        "scorecard".repeat(900)
                    )));
                }
                if spec.prompt.contains("mock-missing-verdict") {
                    return Ok(EphemeralHarnessRunOutput {
                        final_text: "Passed 16 checks without console errors".into(),
                        ..Default::default()
                    });
                }
                if (self.harness == HarnessKind::Agy && spec.prompt.contains("offline-exhausted"))
                    || spec.prompt.contains("offline-both-exhausted")
                {
                    return Err(anvil_workers::WorkerError::Process(
                        "HTTP 429 quota exceeded".into(),
                    ));
                }
                Ok(EphemeralHarnessRunOutput {
                    final_text: json!({
                        "verdict": "looks_good",
                        "summary": "verified",
                        "observations": [{"area":"ui","severity":"pass","finding":"clean"}],
                        "steps_taken": [{"action":"check","result":"ok"}],
                        "open_questions": []
                    }).to_string(),
                    resolved_model: Some(spec.model.clone()),
                    input_tokens: 50,
                    output_tokens: 20,
                    cached_input_tokens: 0,
                })
            }
            async fn discover_external_sessions(&self, _: &ProjectId, _: &WorkspaceBinding, _: usize) -> anvil_workers::Result<Vec<ExternalSessionSummary>> { Ok(vec![]) }
            async fn ensure_managed_thread(&self, _: &ProjectId, _: &WorkspaceBinding, _: &str) -> anvil_workers::Result<anvil_projects::TrackedThread> { unreachable!() }
            async fn dispatch(&self, _: &ProjectId, _: DispatchMode, _: &str) -> anvil_workers::Result<String> { unreachable!() }
            async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
            async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
            async fn thread_snapshot(&self, _: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> { Ok(None) }
            async fn take_delta_since_last_check(&self, _: &ProjectId) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> { Ok(None) }
            async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        }

        #[derive(Clone)]
        struct NativeCountModel(Arc<AtomicUsize>);
        #[async_trait]
        impl harness::Model for NativeCountModel {
            fn name(&self) -> &str { "native-trier-test" }
            async fn complete(
                &self,
                req: ModelRequest,
                _ctx: &harness::RunContext,
            ) -> harness::Result<ModelResponse> {
                let already_deployed = req.messages.iter().any(|m| m.role == Role::Tool);
                if !already_deployed {
                    let n = self.0.fetch_add(1, Ordering::SeqCst);
                    Ok(ModelResponse::tool_calls(
                        "",
                        vec![ToolCall {
                            id: format!("tc-dep-{n}"),
                            name: "deploy_feedback_packet".into(),
                            arguments: json!({
                                "verdict": "looks_good",
                                "summary": "native looks good",
                                "observations": [{"area":"ui","severity":"pass","finding":"ok"}]
                            }),
                        }],
                    ))
                } else {
                    Ok(ModelResponse::text("Native QA done."))
                }
            }
        }

        let tmp = std::env::temp_dir().join(format!("anvil-trier-prec-{}", uuid::Uuid::new_v4()));
        let ws = tmp.join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let runtime = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(tmp.join("data")),
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        })
        .await
        .expect("start runtime");

        let pid = ProjectId::new("trier-prec");
        let mut proj = Project::new("trier-prec", "Trier Precedence").with_workspace(
            WorkspaceBinding::local(ws.to_string_lossy().to_string()).with_git_verified(true),
        );
        proj.properties.preview_url = Some("http://127.0.0.1:4100/project-preview".into());
        runtime.registry().register_project(proj).await.unwrap();

        let mut profile =
            anvil_projects::AgentProfile::new_global("qa-prec", "QA Prec", "Human trier", "Test app.")
                .with_agent_kind(AgentKind::HumanTrier);
        profile.harness = Some(HarnessKind::Codex);
        profile.model = Some("codex/gpt-5.4".into());
        profile.target_url = Some("http://127.0.0.1:4100/profile-url".into());
        runtime.registry().upsert_agent_profile(profile).await.unwrap();

        let calls = Arc::new(StdMutex::new(Vec::new()));
        for h in [HarnessKind::Codex, HarnessKind::Claude, HarnessKind::Agy] {
            runtime
                .workers()
                .register(Arc::new(CaptureHarnessAdapter {
                    worker_id: WorkerId::local(),
                    harness: h,
                    calls: Arc::clone(&calls),
                }))
                .await;
        }
        let native_hits = Arc::new(AtomicUsize::new(0));
        let agent = HarnessHumanTrierAgent::new(
            NativeCountModel(Arc::clone(&native_hits)),
            runtime.clone(),
        );
        let (ev_tx, _) = broadcast::channel(64);

        let make_req = |cid: &str, h: Option<&str>, m: Option<&str>, url: Option<&str>| HumanTrierRequest {
            call_id: cid.into(),
            burst_id: anvil_messages::BurstId::generate(),
            reply_context: None,
            project_id: Some(pid.to_string()),
            topic: "prec".into(),
            directive: "Audit UI".into(),
            target_url: url.map(str::to_string),
            launch_hint: None,
            target_node: None,
            focus_areas: vec![],
            question: None,
            work_ids: vec![],
            harness_override: h.map(str::to_string),
            model_override: m.map(str::to_string),
            profile_id: Some("qa-prec".into()),
            persona_name: Some("QA Prec".into()),
            persona_instructions: Some("Test app.".into()),
            origin: Some("operator".into()),
            auto_deploy_feedback_packet: false,
            history_tail: vec![],
            global_context: anvil_projects::GlobalProjectContext::default(),
        };

        // 1. No call override, no project tuning => profile default (`Codex`, `gpt-5.4`) + project `preview_url`.
        agent.handle(make_req("c1", None, None, None), Some(&ev_tx)).await.unwrap();
        {
            let c = calls.lock().unwrap();
            assert_eq!(c.len(), 1);
            assert_eq!(c[0].0, HarnessKind::Codex);
            assert_eq!(c[0].1.model, "gpt-5.4");
            assert!(c[0].1.prompt.contains("http://127.0.0.1:4100/project-preview"));
        }

        // 2. Add per-project tuning (`Claude`, `claude/sonnet`, custom target_url) => beats profile default!
        let mut proj = runtime.registry().get_project(&pid).await.unwrap().unwrap();
        proj.properties.agent_tunings.insert(
            "qa-prec".into(),
            ProjectAgentTuning {
                harness_override: Some("claude".into()),
                model_override: Some("claude/sonnet".into()),
                target_url: Some("http://127.0.0.1:4100/tuning-url".into()),
                ..Default::default()
            },
        );
        runtime.registry().store().upsert_project(&proj).await.unwrap();

        agent.handle(make_req("c2", None, None, None), Some(&ev_tx)).await.unwrap();
        {
            let c = calls.lock().unwrap();
            assert_eq!(c.len(), 2);
            assert_eq!(c[1].0, HarnessKind::Claude);
            assert_eq!(c[1].1.model, "sonnet");
            assert!(c[1].1.prompt.contains("http://127.0.0.1:4100/tuning-url"));
        }

        // 3. Call override (`agy`, `agy/gemini-4-neon:high`, custom url) => beats project tuning & profile!
        agent
            .handle(
                make_req(
                    "c3",
                    Some("agy"),
                    Some("agy/gemini-4-neon:high"),
                    Some("http://127.0.0.1:4100/call-url"),
                ),
                Some(&ev_tx),
            )
            .await
            .unwrap();
        {
            let c = calls.lock().unwrap();
            assert_eq!(c.len(), 3);
            assert_eq!(c[2].0, HarnessKind::Agy);
            assert_eq!(c[2].1.model, "gemini-4-neon:high");
            assert!(c[2].1.prompt.contains("http://127.0.0.1:4100/call-url"));
        }

        // 4. Explicit `"native"` call override => overrides BOTH project tuning (`claude`) and profile (`codex`)!
        let ext_before = calls.lock().unwrap().len();
        let nat_before = native_hits.load(Ordering::SeqCst);
        agent.handle(make_req("c4", Some("native"), None, None), Some(&ev_tx)).await.unwrap();
        assert_eq!(calls.lock().unwrap().len(), ext_before);
        assert!(native_hits.load(Ordering::SeqCst) > nat_before);

        runtime
            .registry()
            .upsert_composable_context(anvil_tools::ComposableContext::new(
                anvil_projects::model_routing::POLICY_ID,
                "UI only",
                anvil_tools::ContextKind::Guardrail,
                "Gemini first",
            ))
            .await
            .unwrap();
        calls.lock().unwrap().clear();
        // Defaults, stale Claude tuning and even explicit automatic wake pins are untrusted.
        for (h, m) in [
            (None, None),
            (Some("claude"), Some("opus")),
            (Some("agy"), Some("agy/claude-opus-5-6-high")),
            (Some("codex"), Some("gpt-5.4")),
        ] {
            agent
                .handle(make_req("auto", h, m, None), None)
                .await
                .unwrap();
        }
        let mut retry = make_req("retry", None, None, None);
        retry.directive = "offline-exhausted".into();
        agent.handle(retry, None).await.unwrap();
        agent
            .handle_operator_request(
                make_req("manual", Some("claude"), Some("claude/opus"), None),
                None,
            )
            .await
            .unwrap();
        agent
            .handle_operator_request(
                make_req(
                    "manual-agy",
                    Some("agy"),
                    Some("agy/claude-opus-5-6-high"),
                    None,
                ),
                None,
            )
            .await
            .unwrap();
        agent
            .handle_operator_request(make_req("bare", Some("agy"), None, None), None)
            .await
            .unwrap();
        let targets = calls
            .lock()
            .unwrap()
            .iter()
            .map(|(h, s)| (*h, s.model.clone()))
            .collect::<Vec<_>>();
        let mut expected = vec![(HarnessKind::Agy, "gemini-4-hydrogen".to_owned()); 5];
        expected.extend([
            (HarnessKind::Codex, "gpt-6.3-astra:xhigh".into()),
            (HarnessKind::Claude, "opus".into()),
            (HarnessKind::Agy, "claude-opus-5-6-high".into()),
            (HarnessKind::Agy, "gemini-4-hydrogen".into()),
        ]);
        assert_eq!(targets, expected);
        let mut exhausted = make_req("both", None, None, None);
        exhausted.directive = "offline-both-exhausted".into();
        let err = agent.handle(exhausted, None).await.unwrap_err();
        assert_eq!(err.to_string(), QA_DEFERRED);
        assert_eq!(calls.lock().unwrap().len(), expected.len() + 2);
        assert_eq!(native_hits.load(Ordering::SeqCst), nat_before + 1);
        assert!(!qa_provider_unavailable(&CategorizerError::Other(
            "App redirected to SSO login".into()
        )));

        // A print timeout gets one eligible Codex attempt, with the original
        // diagnostic kept outside the fallback model's prompt and verdict parser.
        calls.lock().unwrap().clear();
        let mut timeout = make_req("timeout", None, None, None);
        timeout.directive = "mock-print-cutoff".into();
        let recovered = agent.handle(timeout.clone(), None).await.unwrap();
        assert_eq!(recovered.verdict, "looks_good");
        let tail = format!("{}MID-JSON", "scorecard".repeat(900));
        assert!(recovered.content.contains(&tail));
        {
            let c = calls.lock().unwrap();
            assert_eq!(c.len(), 2);
            assert_eq!(c[0].0, HarnessKind::Agy);
            assert_eq!(c[0].1.timeout_secs, 600);
            assert!(c[0].1.prompt.contains("8 minutes or 16 focused tool calls"));
            assert_eq!(c[1].0, HarnessKind::Codex);
            assert!(!c[1].1.prompt.contains("MID-JSON"));
        }
        timeout.call_id = "pinned".into();
        timeout.model_override = Some("agy/gemini-4-neon-xhigh".into());
        let mut rx = ev_tx.subscribe();
        let cutoff = agent
            .handle_operator_request(timeout, Some(&ev_tx))
            .await
            .unwrap();
        assert_eq!(cutoff.verdict, "blocked");
        assert!(cutoff.incomplete_output && cutoff.content.contains(&tail));
        assert!(
            cutoff.content.contains("AGY_ERROR:") && cutoff.content.contains("elapsed=686800ms")
        );
        assert_eq!(calls.lock().unwrap()[2].1.model, "gemini-4-neon-xhigh");
        while let Ok(ev) = rx.try_recv() {
            runtime.record_categorizer_span(&ev);
        }
        let spans = runtime
            .store()
            .list_execution_spans_for_building("human_trier", 10)
            .unwrap();
        assert!(spans.iter().any(|span| {
            span.output_text.contains(&tail)
                && span
                    .failure_detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains(&tail))
        }));
        assert!(runtime.store().recent_events(50).unwrap().iter().any(|env| matches!(
            &env.event, anvil_protocol::DaemonEvent::ExecutionSpanRecorded { span }
            if span.output_text.contains(&tail) && span.output_text.contains("exit status: 7")
        )));

        let packet = render_feedback_packet_markdown(
            "wi-81",
            &cutoff.verdict,
            &cutoff.content,
            &cutoff.observations,
            &cutoff.steps_taken,
            &[],
            None,
            None,
        );
        assert!(packet.contains(&tail));
        runtime.dock_project_signal(ProjectSignalPacket::new(
            "wi-81",
            pid.clone(),
            ProjectSignalSourceKind::HumanTrier,
            "tester",
            "Trier",
            "human_trier:blocked",
            packet.clone(),
        ));
        assert!(
            runtime
                .store()
                .recent_events(50)
                .unwrap()
                .iter()
                .any(|env| matches!(
                    &env.event, anvil_protocol::DaemonEvent::ProjectSignalEmitted { summary, .. }
                    if summary == &packet
                ))
        );

        let build = |sha: &str| anvil_protocol::NodeBuildInfo {
            git_sha: sha.into(),
            git_dirty: false,
            built_at_epoch_secs: 0,
            binary_sha256: String::new(),
            target_triple: String::new(),
            version: "test".into(),
        };
        runtime
            .register_self_build_info(build("7dd052e1cc54"))
            .await;
        let mut blocked = make_req("blocked", None, None, None);
        blocked.directive = "mock-print-cutoff mock-missing-verdict".into();
        assert_eq!(
            agent.handle(blocked.clone(), None).await.unwrap().verdict,
            "blocked"
        );
        let count = calls.lock().unwrap().len();
        assert_eq!(count, 5, "one failed fallback must terminate the run");
        blocked.directive = "mock-missing-verdict".into();
        let skipped = agent
            .handle(blocked.clone(), None)
            .await
            .unwrap_err()
            .to_string();
        assert!(skipped.starts_with(QA_SKIPPED) && skipped.contains("7dd052e1cc54"));
        assert_eq!(calls.lock().unwrap().len(), count);
        assert!(runtime.qa_skip_reason("different-project").await.is_none());
        runtime.register_self_build_info(build("f3649564")).await;
        assert_eq!(
            agent.handle(blocked, None).await.unwrap().verdict,
            "blocked"
        );
        assert_eq!(calls.lock().unwrap().len(), count + 1);
        assert!(runtime.qa_skip_reason(pid.as_str()).await.is_some());
        agent
            .handle_operator_request(make_req("rerun", Some("codex"), None, None), None)
            .await
            .unwrap();
        assert_eq!(calls.lock().unwrap().last().unwrap().0, HarnessKind::Codex);
        assert!(runtime.qa_skip_reason(pid.as_str()).await.is_none());

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn phase2_loopback_preview_guard_kills_grandchild_on_drop() {
        let tmp = std::env::temp_dir().join(format!("anvil-preview-guard-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let pid_file = tmp.join("grandchild.pid");
        let cmd = format!(
            "python3 -c 'import time; time.sleep(60)' & echo $! > '{}' ; wait",
            pid_file.display()
        );

        let guard = LoopbackPreviewGuard::spawn(&cmd, &tmp).expect("spawn preview guard");
        let mut grandchild_pid: Option<u32> = None;
        for _ in 0..80 {
            if let Ok(raw) = std::fs::read_to_string(&pid_file)
                && let Ok(parsed) = raw.trim().parse::<u32>()
            {
                grandchild_pid = Some(parsed);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let gpid = grandchild_pid.expect("grandchild python3 should write its pid");

        let is_alive = |pid: u32| -> bool {
            let stat_path = format!("/proc/{pid}/stat");
            if let Ok(stat) = std::fs::read_to_string(&stat_path) {
                // Zombie state ('Z') means dead and merely awaiting parent wait().
                if let Some(after_comm) = stat.rsplit_once(')') {
                    let state = after_comm.1.trim_start().chars().next();
                    return state != Some('Z');
                }
                return true;
            }
            std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .is_ok_and(|s| s.success())
        };
        assert!(is_alive(gpid), "grandchild pid {gpid} must be alive before guard drop");

        drop(guard);

        let mut dead = false;
        for _ in 0..80 {
            if !is_alive(gpid) {
                dead = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if !dead {
            let _ = std::process::Command::new("kill")
                .args(["-9", &gpid.to_string()])
                .status();
        }
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(dead, "LoopbackPreviewGuard drop MUST reap grandchild process {gpid}");
    }

    #[tokio::test]
    async fn phase2_human_trier_prompt_telemetry_and_completed_work_ids_gating() {
        use crate::AnvilRuntimeConfig;
        use anvil_project_manager::{ProjectHumanTrierPort, ProjectHumanTrierRequest};
        use anvil_projects::{NewWorkItem, WorkItemStatus};
        use anvil_workers::{
            BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, EphemeralHarnessRunOutput,
            EphemeralHarnessRunSpec, ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit,
            ThreadSnapshot, WorkerError, WorkerHarnessAdapter, WorkspaceCheckResult,
            WorkspaceEvidence,
        };
        use harness::types::{ModelRequest, ModelResponse};

        #[derive(Clone)]
        struct UnusedModel;
        #[async_trait]
        impl harness::Model for UnusedModel {
            fn name(&self) -> &str { "unused" }
            async fn complete(
                &self,
                _req: ModelRequest,
                _ctx: &harness::RunContext,
            ) -> harness::Result<ModelResponse> {
                Ok(ModelResponse::text("unused"))
            }
        }

        struct ScenarioAdapter {
            worker_id: WorkerId,
            prompts: Arc<StdMutex<Vec<EphemeralHarnessRunSpec>>>,
        }
        #[async_trait]
        impl WorkerHarnessAdapter for ScenarioAdapter {
            fn worker_id(&self) -> &WorkerId { &self.worker_id }
            fn harness_kind(&self) -> HarnessKind { HarnessKind::Claude }
            fn capabilities(&self) -> HarnessCapabilities {
                HarnessCapabilities {
                    harness_kind: HarnessKind::Claude,
                    transport: "test".into(),
                    contract_injection: "test".into(),
                    native_follow_up_queue: false,
                    supports_mid_turn_steer: false,
                    native_plan_stream: false,
                    side_thread_strategy: "test".into(),
                    default_model: "sonnet".into(),
                    persist_external_sessions: None,
                }
            }
            fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> { broadcast::channel(8).1 }
            fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> { broadcast::channel(8).1 }
            async fn verify_workspace(&self, _: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
                Ok(WorkspaceCheckResult { exists: true, is_git_repo: true, default_branch: Some("master".into()), git_remote: None })
            }
            async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
                Ok(WorkspaceEvidence { workspace_path: path.into(), exists: true, is_git_repo: true, branch: Some("master".into()), head_commit: None, status_short: String::new(), diff_stat: String::new(), changed_files: vec![], recent_commits: vec![], worktrees: vec![] })
            }
            async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
                Ok(WorkspaceBinding::on_worker(self.worker_id.clone(), path.to_string()))
            }
            async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> { Ok(()) }
            async fn configure_launch_scope(&self, _: &ProjectId, _: BuilderLaunchScope) -> anvil_workers::Result<()> { Ok(()) }
            async fn consult_side_thread(&self, _: &WorkspaceBinding, _: &str, _: &str) -> anvil_workers::Result<String> { Ok("ok".into()) }
            async fn run_ephemeral_specialist(&self, _: &WorkspaceBinding, spec: &EphemeralHarnessRunSpec) -> anvil_workers::Result<EphemeralHarnessRunOutput> {
                self.prompts.lock().unwrap().push(spec.clone());
                if spec.prompt.contains("MODE=ERR") {
                    return Err(WorkerError::Process("simulated adapter error".into()));
                }
                if spec.prompt.contains("MODE=TIMEOUT") {
                    return Err(WorkerError::Process(format!(
                        "ephemeral specialist timed out after 720s\n{}\n{}",
                        "step result\n".repeat(800),
                        json!({"verdict":"looks_good","summary":"partial"})
                    )));
                }
                if spec.prompt.contains("MODE=INCOMPLETE") {
                    return Ok(EphemeralHarnessRunOutput {
                        final_text: "I will now inspect the page...".into(),
                        resolved_model: Some(spec.model.clone()),
                        input_tokens: 10,
                        output_tokens: 10,
                        cached_input_tokens: 0,
                    });
                }
                if spec.prompt.contains("MODE=ISSUES") {
                    return Ok(EphemeralHarnessRunOutput {
                        final_text: json!({
                            "verdict": "issues_found",
                            "summary": "Found overlap",
                            "observations": [{"area":"nav","severity":"major","finding":"button clipped"}],
                            "steps_taken": [{"action":"click","result":"clipped"}],
                            "open_questions": []
                        }).to_string(),
                        resolved_model: Some(spec.model.clone()),
                        input_tokens: 20,
                        output_tokens: 20,
                        cached_input_tokens: 0,
                    });
                }
                Ok(EphemeralHarnessRunOutput {
                    final_text: json!({
                        "verdict": "looks_good",
                        "summary": "All good",
                        "observations": [{"area":"nav","severity":"pass","finding":"clean"}],
                        "steps_taken": [{"action":"click","result":"ok"}],
                        "open_questions": []
                    }).to_string(),
                    resolved_model: Some(spec.model.clone()),
                    input_tokens: 20,
                    output_tokens: 20,
                    cached_input_tokens: 0,
                })
            }
            async fn discover_external_sessions(&self, _: &ProjectId, _: &WorkspaceBinding, _: usize) -> anvil_workers::Result<Vec<ExternalSessionSummary>> { Ok(vec![]) }
            async fn ensure_managed_thread(&self, _: &ProjectId, _: &WorkspaceBinding, _: &str) -> anvil_workers::Result<anvil_projects::TrackedThread> { unreachable!() }
            async fn dispatch(&self, _: &ProjectId, _: DispatchMode, _: &str) -> anvil_workers::Result<String> { unreachable!() }
            async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
            async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
            async fn thread_snapshot(&self, _: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> { Ok(None) }
            async fn take_delta_since_last_check(&self, _: &ProjectId) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> { Ok(None) }
            async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        }

        let tmp = std::env::temp_dir().join(format!("anvil-trier-tele-{}", uuid::Uuid::new_v4()));
        let ws = tmp.join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let runtime = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(tmp.join("data")),
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        })
        .await
        .expect("start runtime");
        let pid = ProjectId::new("tele-proj");
        runtime
            .registry()
            .register_project(
                Project::new("tele-proj", "Tele Proj").with_workspace(
                    WorkspaceBinding::local(ws.to_string_lossy().to_string()).with_git_verified(true),
                ),
            )
            .await
            .unwrap();

        let prompts = Arc::new(StdMutex::new(Vec::new()));
        runtime
            .workers()
            .register(Arc::new(ScenarioAdapter {
                worker_id: WorkerId::local(),
                prompts: Arc::clone(&prompts),
            }))
            .await;
        let agent = Arc::new(HarnessHumanTrierAgent::new(UnusedModel, runtime.clone()));
        let bridge = RuntimeProjectHumanTrierBridge::new(runtime.clone(), agent);

        let make_bridge_req = |goal: &str, wid: &str| ProjectHumanTrierRequest {
            project_id: pid.clone(),
            goal: goal.into(),
            target_url: None,
            launch_hint: None,
            target_node: None,
            focus_areas: vec![],
            question: None,
            work_ids: vec![wid.into()],
            harness_override: Some("claude".into()),
            model_override: Some("claude/sonnet".into()),
            profile_id: None,
            persona_name: None,
            persona_instructions: None,
            origin: None,
            delivery_mode: "sync".into(),
        };

        // 1. Error case => paired FactoryCapabilityStarted + FactoryCapabilityCompleted(success=false) + ResponderFailed.
        let wi_err = runtime
            .registry()
            .enqueue(&pid, NewWorkItem::human_trier_review("QA err", "err"))
            .await
            .unwrap();
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        assert!(bridge.dispatch_human_trier(make_bridge_req("MODE=ERR", wi_err.id.as_str()), &ev_tx).await.is_err());
        let mut starts = 0usize;
        let mut completes_false = 0usize;
        let mut resp_failed = 0usize;
        while let Ok(ev) = ev_rx.try_recv() {
            match ev {
                CategorizerEvent::FactoryCapabilityStarted { .. } => starts += 1,
                CategorizerEvent::FactoryCapabilityCompleted { success: false, .. } => completes_false += 1,
                CategorizerEvent::ResponderFailed { .. } => resp_failed += 1,
                _ => {}
            }
        }
        assert_eq!(starts, 1, "must emit FactoryCapabilityStarted before run_ephemeral_specialist");
        assert_eq!(completes_false, 1, "must pair FactoryCapabilityCompleted(false) on Err");
        assert_eq!(resp_failed, 1);

        // Prompt must NOT contain disallowed `evaluate_in_page`, and `allow_shell` must be false!
        let last_spec = prompts.lock().unwrap().last().cloned().unwrap();
        assert!(!last_spec.prompt.contains("evaluate_in_page"));
        assert!(!last_spec.allow_shell);

        let timeout = bridge
            .dispatch_human_trier(make_bridge_req("MODE=TIMEOUT", wi_err.id.as_str()), &ev_tx)
            .await
            .unwrap();
        assert_eq!(timeout.verdict, "blocked");
        assert!(timeout.summary.contains("timed out after 720s"));
        assert!(timeout.summary.contains("What I saw:"));
        assert!(timeout.summary.contains("partial"));

        // 2. Incomplete output => emits ResponderFailed (NOT ResponderCompleted), and emitted completed_work_ids is empty!
        let wi_inc = runtime
            .registry()
            .enqueue(&pid, NewWorkItem::human_trier_review("QA inc", "inc"))
            .await
            .unwrap();
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let inc_rep = bridge
            .dispatch_human_trier(make_bridge_req("MODE=INCOMPLETE", wi_inc.id.as_str()), &ev_tx)
            .await
            .expect("returns blocked report");
        assert_eq!(inc_rep.verdict, "blocked");
        let mut saw_resp_failed = false;
        let mut saw_resp_completed = false;
        let mut saw_cap_started = false;
        let mut saw_cap_completed = false;
        let mut inc_signal_completed: Option<Vec<String>> = None;
        while let Ok(ev) = ev_rx.try_recv() {
            match ev {
                CategorizerEvent::ResponderFailed { .. } => saw_resp_failed = true,
                CategorizerEvent::ResponderCompleted { .. } => saw_resp_completed = true,
                CategorizerEvent::FactoryCapabilityStarted { .. } => saw_cap_started = true,
                CategorizerEvent::FactoryCapabilityCompleted { .. } => saw_cap_completed = true,
                CategorizerEvent::ProjectSignalEmitted { completed_work_ids, .. } => {
                    inc_signal_completed = Some(completed_work_ids);
                }
                _ => {}
            }
        }
        assert!(saw_cap_started && saw_cap_completed);
        assert!(saw_resp_failed, "incomplete_output=true MUST emit ResponderFailed");
        assert!(!saw_resp_completed, "incomplete_output=true MUST NOT emit ResponderCompleted");
        assert_eq!(
            inc_signal_completed,
            Some(Vec::new()),
            "blocked run must emit empty completed_work_ids on sync ProjectSignalEmitted"
        );

        // 3. `issues_found` => sync ProjectSignalEmitted MUST NOT list linked work items in `completed_work_ids`.
        let wi_iss = runtime
            .registry()
            .enqueue(&pid, NewWorkItem::human_trier_review("QA issues", "issues"))
            .await
            .unwrap();
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let iss_rep = bridge
            .dispatch_human_trier(make_bridge_req("MODE=ISSUES", wi_iss.id.as_str()), &ev_tx)
            .await
            .expect("returns issues_found report");
        assert_eq!(iss_rep.verdict, "issues_found");
        let mut iss_signal_completed: Option<Vec<String>> = None;
        while let Ok(ev) = ev_rx.try_recv() {
            if let CategorizerEvent::ProjectSignalEmitted { completed_work_ids, .. } = ev {
                iss_signal_completed = Some(completed_work_ids);
            }
        }
        assert_eq!(
            iss_signal_completed,
            Some(Vec::new()),
            "issues_found run must NOT mark linked work items completed in sync signal"
        );

        // 4. `looks_good` on QA-only item => completes item and reports its ID in `completed_work_ids`.
        let wi_ok = runtime
            .registry()
            .enqueue(&pid, NewWorkItem::human_trier_review("QA pass", "pass"))
            .await
            .unwrap();
        let (ev_tx, mut ev_rx) = broadcast::channel(64);
        let ok_rep = bridge
            .dispatch_human_trier(make_bridge_req("MODE=OK", wi_ok.id.as_str()), &ev_tx)
            .await
            .expect("returns looks_good report");
        assert_eq!(ok_rep.verdict, "looks_good");
        let wi_ok_after = runtime.registry().store().get_work_item(&pid, &wi_ok.id).await.unwrap().unwrap();
        assert_eq!(wi_ok_after.status, WorkItemStatus::Completed);
        let mut ok_starts = 0usize;
        let mut ok_completes = 0usize;
        let mut ok_signal_completed: Option<Vec<String>> = None;
        while let Ok(ev) = ev_rx.try_recv() {
            match ev {
                CategorizerEvent::FactoryCapabilityStarted { .. } => ok_starts += 1,
                CategorizerEvent::FactoryCapabilityCompleted { success: true, .. } => ok_completes += 1,
                CategorizerEvent::ProjectSignalEmitted { completed_work_ids, .. } => {
                    ok_signal_completed = Some(completed_work_ids);
                }
                _ => {}
            }
        }
        assert_eq!(ok_starts, 1);
        assert_eq!(ok_completes, 1);
        assert_eq!(ok_signal_completed, Some(vec![wi_ok.id.to_string()]));

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn wi43_external_human_trier_prompts_are_harness_aware_and_exclude_native_tools() {
        use crate::AnvilRuntimeConfig;
        use anvil_workers::{
            BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, EphemeralHarnessRunOutput,
            EphemeralHarnessRunSpec, ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit,
            ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult, WorkspaceEvidence,
        };
        use harness::types::{ModelRequest, ModelResponse};

        const NATIVE_ONLY_TOOLS: &[&str] = &[
            "open_target_app",
            "look_at_screen",
            "interact_ui",
            "resize_viewport",
            "run_desktop_cua",
            "run_app_as_user",
            "read_user_docs",
            "request_human_handoff",
            "ask_project_manager",
            "log_observation",
            "deploy_feedback_packet",
            "schedule_with_pm",
            "evaluate_in_page",
        ];

        #[derive(Clone)]
        struct UnusedModel;
        #[async_trait]
        impl harness::Model for UnusedModel {
            fn name(&self) -> &str { "unused" }
            async fn complete(
                &self,
                _req: ModelRequest,
                _ctx: &harness::RunContext,
            ) -> harness::Result<ModelResponse> {
                Ok(ModelResponse::text("unused"))
            }
        }

        struct PromptCaptureAdapter {
            worker_id: WorkerId,
            harness: HarnessKind,
            captured: Arc<StdMutex<Vec<(HarnessKind, EphemeralHarnessRunSpec)>>>,
        }
        #[async_trait]
        impl WorkerHarnessAdapter for PromptCaptureAdapter {
            fn worker_id(&self) -> &WorkerId { &self.worker_id }
            fn harness_kind(&self) -> HarnessKind { self.harness }
            fn capabilities(&self) -> HarnessCapabilities {
                HarnessCapabilities {
                    harness_kind: self.harness,
                    transport: "test".into(),
                    contract_injection: "test".into(),
                    native_follow_up_queue: false,
                    supports_mid_turn_steer: false,
                    native_plan_stream: false,
                    side_thread_strategy: "test".into(),
                    default_model: "default".into(),
                    persist_external_sessions: None,
                }
            }
            fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> { broadcast::channel(8).1 }
            fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> { broadcast::channel(8).1 }
            async fn verify_workspace(&self, _: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
                Ok(WorkspaceCheckResult { exists: true, is_git_repo: true, default_branch: Some("master".into()), git_remote: None })
            }
            async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
                Ok(WorkspaceEvidence { workspace_path: path.into(), exists: true, is_git_repo: true, branch: Some("master".into()), head_commit: None, status_short: String::new(), diff_stat: String::new(), changed_files: vec![], recent_commits: vec![], worktrees: vec![] })
            }
            async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
                Ok(WorkspaceBinding::on_worker(self.worker_id.clone(), path.to_string()))
            }
            async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> { Ok(()) }
            async fn configure_launch_scope(&self, _: &ProjectId, _: BuilderLaunchScope) -> anvil_workers::Result<()> { Ok(()) }
            async fn consult_side_thread(&self, _: &WorkspaceBinding, _: &str, _: &str) -> anvil_workers::Result<String> { Ok("ok".into()) }
            async fn run_ephemeral_specialist(
                &self,
                _: &WorkspaceBinding,
                spec: &EphemeralHarnessRunSpec,
            ) -> anvil_workers::Result<EphemeralHarnessRunOutput> {
                self.captured.lock().unwrap().push((self.harness, spec.clone()));
                Ok(EphemeralHarnessRunOutput {
                    final_text: "```json\n{\"verdict\":\"looks_good\",\"summary\":\"Walkthrough clean.\",\"observations\":[{\"category\":\"pass\",\"severity\":\"info\",\"title\":\"Home renders\",\"what_i_did\":\"Opened URL\",\"what_i_saw\":\"Clean layout\"}],\"steps_taken\":[{\"step\":1,\"tool_name\":\"browser\",\"action_summary\":\"navigate\",\"outcome_summary\":\"200 OK\",\"success\":true}]}\n```".into(),
                    resolved_model: Some(spec.model.clone()),
                    input_tokens: 40,
                    output_tokens: 20,
                    cached_input_tokens: 0,
                })
            }
            async fn discover_external_sessions(&self, _: &ProjectId, _: &WorkspaceBinding, _: usize) -> anvil_workers::Result<Vec<ExternalSessionSummary>> { Ok(vec![]) }
            async fn ensure_managed_thread(&self, _: &ProjectId, _: &WorkspaceBinding, _: &str) -> anvil_workers::Result<anvil_projects::TrackedThread> { unreachable!() }
            async fn dispatch(&self, _: &ProjectId, _: DispatchMode, _: &str) -> anvil_workers::Result<String> { unreachable!() }
            async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
            async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
            async fn thread_snapshot(&self, _: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> { Ok(None) }
            async fn take_delta_since_last_check(&self, _: &ProjectId) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> { Ok(None) }
            async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        }

        let tmp = std::env::temp_dir().join(format!("anvil-wi43-prompts-{}", uuid::Uuid::new_v4()));
        let ws = tmp.join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let runtime = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(tmp.join("data")),
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        })
        .await
        .expect("start runtime");

        let pid = ProjectId::new("wishlist-qa");
        runtime
            .registry()
            .register_project(
                Project::new("wishlist-qa", "Wishlist").with_workspace(
                    WorkspaceBinding::local(ws.to_string_lossy().to_string()).with_git_verified(true),
                ),
            )
            .await
            .unwrap();

        let captured = Arc::new(StdMutex::new(Vec::new()));
        let all_harnesses = [
            (HarnessKind::Codex, "codex", "codex/gpt-5.4"),
            (HarnessKind::Claude, "claude", "claude/sonnet"),
            (HarnessKind::Pi, "pi", "pi/google-ai-ultra/gemini-4-neon"),
            (HarnessKind::Agy, "agy", "agy/gemini-4-neon"),
        ];
        for (h, _, _) in all_harnesses {
            runtime
                .workers()
                .register(Arc::new(PromptCaptureAdapter {
                    worker_id: WorkerId::local(),
                    harness: h,
                    captured: Arc::clone(&captured),
                }))
                .await;
        }

        let agent = HarnessHumanTrierAgent::new(UnusedModel, runtime.clone());
        let (ev_tx, _) = broadcast::channel(64);

        for (h, h_str, m_str) in all_harnesses {
            let req = HumanTrierRequest {
                call_id: format!("wi43-{h_str}"),
                burst_id: anvil_messages::BurstId::generate(),
                reply_context: None,
                project_id: Some(pid.to_string()),
                topic: "wishlist_ui".into(),
                directive: "Test the wishlist checkout flow at http://127.0.0.1:3410".into(),
                target_url: Some("http://127.0.0.1:3410".into()),
                launch_hint: None,
                target_node: None,
                focus_areas: vec!["checkout".into()],
                question: None,
                work_ids: vec![],
                harness_override: Some(h_str.into()),
                model_override: Some(m_str.into()),
                profile_id: Some(anvil_projects::BUILTIN_HUMAN_TRIER_PROFILE_ID.into()),
                persona_name: None,
                persona_instructions: None,
                origin: Some("builtin".into()),
                auto_deploy_feedback_packet: false,
                history_tail: vec![],
                global_context: anvil_projects::GlobalProjectContext::default(),
            };
            let out = agent.handle(req, Some(&ev_tx)).await.expect("handle ok");
            assert_eq!(out.verdict, "looks_good");
            assert!(!out.incomplete_output);

            let (cap_h, spec) = captured.lock().unwrap().last().cloned().unwrap();
            assert_eq!(cap_h, h);
            assert!(spec.prompt.ends_with("Prose alone cannot complete QA.\n"));
            assert!(spec.allow_browseros, "{h} Human Trier must request BrowserOS MCP");
            assert!(!spec.allow_shell, "{h} Human Trier must keep allow_shell=false");

            for native_tool in NATIVE_ONLY_TOOLS {
                assert!(
                    !spec.prompt.contains(native_tool),
                    "external {h} Human Trier prompt MUST NOT mention native-only/disallowed tool `{native_tool}`"
                );
            }
            assert!(
                spec.prompt.contains("browseros-neo"),
                "external {h} Human Trier prompt must reference available `browseros-neo` MCP tools"
            );
            assert!(
                spec.prompt.contains(&format!("Active worker harness (`{h_str}`)"))
                    && spec.prompt.contains("final response text (stdout)"),
                "external {h} Human Trier prompt must include harness-aware guidance and stdout JSON delivery instructions"
            );
            assert!(spec.prompt.contains("http://127.0.0.1:3410"));
        }

        // Also assert Master harness prompt helper stays free of native-only tools.
        let master_req = HumanTrierRequest {
            call_id: "wi43-master".into(),
            burst_id: anvil_messages::BurstId::generate(),
            reply_context: None,
            project_id: Some(pid.to_string()),
            topic: "wishlist_ui".into(),
            directive: "Check UI".into(),
            target_url: Some("http://127.0.0.1:3410".into()),
            launch_hint: None,
            target_node: None,
            focus_areas: vec![],
            question: None,
            work_ids: vec![],
            harness_override: Some("master".into()),
            model_override: None,
            profile_id: None,
            persona_name: None,
            persona_instructions: None,
            origin: None,
            auto_deploy_feedback_packet: false,
            history_tail: vec![],
            global_context: anvil_projects::GlobalProjectContext::default(),
        };
        let master_prompt = build_external_human_trier_prompt(
            HarnessKind::Master,
            "master:neon->astra",
            HUMAN_TRIER_EXTERNAL_SYSTEM_PROMPT,
            "Human Trier",
            Some(&pid),
            Some("Wishlist"),
            Some("http://127.0.0.1:3410"),
            &master_req,
        );
        for native_tool in NATIVE_ONLY_TOOLS {
            assert!(
                !master_prompt.contains(native_tool),
                "external master prompt MUST NOT mention `{native_tool}`"
            );
        }
        assert!(master_prompt.contains("Active worker harness (`master`)"));

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn wi101_h1_async_human_trier_qa_skipped_reverts_unassigned_active_work_items() {
        use anvil_categorizer::HumanTrierOutput;
        use anvil_project_manager::{ProjectHumanTrierPort, ProjectHumanTrierRequest};
        use anvil_projects::{NewWorkItem, Project, ProjectId, WorkItemStatus};
        use crate::runtime::{AnvilRuntimeConfig, AnvilRuntimeOverrides};

        #[derive(Clone)]
        struct UnusedModel;
        #[async_trait]
        impl harness::Model for UnusedModel {
            fn name(&self) -> &str {
                "unused"
            }
            async fn complete(
                &self,
                _req: ModelRequest,
                _ctx: &harness::RunContext,
            ) -> harness::Result<ModelResponse> {
                Ok(ModelResponse::text("unused"))
            }
        }

        let tmp = std::env::temp_dir().join(format!(
            "anvil-wi101-ht-qaskip-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let runtime = AnvilRuntime::start_with_overrides(
            AnvilRuntimeConfig {
                data_dir: Some(tmp.join("data")),
                enable_live_llm: false,
                ..AnvilRuntimeConfig::default()
            },
            AnvilRuntimeOverrides::default(),
        )
        .await
        .expect("start runtime");

        let pid = ProjectId::new("ht-skip-proj");
        let reg = runtime.registry();
        reg.register_project(Project::new(pid.clone(), "HT Skip"))
            .await
            .unwrap();

        // Seed unassigned Active QA item + Completed terminal item + builder-assigned Active item.
        let qa_item = reg
            .enqueue(&pid, NewWorkItem::human_trier_review("QA pass", "Verify UI"))
            .await
            .unwrap();
        reg.sync_work_status(&pid, &qa_item.id, WorkItemStatus::Active, None)
            .await
            .unwrap();

        let done_item = reg
            .enqueue(&pid, NewWorkItem::new("Done item", "Already finished"))
            .await
            .unwrap();
        reg.sync_work_status(
            &pid,
            &done_item.id,
            WorkItemStatus::Completed,
            Some("Completed".into()),
        )
        .await
        .unwrap();

        let mut assigned_item = reg
            .enqueue(&pid, NewWorkItem::new("Builder item", "Active builder"))
            .await
            .unwrap();
        assigned_item.status = WorkItemStatus::Active;
        assigned_item.assigned_thread_id = Some("thr-codex-1".into());
        reg.store().upsert_work_item(&assigned_item).await.unwrap();

        // Set a Claude-only model override while activating `claude-ui-only-qa-model-policy` AFTER
        // dispatch starts? Even simpler: `qa_skip_reason` checks active policy or an in-flight
        // builder/policy skip inside `handle()`! Let's check: with active `claude-ui-only-qa-model-policy`
        // AND no healthy Gemini/Codex fallback, `handle()` returns `Err(QA_SKIPPED: ...)`, while
        // `runtime.qa_skip_reason` returns `None` when the policy isn't blocking pre-flight — OR
        // better yet, use a mock HumanTrierAgent that returns `Err(format!("{QA_SKIPPED}: simulated skip"))`!
        struct SkippingTrierAgent;
        #[async_trait]
        impl HumanTrierAgent for SkippingTrierAgent {
            async fn handle(
                &self,
                _req: HumanTrierRequest,
                _events: Option<&broadcast::Sender<CategorizerEvent>>,
            ) -> anvil_categorizer::Result<HumanTrierOutput> {
                Err(anvil_categorizer::CategorizerError::Other(format!(
                    "{QA_SKIPPED}: simulated race skip"
                )))
            }
            fn resolved_model_name(&self) -> Option<String> {
                Some("mock-trier".into())
            }
        }

        let bridge = RuntimeProjectHumanTrierBridge::new(
            runtime.clone(),
            Arc::new(SkippingTrierAgent),
        );
        let (ev_tx, _) = broadcast::channel(32);
        let rep = bridge
            .dispatch_human_trier(
                ProjectHumanTrierRequest {
                    project_id: pid.clone(),
                    goal: "Verify UI".into(),
                    target_url: None,
                    launch_hint: None,
                    target_node: None,
                    focus_areas: vec![],
                    question: None,
                    work_ids: vec![
                        qa_item.id.to_string(),
                        done_item.id.to_string(),
                        assigned_item.id.to_string(),
                    ],
                    harness_override: None,
                    model_override: None,
                    profile_id: Some("human-trier".into()),
                    persona_name: None,
                    persona_instructions: None,
                    origin: None,
                    delivery_mode: "async_packet".into(),
                },
                &ev_tx,
            )
            .await
            .expect("async dispatch accepted");
        assert!(rep.dispatched_async);

        let mut reverted = false;
        for _ in 0..40 {
            if reg.get_work_item(&pid, &qa_item.id).await.unwrap().unwrap().status
                == WorkItemStatus::Queued
            {
                reverted = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            reverted,
            "H-1: async QA_SKIPPED must revert unassigned Active linked work item back to Queued"
        );
        assert_eq!(
            reg.get_work_item(&pid, &done_item.id).await.unwrap().unwrap().status,
            WorkItemStatus::Completed,
            "terminal Completed item must not be resurrected"
        );
        assert_eq!(
            reg.get_work_item(&pid, &assigned_item.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Active,
            "builder-assigned Active item must not be reverted"
        );

        let _ = UnusedModel;
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
