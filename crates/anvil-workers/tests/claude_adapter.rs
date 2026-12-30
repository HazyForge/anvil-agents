use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use anvil_projects::{HarnessKind, ProjectId, WorkerId, WorkspaceBinding};
use anvil_workers::{
    CanonicalThreadEvent, ClaudeLocalAdapter, DEFAULT_CLAUDE_MODEL, DispatchMode,
    WorkerHarnessAdapter, WorkerRegistry, discover_claude_external_sessions,
    encode_claude_project_dir_name, normalize_claude_model, normalize_claude_tool_name,
    parse_claude_stream_events, parse_claude_stream_last_result, parse_claude_stream_outcome,
    summarize_claude_raw_event,
};
use serde_json::json;

#[test]
fn claude_model_normalization_defaults_to_claude_opus_5_6_with_legacy_5_5_aliases() {
    assert_eq!(DEFAULT_CLAUDE_MODEL, "claude-opus-5-6");
    assert_eq!(HarnessKind::Claude.default_model(), "claude-opus-5-6");
    assert_eq!(HarnessKind::parse_loose("claude"), Some(HarnessKind::Claude));
    assert_eq!(
        HarnessKind::parse_loose("claude-code"),
        Some(HarnessKind::Claude)
    );
    assert_eq!(
        HarnessKind::parse_loose("claude-opus"),
        Some(HarnessKind::Claude)
    );
    assert_eq!(HarnessKind::parse_loose("opus"), Some(HarnessKind::Claude));

    assert_eq!(normalize_claude_model(""), "claude-opus-5-6");
    assert_eq!(normalize_claude_model("opus"), "claude-opus-5-6");
    assert_eq!(normalize_claude_model("opus 5.6"), "claude-opus-5-6");
    assert_eq!(normalize_claude_model("claude opus 5.6"), "claude-opus-5-6");
    assert_eq!(normalize_claude_model("claude-opus-5.6"), "claude-opus-5-6");
    assert_eq!(
        normalize_claude_model("anthropic/claude-opus-5-6"),
        "claude-opus-5-6"
    );
    // Explicit legacy 5.5 references continue to resolve cleanly.
    assert_eq!(normalize_claude_model("opus 5.5"), "claude-opus-5-5");
    assert_eq!(normalize_claude_model("claude opus 5.5"), "claude-opus-5-5");
    assert_eq!(normalize_claude_model("claude-opus-5.5"), "claude-opus-5-5");
    assert_eq!(
        normalize_claude_model("anthropic/claude-opus-5-5"),
        "claude-opus-5-5"
    );
    assert_eq!(
        normalize_claude_model("anthropic/claude-sonnet-4-5"),
        "claude-sonnet-4-5"
    );
}

#[test]
fn claude_stream_json_parser_maps_tools_todos_text_and_results() {
    let pid = ProjectId::new("studio-ui");
    let mut tool_names = HashMap::new();

    assert_eq!(normalize_claude_tool_name("Edit"), "edit");
    assert_eq!(normalize_claude_tool_name("MultiEdit"), "edit");
    assert_eq!(normalize_claude_tool_name("Write"), "write");
    assert_eq!(normalize_claude_tool_name("Bash"), "bash");
    assert_eq!(normalize_claude_tool_name("Glob"), "find");
    assert_eq!(normalize_claude_tool_name("TodoWrite"), "todo_write");

    let init_val = json!({
        "type": "system",
        "subtype": "init",
        "session_id": "claude-s1"
    });
    assert_eq!(
        summarize_claude_raw_event(&init_val),
        Some((
            "system.init".to_string(),
            "session claude-s1 initialized".to_string()
        ))
    );

    let assistant_tools = json!({
        "type": "assistant",
        "message": {
            "model": "claude-opus-5-5",
            "content": [
                {
                    "type": "tool_use",
                    "id": "toolu_todo",
                    "name": "TodoWrite",
                    "input": {
                        "todos": [
                            { "content": "Refine hero typography", "status": "in_progress" },
                            { "content": "Adjust video cut transitions", "status": "pending" }
                        ]
                    }
                },
                {
                    "type": "tool_use",
                    "id": "toolu_edit",
                    "name": "Edit",
                    "input": { "file_path": "src/Hero.tsx" }
                }
            ]
        }
    });
    let evs = parse_claude_stream_events(&pid, "claude-s1", &assistant_tools, &mut tool_names);
    assert_eq!(evs.len(), 3);
    assert!(matches!(
        &evs[0],
        CanonicalThreadEvent::PlanUpdated { items, .. }
            if items == &vec![
                "[in_progress] Refine hero typography".to_string(),
                "[pending] Adjust video cut transitions".to_string()
            ]
    ));
    assert!(matches!(
        &evs[1],
        CanonicalThreadEvent::ToolStarted { tool_name, .. } if tool_name == "todo_write"
    ));
    assert!(matches!(
        &evs[2],
        CanonicalThreadEvent::ToolStarted { tool_name, args_summary, .. }
            if tool_name == "edit" && args_summary == "src/Hero.tsx"
    ));

    let tool_res = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [
                {
                    "type": "tool_result",
                    "tool_use_id": "toolu_edit",
                    "is_error": false,
                    "content": "Updated src/Hero.tsx"
                }
            ]
        }
    });
    let res_evs = parse_claude_stream_events(&pid, "claude-s1", &tool_res, &mut tool_names);
    assert_eq!(res_evs.len(), 1);
    assert!(matches!(
        &res_evs[0],
        CanonicalThreadEvent::ToolFinished { tool_name, is_error, result_summary, .. }
            if tool_name == "edit" && !is_error && result_summary == "Updated src/Hero.tsx"
    ));

    let assistant_text = json!({
        "type": "assistant",
        "message": {
            "model": "claude-opus-5-5",
            "content": [{ "type": "text", "text": "Hero spacing and color balance updated." }]
        }
    });
    let txt_evs = parse_claude_stream_events(&pid, "claude-s1", &assistant_text, &mut tool_names);
    assert!(matches!(
        txt_evs.as_slice(),
        [CanonicalThreadEvent::AssistantMessage { text, .. }]
            if text == "Hero spacing and color balance updated."
    ));

    let result_ok = json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "result": "Hero spacing and color balance updated."
    });
    let done_evs = parse_claude_stream_events(&pid, "claude-s1", &result_ok, &mut tool_names);
    assert!(matches!(
        done_evs.as_slice(),
        [CanonicalThreadEvent::AgentSettled { aborted: false, last_assistant_text: Some(t), .. }]
            if t == "Hero spacing and color balance updated."
    ));

    let result_err = json!({
        "type": "result",
        "subtype": "error_during_execution",
        "is_error": true,
        "result": "Command interrupted"
    });
    let err_evs = parse_claude_stream_events(&pid, "claude-s1", &result_err, &mut tool_names);
    assert!(matches!(
        err_evs.as_slice(),
        [CanonicalThreadEvent::Error { .. }]
    ));

    let ndjson = format!("{init_val}\n{assistant_text}\n{result_ok}\n");
    assert_eq!(
        parse_claude_stream_last_result(&ndjson).as_deref(),
        Some("Hero spacing and color balance updated.")
    );
}

#[test]
fn claude_external_session_discovery_matches_encoded_workspace_dir() {
    assert_eq!(
        encode_claude_project_dir_name("/home/demo/CodingFiles/app.v2/"),
        "-home-demo-CodingFiles-app-v2"
    );

    let tmp = std::env::temp_dir().join(format!("anvil-claude-ext-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("my-video-app");
    let projects_root = tmp.join("claude-projects");
    std::fs::create_dir_all(&ws).unwrap();
    let ws_canon = std::fs::canonicalize(&ws).unwrap();
    let encoded = encode_claude_project_dir_name(&ws_canon.to_string_lossy());
    let project_dir = projects_root.join(encoded);
    std::fs::create_dir_all(&project_dir).unwrap();

    let session_file = project_dir.join("sess-ui-1.jsonl");
    let line1 = json!({
        "type": "user",
        "sessionId": "sess-ui-1",
        "cwd": ws_canon.to_string_lossy(),
        "timestamp": "2026-12-04T07:00:00Z",
        "message": { "role": "user", "content": "Make the timeline scrub bar look sharper" }
    });
    let line2 = json!({
        "type": "assistant",
        "sessionId": "sess-ui-1",
        "cwd": ws_canon.to_string_lossy(),
        "timestamp": "2026-12-04T07:01:00Z",
        "message": {
            "role": "assistant",
            "model": "claude-opus-5-5",
            "content": [{ "type": "text", "text": "Refined scrub bar contrast and keyframes." }]
        }
    });
    std::fs::write(&session_file, format!("{line1}\n{line2}\n")).unwrap();

    let found = discover_claude_external_sessions(
        &projects_root,
        &WorkerId::local(),
        &ws_canon.to_string_lossy(),
        5,
    )
    .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id, "sess-ui-1");
    assert_eq!(found[0].harness_kind, HarnessKind::Claude);
    assert_eq!(found[0].model, "claude-opus-5-5");
    assert!(found[0].summary.contains("Refined scrub bar contrast"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn claude_local_adapter_end_to_end_with_mock_cli() {
    let tmp = std::env::temp_dir().join(format!("anvil-claude-e2e-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("ws");
    let contracts = tmp.join("claude-sessions");
    let argv_log = tmp.join("argv.log");
    let stdin_log = tmp.join("stdin.log");
    let mock_bin = tmp.join("mock-claude.py");
    std::fs::create_dir_all(&ws).unwrap();

    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys, time

argv_path = {argv_path:?}
stdin_path = {stdin_path:?}

with open(argv_path, "a", encoding="utf-8") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")

args = sys.argv[1:]
if "--no-session-persistence" in args:
    print(json.dumps({{"type": "system", "subtype": "init", "session_id": "side-1"}}), flush=True)
    print(json.dumps({{
        "type": "assistant",
        "session_id": "side-1",
        "message": {{"model": "claude-opus-5-5", "content": [{{"type": "text", "text": "Hero uses 2-column grid."}}]}}
    }}), flush=True)
    print(json.dumps({{
        "type": "result",
        "subtype": "success",
        "is_error": False,
        "session_id": "side-1",
        "result": "Hero uses 2-column grid."
    }}), flush=True)
    sys.exit(0)

turn = 0
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    with open(stdin_path, "a", encoding="utf-8") as f:
        f.write(line + "\n")
    if msg.get("type") == "control_request":
        continue
    if msg.get("type") != "user":
        continue
    turn += 1
    content = msg.get("message", {{}}).get("content", "")
    if turn == 1:
        print(json.dumps({{"type": "system", "subtype": "init", "session_id": "claude-mock-sess-1"}}), flush=True)
        print(json.dumps({{
            "type": "assistant",
            "session_id": "claude-mock-sess-1",
            "message": {{
                "model": "claude-opus-5-5",
                "content": [
                    {{"type": "tool_use", "id": "t1", "name": "Edit", "input": {{"file_path": "src/App.css"}}}}
                ]
            }}
        }}), flush=True)
        time.sleep(0.18)
        print(json.dumps({{
            "type": "user",
            "session_id": "claude-mock-sess-1",
            "message": {{
                "role": "user",
                "content": [{{"type": "tool_result", "tool_use_id": "t1", "is_error": False, "content": "edited"}}]
            }}
        }}), flush=True)
        print(json.dumps({{
            "type": "assistant",
            "session_id": "claude-mock-sess-1",
            "message": {{
                "model": "claude-opus-5-5",
                "content": [{{"type": "text", "text": "Turn 1 UI polish complete."}}]
            }}
        }}), flush=True)
        print(json.dumps({{
            "type": "result",
            "subtype": "success",
            "is_error": False,
            "session_id": "claude-mock-sess-1",
            "result": "Turn 1 UI polish complete."
        }}), flush=True)
    else:
        has_delta = "[ANVIL STACK CONTRACT UPDATE]" in content
        reply = f"Turn {{turn}} done (contract_delta={{has_delta}})."
        print(json.dumps({{
            "type": "assistant",
            "session_id": "claude-mock-sess-1",
            "message": {{
                "model": "claude-opus-5-5",
                "content": [{{"type": "text", "text": reply}}]
            }}
        }}), flush=True)
        print(json.dumps({{
            "type": "result",
            "subtype": "success",
            "is_error": False,
            "session_id": "claude-mock-sess-1",
            "result": reply
        }}), flush=True)
"#,
        argv_path = argv_log.to_string_lossy(),
        stdin_path = stdin_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = ClaudeLocalAdapter::new(contracts).with_claude_binary(&mock_bin);
    let mut rx = adapter.subscribe();
    let pid = ProjectId::new("ui-demo");
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    adapter
        .sync_stack_contract(&pid, "# Active Lease r1\n- wi-1 Polish hero")
        .await
        .unwrap();

    let thread = adapter
        .ensure_managed_thread(&pid, &binding, "claude-opus-5-5")
        .await
        .unwrap();
    assert_eq!(thread.harness_kind, HarnessKind::Claude);
    assert_eq!(thread.model, "claude-opus-5-5");

    let status1 = adapter
        .dispatch(&pid, DispatchMode::Prompt, "Polish hero layout")
        .await
        .unwrap();
    assert_eq!(status1, "started");

    // Wait for ToolStarted("edit") while turn 1 is still active, then update contract & queue a follow-up.
    let mut saw_edit_start = false;
    let mut saw_edit_done = false;
    let mut saw_queue_updated = false;
    let mut settled_text: Option<String> = None;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            Ok(Ok(CanonicalThreadEvent::ToolStarted { tool_name, .. })) if tool_name == "edit" => {
                saw_edit_start = true;
                adapter
                    .sync_stack_contract(&pid, "# Active Lease r2\n- wi-2 Add fade animation")
                    .await
                    .unwrap();
                let status2 = adapter
                    .dispatch(&pid, DispatchMode::FollowUp, "Add subtle fade-in transition")
                    .await
                    .unwrap();
                assert_eq!(status2, "queued_follow_up");
            }
            Ok(Ok(CanonicalThreadEvent::ToolFinished { tool_name, .. }))
                if tool_name == "edit" =>
            {
                saw_edit_done = true;
            }
            Ok(Ok(CanonicalThreadEvent::QueueUpdated {
                follow_up_count: 1,
                ..
            })) => {
                saw_queue_updated = true;
            }
            Ok(Ok(CanonicalThreadEvent::AgentSettled {
                aborted,
                last_assistant_text,
                ..
            })) => {
                assert!(!aborted);
                settled_text = last_assistant_text;
                break;
            }
            Ok(Ok(_)) => {}
            _ => {}
        }
    }

    assert!(saw_edit_start, "expected ToolStarted(edit)");
    assert!(saw_edit_done, "expected ToolFinished(edit)");
    assert!(saw_queue_updated, "expected QueueUpdated(1)");
    assert_eq!(
        settled_text.as_deref(),
        Some("Turn 2 done (contract_delta=True)."),
        "follow-up should auto-drain with contract delta before AgentSettled"
    );

    let snap = adapter.thread_snapshot(&pid).await.unwrap().unwrap();
    assert_eq!(snap.thread_id, "claude-mock-sess-1");
    assert_eq!(snap.model, "claude-opus-5-5");
    assert_eq!(snap.harness_kind, HarnessKind::Claude);

    // Side-thread read-only consultation works without disturbing managed session.
    let side_answer = adapter
        .consult_side_thread(&binding, "opus 5.5", "What layout does Hero use?")
        .await
        .unwrap();
    assert_eq!(side_answer, "Hero uses 2-column grid.");

    // Verify CLI arguments logged on managed spawn & side consultation.
    let argv_raw = std::fs::read_to_string(&argv_log).unwrap();
    let argv_lines: Vec<Vec<String>> = argv_raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(argv_lines.len(), 2);
    assert!(argv_lines[0].contains(&"claude-opus-5-5".to_string()));
    assert!(argv_lines[0].contains(&"--append-system-prompt".to_string()));
    assert!(argv_lines[1].contains(&"--permission-mode".to_string()));
    assert!(argv_lines[1].contains(&"dontAsk".to_string()));
    assert!(!argv_lines[1].contains(&"plan".to_string()));
    assert!(argv_lines[1].contains(&"--disallowedTools".to_string()));
    assert!(
        !argv_lines[1].contains(&"What layout does Hero use?".to_string()),
        "side consultation prompt must be piped over stdin, not passed as positional argv"
    );
    assert!(argv_lines[1].contains(&"--no-session-persistence".to_string()));

    adapter.shutdown_project(&pid).await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn worker_registry_defaults_include_claude_opus_5_6() {
    let tmp = std::env::temp_dir().join(format!("anvil-claude-reg-{}", uuid::Uuid::new_v4()));
    let reg = WorkerRegistry::with_local_defaults(tmp.clone()).await;

    let caps = reg.list_capabilities(&WorkerId::local()).await;
    let claude = caps
        .iter()
        .find(|c| c.harness_kind == HarnessKind::Claude)
        .expect("claude adapter must be registered in local defaults");
    assert_eq!(claude.default_model, "claude-opus-5-6");
    assert_eq!(claude.transport, "claude-stream-json");
    assert_eq!(
        claude.contract_injection,
        "append_system_prompt_and_turn_delta"
    );
    assert!(!claude.native_follow_up_queue);
    assert!(claude.supports_mid_turn_steer);
    assert!(claude.native_plan_stream);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn claude_proxies_ask_user_question_control_request_and_replies_with_updated_input() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let tmp = std::env::temp_dir().join(format!("anvil-claude-ui-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("ws");
    let contracts = tmp.join("claude-sessions");
    let reply_log = tmp.join("ctrl_resp.jsonl");
    let mock_bin = tmp.join("mock-claude-ui.py");
    std::fs::create_dir_all(&ws).unwrap();

    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

reply_log = {reply_log:?}

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("type") == "user":
        print(json.dumps({{"type": "system", "subtype": "init", "session_id": "claude-ask-1"}}), flush=True)
        print(json.dumps({{
            "type": "control_request",
            "request_id": "ctrl-ask-42",
            "request": {{
                "subtype": "can_use_tool",
                "tool_name": "AskUserQuestion",
                "input": {{
                    "questions": [
                        {{
                            "header": "Features",
                            "question": "Which export formats should we support?",
                            "multiSelect": True,
                            "options": [
                                {{"label": "JSON", "description": "Machine-readable export"}},
                                {{"label": "CSV", "description": "Spreadsheet-friendly export"}}
                            ]
                        }}
                    ]
                }}
            }}
        }}), flush=True)
    elif msg.get("type") == "control_response":
        with open(reply_log, "a", encoding="utf-8") as f:
            f.write(json.dumps(msg) + "\n")
        print(json.dumps({{
            "type": "result",
            "subtype": "success",
            "is_error": False,
            "session_id": "claude-ask-1",
            "result": "Added JSON and CSV exports."
        }}), flush=True)
"#,
        reply_log = reply_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = ClaudeLocalAdapter::new(contracts).with_claude_binary(&mock_bin);
    let mut rx = adapter.subscribe();
    let pid = ProjectId::new("claude-ui-proj");
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    adapter
        .ensure_managed_thread(&pid, &binding, "claude-opus-5-5")
        .await
        .unwrap();
    adapter
        .dispatch(&pid, DispatchMode::Prompt, "Add export feature")
        .await
        .unwrap();

    let mut req_id_seen = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(CanonicalThreadEvent::UserInputRequested {
            request_id,
            questions,
            harness_kind,
            ..
        })) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
        {
            assert_eq!(harness_kind, HarnessKind::Claude);
            assert_eq!(questions.len(), 1);
            assert!(questions[0].multi_select);
            assert_eq!(questions[0].options.len(), 2);
            req_id_seen = Some(request_id);
            break;
        }
    }
    let request_id = req_id_seen.expect("expected Claude AskUserQuestion UserInputRequested");

    adapter
        .respond_to_user_input(
            &pid,
            &request_id,
            anvil_workers::BuilderUserInputResolution::Answered {
                answers: vec![anvil_workers::BuilderQuestionAnswer {
                    question_id: "q1".into(),
                    answers: vec!["JSON".into(), "CSV".into()],
                }],
            },
        )
        .await
        .unwrap();

    let mut settled = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(CanonicalThreadEvent::AgentSettled {
            last_assistant_text,
            ..
        })) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
        {
            assert_eq!(
                last_assistant_text.as_deref(),
                Some("Added JSON and CSV exports.")
            );
            settled = true;
            break;
        }
    }
    assert!(settled);

    let ctrl_resp: serde_json::Value =
        serde_json::from_str(std::fs::read_to_string(&reply_log).unwrap().trim()).unwrap();
    assert_eq!(ctrl_resp["type"], "control_response");
    assert_eq!(ctrl_resp["response"]["request_id"], "ctrl-ask-42");
    assert_eq!(ctrl_resp["response"]["response"]["behavior"], "allow");
    assert_eq!(
        ctrl_resp["response"]["response"]["updatedInput"]["answers"]
            ["Which export formats should we support?"],
        "JSON, CSV"
    );

    adapter.shutdown_project(&pid).await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn claude_read_only_enables_web_search_and_web_fetch_with_effort_and_refuses_model_substitution() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!(
        "anvil-claude-web-effort-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let ws = tmp.join("repo");
    let contracts = tmp.join("contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let argv_log = tmp.join("argv.json");
    let mock_bin = tmp.join("mock-claude-web");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

argv = sys.argv[1:]
with open({argv_log:?}, "w", encoding="utf-8") as f:
    json.dump(argv, f)

model = "claude-haiku-5-5"
for i, a in enumerate(argv):
    if a == "--model" and i + 1 < len(argv):
        model = argv[i + 1]

import pathlib
marker = pathlib.Path("substituted")
reported = model
if model == "force-substitute-claude" and not marker.exists():
    reported = "claude-sonnet-4-wrong"
    marker.touch()
print(json.dumps({{"type":"system","subtype":"init","session_id":"sess-web-1","model":reported,"permissionMode":"plan","tools":["Read","Grep","Glob","WebSearch","WebFetch"]}}), flush=True)
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    print(json.dumps({{"type":"result","subtype":"success","session_id":"sess-web-1","result":"verified"}}), flush=True)
"#,
        argv_log = argv_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = ClaudeLocalAdapter::new(contracts).with_claude_binary(&mock_bin);
    let pid = ProjectId::new("world-economy");
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // 1. Read-only Claude Haiku 5.5 receives Read,Grep,Glob,WebSearch,WebFetch + --effort low!
    adapter
        .configure_launch_scope(
            &pid,
            anvil_workers::BuilderLaunchScope {
                access: anvil_projects::LeaseAccess::ReadOnly,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let snap = adapter
        .ensure_managed_thread(&pid, &binding, "haiku 5.5:low")
        .await
        .expect("start read-only Haiku 5.5");
    assert_eq!(snap.requested_model.as_deref(), Some("claude-haiku-5-5:low"));
    let perms = snap.effective_permissions.expect("effective permissions");
    assert!(perms.enforced_allowed_tools.iter().any(|t| t == "WebSearch"));
    assert!(perms.enforced_allowed_tools.iter().any(|t| t == "WebFetch"));
    assert!(!perms.enforced_allowed_tools.iter().any(|t| t == "Edit" || t == "Write" || t == "Bash"));

    tokio::time::sleep(Duration::from_millis(120)).await;
    let argv: Vec<String> =
        serde_json::from_str(&std::fs::read_to_string(&argv_log).unwrap()).unwrap();
    let tools_idx = argv.iter().position(|a| a == "--tools").expect("--tools passed");
    assert_eq!(argv[tools_idx + 1], "Read,Grep,Glob,WebSearch,WebFetch");
    let effort_idx = argv.iter().position(|a| a == "--effort").expect("--effort passed");
    assert_eq!(argv[effort_idx + 1], "low");
    let model_idx = argv.iter().position(|a| a == "--model").expect("--model passed");
    assert_eq!(argv[model_idx + 1], "claude-haiku-5-5");
    let perm_idx = argv
        .iter()
        .position(|a| a == "--permission-mode")
        .expect("--permission-mode passed");
    assert_eq!(argv[perm_idx + 1], "dontAsk");
    let dis_idx = argv
        .iter()
        .position(|a| a == "--disallowedTools")
        .expect("--disallowedTools passed");
    for blocked in ["Edit", "Write", "MultiEdit", "NotebookEdit", "Bash"] {
        assert!(
            argv[dis_idx + 1].split(',').any(|t| t == blocked),
            "read-only managed Claude lease must disallow `{blocked}`: {}",
            argv[dis_idx + 1]
        );
    }

    adapter.shutdown_project(&pid).await.unwrap();

    // 2. Silent model substitution in system.init MUST emit CanonicalThreadEvent::Error!
    let mut rx = adapter.subscribe();
    let _ = adapter
        .ensure_managed_thread(&pid, &binding, "force-substitute-claude")
        .await
        .unwrap();
    let mut saw_sub_error = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(CanonicalThreadEvent::Error { message, .. })) =
            tokio::time::timeout(Duration::from_millis(300), rx.recv()).await
            && message.contains("refusing silent model substitution")
        {
            saw_sub_error = true;
            break;
        }
    }
    assert!(
        saw_sub_error,
        "expected CanonicalThreadEvent::Error when Claude silently substitutes model"
    );

    assert!(adapter.thread_snapshot(&pid).await.unwrap().is_none());
    adapter
        .ensure_managed_thread(&pid, &binding, "force-substitute-claude")
        .await
        .unwrap();
    adapter
        .dispatch(&pid, DispatchMode::Prompt, "retry")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !matches!(
            rx.recv().await.unwrap(),
            CanonicalThreadEvent::AgentSettled { aborted: false, .. }
        ) {}
    })
    .await
    .unwrap();

    adapter.shutdown_project(&pid).await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn claude_side_consult_and_ephemeral_trier_pipe_prompt_over_stdin_without_plan_mode() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!(
        "anvil-claude-stdin-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let ws = tmp.join("ws");
    let contracts = tmp.join("contracts");
    let capture_log = tmp.join("capture.jsonl");
    let mock_bin = tmp.join("mock-claude-stdin.py");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

capture_path = {capture_path:?}
stdin_text = sys.stdin.read()
with open(capture_path, "a", encoding="utf-8") as f:
    f.write(json.dumps({{"argv": sys.argv[1:], "stdin": stdin_text}}) + "\n")

print(json.dumps({{
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "stdin-ok-1",
    "result": "stdin_len=" + str(len(stdin_text))
}}), flush=True)
"#,
        capture_path = capture_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = ClaudeLocalAdapter::new(contracts).with_claude_binary(&mock_bin);
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    let side_prompt = "Check header layout without editing files";
    let side_out = adapter
        .consult_side_thread(&binding, "claude-sonnet-5-5", side_prompt)
        .await
        .expect("side consult ok");
    assert_eq!(side_out, format!("stdin_len={}", side_prompt.len()));

    let trier_prompt = "Drive Studio UI via BrowserOS neo and check logs via Bash";
    let trier_out = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "claude-sonnet-5-5".to_string(),
                prompt: trier_prompt.to_string(),
                allow_web_research: false,
                allow_browseros: true,
                allow_shell: true,
                timeout_secs: 60,
            },
        )
        .await
        .expect("ephemeral trier ok");
    assert_eq!(
        trier_out.final_text,
        format!("stdin_len={}", trier_prompt.len())
    );

    let captures: Vec<serde_json::Value> = std::fs::read_to_string(&capture_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(captures.len(), 2);

    // 1. Side consultation: stdin carries prompt, argv uses dontAsk, Bash & edits disallowed.
    assert_eq!(captures[0]["stdin"], side_prompt);
    let side_argv: Vec<&str> = captures[0]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(!side_argv.contains(&side_prompt));
    assert!(!side_argv.contains(&"plan"));
    let side_perm = side_argv
        .iter()
        .position(|a| *a == "--permission-mode")
        .unwrap();
    assert_eq!(side_argv[side_perm + 1], "dontAsk");

    // 2. Human Trier ephemeral run: stdin carries prompt, argv uses dontAsk, Bash allowed, edits disallowed.
    assert_eq!(captures[1]["stdin"], trier_prompt);
    let trier_argv: Vec<&str> = captures[1]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(!trier_argv.contains(&trier_prompt));
    assert!(!trier_argv.contains(&"plan"));
    let trier_perm = trier_argv
        .iter()
        .position(|a| *a == "--permission-mode")
        .unwrap();
    assert_eq!(trier_argv[trier_perm + 1], "dontAsk");
    let trier_allowed = trier_argv
        .iter()
        .position(|a| *a == "--allowedTools")
        .unwrap();
    assert!(trier_argv[trier_allowed + 1].split(',').any(|t| t == "Bash"));
    let trier_disallowed = trier_argv
        .iter()
        .position(|a| *a == "--disallowedTools")
        .unwrap();
    for blocked in ["Edit", "Write", "MultiEdit", "NotebookEdit"] {
        assert!(
            trier_argv[trier_disallowed + 1]
                .split(',')
                .any(|t| t == blocked)
        );
    }
    assert!(
        !trier_argv[trier_disallowed + 1]
            .split(',')
            .any(|t| t == "Bash")
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn claude_stream_outcome_ignores_pre_tool_narration_and_rejects_error_subtypes_and_truncation() {
    let mid_turn_narration =
        "Next I'll read the per-harness usage parsers and the delta/accumulation logic.";
    let final_verdict = "Audit complete.\n```json\n{\"verdict\":\"issues_found\",\"summary\":\"Found telemetry gap.\"}\n```";

    // 1. Multi-turn stream with BOTH combined (text+tool_use) AND split (text -> tool_use -> tool_result)
    //    narration frames followed by final non-tool assistant + result(subtype=success):
    //    must select the final verdict, NEVER mid-turn narration.
    let multi_turn = [
        json!({"type": "system", "subtype": "init", "session_id": "s-multi"}).to_string(),
        json!({
            "type": "assistant",
            "message": {
                "id": "msg_1",
                "stop_reason": "tool_use",
                "content": [
                    {"type": "text", "text": "Let me inspect the runtime first."},
                    {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "a.rs"}}
                ]
            }
        })
        .to_string(),
        json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "fn main() {}"}]
            }
        })
        .to_string(),
        // Split frame: text emitted first under msg_2, then tool_use under msg_2.
        json!({
            "type": "assistant",
            "message": {
                "id": "msg_2",
                "content": [{"type": "text", "text": mid_turn_narration}]
            }
        })
        .to_string(),
        json!({
            "type": "assistant",
            "message": {
                "id": "msg_2",
                "stop_reason": "tool_use",
                "content": [{"type": "tool_use", "id": "toolu_2", "name": "Read", "input": {"file_path": "b.rs"}}]
            }
        })
        .to_string(),
        json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "toolu_2", "content": "pub fn usage() {}"}]
            }
        })
        .to_string(),
        json!({
            "type": "assistant",
            "message": {
                "id": "msg_3",
                "stop_reason": "end_turn",
                "content": [{"type": "text", "text": final_verdict}]
            }
        })
        .to_string(),
        json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": final_verdict,
            "usage": {"input_tokens": 500, "output_tokens": 120, "cache_read_input_tokens": 100}
        })
        .to_string(),
    ]
    .join("\n");

    let ok_outcome = parse_claude_stream_outcome(&multi_turn);
    assert!(ok_outcome.saw_result);
    assert!(!ok_outcome.result_is_error);
    assert_eq!(ok_outcome.final_answer(), Some(final_verdict));
    assert_eq!(
        parse_claude_stream_last_result(&multi_turn).as_deref(),
        Some(final_verdict)
    );
    assert_eq!(ok_outcome.input_tokens, 600);
    assert_eq!(ok_outcome.output_tokens, 120);
    assert_eq!(ok_outcome.cached_input_tokens, 100);

    // 2. `subtype: "error_max_turns"` with `is_error: false` and no `result` text after pre-tool
    //    narration MUST be flagged as an error and NEVER return mid-turn narration.
    let max_turns = [
        json!({"type": "system", "subtype": "init", "session_id": "s-max"}).to_string(),
        json!({
            "type": "assistant",
            "message": {
                "id": "msg_1",
                "content": [
                    {"type": "text", "text": mid_turn_narration},
                    {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "a.rs"}}
                ]
            }
        })
        .to_string(),
        json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "..."}]
            }
        })
        .to_string(),
        json!({
            "type": "result",
            "subtype": "error_max_turns",
            "is_error": false,
            "num_turns": 10,
            "usage": {"input_tokens": 400, "output_tokens": 80}
        })
        .to_string(),
    ]
    .join("\n");

    let max_turns_outcome = parse_claude_stream_outcome(&max_turns);
    assert!(max_turns_outcome.saw_result);
    assert!(max_turns_outcome.result_is_error);
    assert_eq!(
        max_turns_outcome.result_subtype.as_deref(),
        Some("error_max_turns")
    );
    assert!(max_turns_outcome.final_answer().is_none());
    assert!(parse_claude_stream_last_result(&max_turns).is_none());

    // Also verify `parse_claude_stream_events` surfaces `error_max_turns` as Error only.
    let pid = ProjectId::new("audit-proj");
    let mut tool_names = HashMap::new();
    let max_turns_evs = parse_claude_stream_events(
        &pid,
        "claude-max",
        &json!({
            "type": "result",
            "subtype": "error_max_turns",
            "is_error": false
        }),
        &mut tool_names,
    );
    assert!(matches!(
        max_turns_evs.as_slice(),
        [CanonicalThreadEvent::Error { .. }]
    ));

    // 3. Truncated mid-turn stream (early EOF after pre-tool narration + tool_use/tool_result, no
    //    `result` event) MUST NOT return the pre-tool narration as a final result.
    let truncated = [
        json!({
            "type": "assistant",
            "message": {
                "id": "msg_t1",
                "content": [{"type": "text", "text": mid_turn_narration}]
            }
        })
        .to_string(),
        json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "toolu_t1", "content": "..."}]
            }
        })
        .to_string(),
    ]
    .join("\n");
    let trunc_outcome = parse_claude_stream_outcome(&truncated);
    assert!(!trunc_outcome.saw_result);
    assert!(trunc_outcome.last_final_assistant_text.is_none());
    assert_eq!(
        trunc_outcome.last_any_assistant_text.as_deref(),
        Some(mid_turn_narration)
    );
    assert!(parse_claude_stream_last_result(&truncated).is_none());
}

#[tokio::test]
async fn claude_ephemeral_specialist_handles_large_multiturn_stdout_and_fails_on_incomplete_or_max_turns() {
    let tmp = std::env::temp_dir().join(format!(
        "anvil-claude-ephemeral-stream-{}",
        uuid::Uuid::new_v4()
    ));
    let ws = tmp.join("ws");
    let contracts = tmp.join("contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let mock_bin = tmp.join("fake-claude-stream");
    let script = r#"#!/usr/bin/env python3
import json, sys

prompt = sys.stdin.read()
mid = "Next I'll read the per-harness usage parsers and the delta/accumulation logic."

print(json.dumps({"type": "system", "subtype": "init", "session_id": "s-test"}), flush=True)

if "MODE=large_multiturn" in prompt:
    print(json.dumps({
        "type": "assistant",
        "message": {
            "id": "msg_1",
            "content": [{"type": "text", "text": mid}]
        }
    }), flush=True)
    print(json.dumps({
        "type": "assistant",
        "message": {
            "id": "msg_1",
            "stop_reason": "tool_use",
            "content": [{"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "big.rs"}}]
        }
    }), flush=True)
    # Emit >650 KB of tool_result stdout (well past the legacy 512 KB cap!)
    big_chunk = "x" * 170000
    for idx in range(4):
        print(json.dumps({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": f"toolu_{idx}", "content": big_chunk}]
            }
        }), flush=True)
    final_body = 'Audit complete.\n```json\n{"verdict":"issues_found","summary":"Telemetry delta bug confirmed."}\n```'
    print(json.dumps({
        "type": "assistant",
        "message": {
            "id": "msg_final",
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": final_body}]
        }
    }), flush=True)
    print(json.dumps({
        "type": "result",
        "subtype": "success",
        "is_error": False,
        "result": final_body,
        "usage": {"input_tokens": 1200, "output_tokens": 300, "cache_read_input_tokens": 200}
    }), flush=True)
elif "MODE=error_max_turns" in prompt:
    print(json.dumps({
        "type": "assistant",
        "message": {
            "id": "msg_1",
            "stop_reason": "tool_use",
            "content": [
                {"type": "text", "text": mid},
                {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "a.rs"}}
            ]
        }
    }), flush=True)
    print(json.dumps({
        "type": "result",
        "subtype": "error_max_turns",
        "is_error": False,
        "num_turns": 15,
        "usage": {"input_tokens": 900, "output_tokens": 110}
    }), flush=True)
elif "MODE=is_error_true" in prompt:
    print(json.dumps({
        "type": "result",
        "subtype": "error_during_execution",
        "is_error": True,
        "result": "Tool permission denied"
    }), flush=True)
elif "MODE=early_eof" in prompt:
    print(json.dumps({
        "type": "assistant",
        "message": {
            "id": "msg_1",
            "stop_reason": "tool_use",
            "content": [
                {"type": "text", "text": mid},
                {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "a.rs"}}
            ]
        }
    }), flush=True)
elif "MODE=empty_result_after_narration" in prompt:
    print(json.dumps({
        "type": "assistant",
        "message": {
            "id": "msg_1",
            "content": [{"type": "text", "text": mid}]
        }
    }), flush=True)
    print(json.dumps({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"}]
        }
    }), flush=True)
    print(json.dumps({
        "type": "result",
        "subtype": "success",
        "is_error": False,
        "result": ""
    }), flush=True)
"#;
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = ClaudeLocalAdapter::new(contracts).with_claude_binary(&mock_bin);
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());
    let make_spec = |mode: &str| anvil_workers::EphemeralHarnessRunSpec {
        model: "claude-sonnet-5-5".to_string(),
        prompt: format!("MODE={mode}"),
        allow_web_research: false,
        allow_browseros: true,
        allow_shell: false,
        timeout_secs: 60,
    };

    // 1. >650 KB multi-turn stream selects the true final JSON verdict, NOT mid-turn narration.
    let large_out = adapter
        .run_ephemeral_specialist(&binding, &make_spec("large_multiturn"))
        .await
        .expect("large multi-turn stream must succeed");
    assert!(
        large_out.final_text.contains("Telemetry delta bug confirmed."),
        "expected final verdict past 512 KB, got: {}",
        large_out.final_text
    );
    assert!(
        !large_out.final_text.contains("Next I'll read"),
        "mid-turn narration must not replace final verdict: {}",
        large_out.final_text
    );
    assert_eq!(large_out.input_tokens, 1400);
    assert_eq!(large_out.output_tokens, 300);

    // 2. `error_max_turns` MUST return Err naming `error_max_turns`.
    let max_err = adapter
        .run_ephemeral_specialist(&binding, &make_spec("error_max_turns"))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        max_err.contains("error_max_turns"),
        "expected error_max_turns error, got: {max_err}"
    );

    // 3. `is_error=true` MUST return Err with detail.
    let exec_err = adapter
        .run_ephemeral_specialist(&binding, &make_spec("is_error_true"))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        exec_err.contains("Tool permission denied"),
        "expected error detail, got: {exec_err}"
    );

    // 4. Truncated early EOF without `result` event MUST return Err.
    let eof_err = adapter
        .run_ephemeral_specialist(&binding, &make_spec("early_eof"))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        eof_err.contains("without a final result"),
        "expected incomplete/no-result error, got: {eof_err}"
    );

    // 5. Empty `result` after pre-tool narration MUST return Err (never return mid-turn narration).
    let empty_err = adapter
        .run_ephemeral_specialist(&binding, &make_spec("empty_result_after_narration"))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        empty_err.contains("without a final assistant answer"),
        "expected empty-final-answer error, got: {empty_err}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[tokio::test]
async fn claude_ephemeral_specialist_hardening_c1_h2_h4_h5_m2() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!(
        "anvil-claude-wi41-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let ws = tmp.join("ws");
    let contracts = tmp.join("contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let capture_log = tmp.join("capture.jsonl");
    let setsid_pid_file = tmp.join("setsid.pid");
    let inherited_pid_file = tmp.join("inherited.pid");
    let exhaustion_file = tmp.join("provider-exhaustion.json");

    let mock_bin = tmp.join("mock-claude-wi41");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time

argv = sys.argv[1:]
capture_log = {capture_log:?}
setsid_pid_file = {setsid_pid_file:?}
inherited_pid_file = {inherited_pid_file:?}

# Check argv first so stall mode does NOT read stdin (reproducing >64 KiB pipe deadlock!).
if any("stall-model" in a for a in argv):
    time.sleep(30)
    sys.exit(0)

prompt = sys.stdin.read()
with open(capture_log, "a", encoding="utf-8") as f:
    f.write(json.dumps({{"argv": argv, "stdin_len": len(prompt), "stdin_head": prompt[:32]}}) + "\n")

if "MODE=large_leading_dash" in prompt:
    print(json.dumps({{
        "type": "result",
        "subtype": "success",
        "is_error": False,
        "result": f"ok:len={{len(prompt)}}:head={{prompt[:16]}}"
    }}), flush=True)
elif "MODE=setsid_grandchild" in prompt:
    p = subprocess.Popen(["sleep", "120"], start_new_session=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    with open(setsid_pid_file, "w", encoding="utf-8") as f:
        f.write(str(p.pid))
    print(json.dumps({{
        "type": "result",
        "subtype": "success",
        "is_error": False,
        "result": "setsid_ok"
    }}), flush=True)
    # Keep root alive briefly so parent kills pgid + /proc descendants BEFORE root exits.
    time.sleep(10)
elif "MODE=inherited_early_exit" in prompt:
    p = subprocess.Popen(["sleep", "120"])
    with open(inherited_pid_file, "w", encoding="utf-8") as f:
        f.write(str(p.pid))
    sys.stderr.write("early crash while grandchild holds stdout/stderr\n")
    sys.stderr.flush()
    os._exit(2)
elif "MODE=non_utf8" in prompt:
    sys.stdout.buffer.write(b"\xff\xfe invalid utf8 noise\n")
    sys.stdout.buffer.write((json.dumps({{
        "type": "result",
        "subtype": "success",
        "is_error": False,
        "result": "utf8_resilient_ok"
    }}) + "\n").encode("utf-8"))
    sys.stdout.buffer.flush()
elif "MODE=stderr_429" in prompt:
    sys.stderr.write("Error: HTTP 429 Too Many Requests from Anthropic\n")
    sys.stderr.flush()
    sys.exit(1)
"#,
        capture_log = capture_log.to_string_lossy(),
        setsid_pid_file = setsid_pid_file.to_string_lossy(),
        inherited_pid_file = inherited_pid_file.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = ClaudeLocalAdapter::new(contracts)
        .with_claude_binary(&mock_bin)
        .with_ephemeral_min_timeout_secs(1);
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // 1. C1 + H2: >128 KiB prompt with leading `-` for read-only web-research + browseros
    //    (allow_shell = false) MUST succeed and NEVER grant Bash.
    let big_prompt = format!("--model-not-a-flag MODE=large_leading_dash\n{}", "X".repeat(160 * 1024));
    let out = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "claude-sonnet-5-5:medium".into(),
                prompt: big_prompt.clone(),
                allow_web_research: true,
                allow_browseros: true,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("large leading-dash prompt must succeed over stdin");
    assert_eq!(
        out.final_text,
        format!("ok:len={}:head=--model-not-a-fl", big_prompt.len())
    );
    let cap_lines: Vec<serde_json::Value> = std::fs::read_to_string(&capture_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let argv: Vec<&str> = cap_lines[0]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    let flag_val = |f: &str| -> &str {
        let idx = argv.iter().position(|a| *a == f).unwrap();
        argv[idx + 1]
    };
    assert!(
        !flag_val("--tools").split(',').any(|t| t == "Bash"),
        "C1: read-only web-research specialist must never add Bash to --tools: {argv:?}"
    );
    assert!(
        !flag_val("--allowedTools").split(',').any(|t| t == "Bash"),
        "C1: read-only web-research specialist must never add Bash to --allowedTools: {argv:?}"
    );
    assert!(
        flag_val("--disallowedTools").split(',').any(|t| t == "Bash"),
        "C1: read-only web-research specialist must keep Bash in --disallowedTools: {argv:?}"
    );

    // 2. H2: >128 KiB stdin + stalled child that never reads stdin MUST time out promptly under
    //    outer timeout (zero pre-timeout stdin pipe deadlock!).
    let stall_start = std::time::Instant::now();
    let stall_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "stall-model".into(),
                prompt: "Y".repeat(160 * 1024),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 2,
            },
        )
        .await
        .expect_err("stalled child with >128 KiB stdin must time out");
    assert!(
        stall_err.to_string().contains("timed out"),
        "expected timeout error, got: {stall_err}"
    );
    assert!(
        stall_start.elapsed() < Duration::from_secs(8),
        "H2: stalled stdin write must not deadlock past timeout (took {:?})",
        stall_start.elapsed()
    );

    // 3. H4: `setsid()` grandchild MUST be reaped when process group is torn down BEFORE child reap.
    let setsid_out = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "claude-sonnet-5-5".into(),
                prompt: "MODE=setsid_grandchild".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("setsid grandchild run must succeed");
    assert_eq!(setsid_out.final_text, "setsid_ok");
    let setsid_pid: u32 = std::fs::read_to_string(&setsid_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut setsid_dead = false;
    for _ in 0..40 {
        let alive = std::process::Command::new("kill")
            .args(["-0", &setsid_pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !alive {
            setsid_dead = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        setsid_dead,
        "H4: setsid() grandchild pid {setsid_pid} survived Claude ephemeral completion"
    );

    // 4. H4: Early child exit while grandchild inherits stdout/stderr MUST finish promptly (<3s).
    let early_start = std::time::Instant::now();
    let early_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "claude-sonnet-5-5".into(),
                prompt: "MODE=inherited_early_exit".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 30,
            },
        )
        .await
        .expect_err("early crash must return Err");
    assert!(
        early_start.elapsed() < Duration::from_secs(4),
        "H4: inherited-FD early exit stalled until timeout (took {:?})",
        early_start.elapsed()
    );
    assert!(
        early_err.to_string().contains("early crash"),
        "expected stderr detail, got: {early_err}"
    );
    let inh_pid: u32 = std::fs::read_to_string(&inherited_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let inh_alive = std::process::Command::new("kill")
        .args(["-0", &inh_pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    assert!(!inh_alive, "H4: inherited-FD grandchild pid {inh_pid} must be killed");

    // 5. H5: Non-UTF-8 stdout line before valid `result` MUST not truncate the stream.
    let utf8_out = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "claude-sonnet-5-5".into(),
                prompt: "MODE=non_utf8".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("non-UTF-8 stdout line must not break stream");
    assert_eq!(utf8_out.final_text, "utf8_resilient_ok");

    // 6. M2: Non-zero stderr 429 before any JSON `result` MUST record `anthropic-claude` quota latch.
    let prev_env = std::env::var_os("ANVIL_PROVIDER_EXHAUSTION_FILE");
    unsafe {
        std::env::set_var("ANVIL_PROVIDER_EXHAUSTION_FILE", &exhaustion_file);
    }
    let quota_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "claude-sonnet-5-5".into(),
                prompt: "MODE=stderr_429".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect_err("stderr 429 must return Err");
    assert!(quota_err.to_string().contains("429"));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let rec = anvil_cli_runtime::get_provider_quota_exhausted_at(
        Some(&exhaustion_file),
        "anthropic-claude",
        now,
    );
    match prev_env {
        Some(v) => unsafe { std::env::set_var("ANVIL_PROVIDER_EXHAUSTION_FILE", v) },
        None => unsafe { std::env::remove_var("ANVIL_PROVIDER_EXHAUSTION_FILE") },
    }
    assert!(
        rec.is_some(),
        "M2: non-result stderr 429 must latch `anthropic-claude` quota signal"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[path = "support/consult.rs"]
mod consult;

#[tokio::test]
async fn claude_reject_partial_answers() {
    consult::reject_partial_answers(
        |dir, bin| Box::new(ClaudeLocalAdapter::new(dir.join("sessions")).with_claude_binary(bin)),
        "claude-sonnet-5-5",
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"edited"}]}}),
        json!({"type":"result","subtype":"success","result":"done"}),
    ).await;
}

#[path = "support/persistent.rs"]
mod persistent;

#[tokio::test]
async fn claude_error_stops_queue() {
    persistent::error_stops_queue(
        |dir, bin| Box::new(ClaudeLocalAdapter::new(dir.join("sessions")).with_claude_binary(bin)),
        "claude-sonnet-5-5",
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"edited"}]}}),
        json!({"type":"result","subtype":"success","is_error":true,"result":"failed"}),
    ).await;
}

#[path = "support/queue.rs"]
mod queue;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_follow_up_racing_settlement_drains_once() {
    queue::race_settlement(
        |dir, bin| Box::new(ClaudeLocalAdapter::new(dir.join("sessions")).with_claude_binary(bin)),
        "claude-sonnet-5-5",
        json!({"type":"result","subtype":"success","result":"done"}),
    )
    .await;
}

#[tokio::test]
async fn claude_failed_write_has_no_start() {
    persistent::failed_write_has_no_start(
        |dir, bin| Box::new(ClaudeLocalAdapter::new(dir.join("sessions")).with_claude_binary(bin)),
        "claude-sonnet-5-5",
    )
    .await;
}
