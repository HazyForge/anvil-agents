use std::path::PathBuf;

use anvil_projects::{HarnessKind, ProjectId, WorkerId, WorkspaceBinding};
use anvil_workers::{
    CanonicalThreadEvent, DEFAULT_PI_MODEL, PiLocalAdapter, WorkerHarnessAdapter, WorkerRegistry,
    discover_pi_external_sessions, encode_pi_session_dir_name, normalize_pi_model,
    parse_git_status_changed_files, parse_pi_rpc_event, split_provider_model,
    summarize_pi_raw_event,
};
use serde_json::json;

#[test]
fn pi_session_dir_encoding_and_model_splitting_match_pi_spec() {
    assert_eq!(
        encode_pi_session_dir_name("/home/palehazy/CodingFiles/HAZYFORGE/hazy-trade"),
        "--home-palehazy-CodingFiles-HAZYFORGE-hazy-trade--"
    );
    assert_eq!(
        split_provider_model("google-ai-ultra/gemini-4-neon"),
        (Some("google-ai-ultra"), "gemini-4-neon")
    );
    assert_eq!(
        split_provider_model("openai-codex/gpt-6.2-sol"),
        (Some("openai-codex"), "gpt-6.2-sol")
    );
    assert_eq!(split_provider_model("gpt-6.2-sol"), (None, "gpt-6.2-sol"));
    assert_eq!(DEFAULT_PI_MODEL, "google-ai-ultra/gemini-4-neon");
    assert_eq!(HarnessKind::Pi.default_model(), "google-ai-ultra/gemini-4-neon");
    assert_eq!(normalize_pi_model(""), "google-ai-ultra/gemini-4-neon");
    assert_eq!(normalize_pi_model("gemini-4-neon"), "google-ai-ultra/gemini-4-neon");
    assert_eq!(
        normalize_pi_model("gemini-4-hydrogen:high"),
        "google-ai-ultra/gemini-4-hydrogen:high"
    );
    assert_eq!(normalize_pi_model("carbon"), "google-ai-ultra/gemini-4-carbon");
    assert_eq!(
        normalize_pi_model("gemini-3.5-flash-lite"),
        "google-ai-ultra/gemini-3.5-flash-lite"
    );
    assert_eq!(
        normalize_pi_model("google/gemini-4-neon"),
        "google/gemini-4-neon"
    );
    assert_eq!(
        normalize_pi_model("openai-codex/gpt-6.2-sol"),
        "openai-codex/gpt-6.2-sol"
    );
}

#[test]
fn parse_pi_rpc_events_covers_tools_messages_queues_and_settled() {
    let pid = ProjectId::new("hazy-trade");
    let tid = "sess-123";

    let ev_start = parse_pi_rpc_event(
        &pid,
        tid,
        &json!({
            "type": "tool_execution_start",
            "toolCallId": "call_1",
            "toolName": "edit",
            "args": {"path": "src/candles.rs"}
        }),
    )
    .expect("tool start parsed");
    assert!(matches!(
        ev_start,
        CanonicalThreadEvent::ToolStarted { ref tool_name, ref args_summary, .. }
            if tool_name == "edit" && args_summary.contains("src/candles.rs")
    ));

    let ev_end = parse_pi_rpc_event(
        &pid,
        tid,
        &json!({
            "type": "tool_execution_end",
            "toolCallId": "call_1",
            "toolName": "edit",
            "isError": false,
            "result": {"content": [{"type": "text", "text": "Updated 12 lines"}]}
        }),
    )
    .expect("tool end parsed");
    assert!(matches!(
        ev_end,
        CanonicalThreadEvent::ToolFinished { is_error: false, ref result_summary, .. }
            if result_summary.contains("Updated 12 lines")
    ));

    let ev_msg = parse_pi_rpc_event(
        &pid,
        tid,
        &json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "content": [{"type": "text", "text": "Candlestick series wired and tested."}]
            }
        }),
    )
    .expect("assistant msg parsed");
    assert!(matches!(
        ev_msg,
        CanonicalThreadEvent::AssistantMessage { ref text, .. }
            if text.contains("Candlestick series")
    ));

    let ev_settled = parse_pi_rpc_event(
        &pid,
        tid,
        &json!({"type": "agent_settled", "aborted": false}),
    )
    .expect("settled parsed");
    assert!(matches!(
        ev_settled,
        CanonicalThreadEvent::AgentSettled { aborted: false, .. }
    ));
}

#[test]
fn discovers_and_compacts_external_pi_sessions_read_only() {
    let tmp = std::env::temp_dir().join(format!("anvil-pi-ext-{}", uuid::Uuid::new_v4()));
    let ws = "/tmp/demo-project";
    let encoded = encode_pi_session_dir_name(ws);
    let session_dir = tmp.join(&encoded);
    std::fs::create_dir_all(&session_dir).unwrap();

    let session_file = session_dir.join("2026-12-03_abc123.jsonl");
    let lines = [
        json!({"type":"session","version":3,"id":"abc123","timestamp":"2026-12-03T10:00:00Z","cwd":ws}),
        json!({"type":"model_change","provider":"openai-codex","modelId":"gpt-6.2-sol"}),
        json!({"type":"message","id":"m1","parentId":null,"timestamp":"2026-12-03T10:00:01Z","message":{"role":"user","content":"Check cargo tests"}}),
        json!({"type":"message","id":"m2","parentId":"m1","timestamp":"2026-12-03T10:00:05Z","message":{"role":"assistant","content":[{"type":"toolCall","name":"bash"},{"type":"text","text":"All 14 cargo tests pass."}]}}),
    ];
    let body = lines
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&session_file, body).unwrap();

    let found = discover_pi_external_sessions(&tmp, &WorkerId::local(), ws, 5).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id, "abc123");
    assert_eq!(found[0].model, "openai-codex/gpt-6.2-sol");
    assert!(found[0].summary.contains("All 14 cargo tests pass."));
    assert!(found[0].summary.contains("bash"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn local_adapter_verifies_and_initializes_git_workspace_safely() {
    let tmp = std::env::temp_dir().join(format!("anvil-pi-git-{}", uuid::Uuid::new_v4()));
    let sessions_dir = tmp.join("sessions");
    let ws_dir = tmp.join("scratch-trade");

    let adapter = PiLocalAdapter::new(sessions_dir);
    let before = adapter
        .verify_workspace(&ws_dir.to_string_lossy())
        .await
        .unwrap();
    assert!(!before.exists);
    assert!(!before.is_git_repo);

    let binding: WorkspaceBinding = adapter
        .init_git_workspace(&ws_dir.to_string_lossy())
        .await
        .unwrap();
    assert!(binding.verified_git);
    assert!(binding.worker_id.is_local());

    let after = adapter.verify_workspace(&binding.path).await.unwrap();
    assert!(after.exists);
    assert!(after.is_git_repo);

    // WorkerRegistry resolves ("local", Pi) cleanly.
    let reg = WorkerRegistry::with_local_pi(PathBuf::from(&tmp)).await;
    let check = reg
        .verify_workspace(&WorkerId::local(), HarnessKind::Pi, &binding.path)
        .await
        .unwrap();
    assert!(check.is_git_repo);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn raw_event_summarizer_and_git_status_parser_work_accurately() {
    // Streaming char deltas and successful RPC acks are skipped.
    assert!(summarize_pi_raw_event(&json!({"type": "message_update"})).is_none());
    assert!(summarize_pi_raw_event(&json!({"type": "tool_execution_update"})).is_none());
    assert!(summarize_pi_raw_event(&json!({"type": "response", "success": true})).is_none());

    // Failed RPC response is preserved.
    let (ev_t, summary) = summarize_pi_raw_event(&json!({
        "type": "response",
        "command": "prompt",
        "success": false,
        "error": "busy"
    }))
    .expect("failed rpc captured");
    assert_eq!(ev_t, "rpc_error");
    assert!(summary.contains("busy"));

    // Tool executions and full assistant messages are preserved.
    let (ev_t, summary) = summarize_pi_raw_event(&json!({
        "type": "tool_execution_end",
        "toolName": "bash",
        "isError": false,
        "result": {"content": [{"type": "text", "text": "test result: ok. 12 passed"}]}
    }))
    .expect("tool end captured");
    assert_eq!(ev_t, "tool_execution_end");
    assert!(summary.contains("12 passed"));

    let files = parse_git_status_changed_files(
        "?? README.md\n M src/main.rs\nR  old.rs -> src/new.rs\n?? \"docs/slime guide.md\"\n",
    );
    assert_eq!(
        files,
        vec![
            "README.md".to_string(),
            "src/main.rs".to_string(),
            "src/new.rs".to_string(),
            "docs/slime guide.md".to_string()
        ]
    );
}

#[tokio::test]
async fn inspect_workspace_diff_and_sync_stack_contract_work_end_to_end() {
    let tmp = std::env::temp_dir().join(format!("anvil-pi-diff-{}", uuid::Uuid::new_v4()));
    let sessions_dir = tmp.join("sessions");
    let ws_dir = tmp.join("slime-repo");
    let pid = ProjectId::new("slime-hq");

    let adapter = PiLocalAdapter::new(sessions_dir.clone());
    let binding = adapter
        .init_git_workspace(&ws_dir.to_string_lossy())
        .await
        .unwrap();

    // Write an untracked file and confirm real git evidence picks it up even with 0 commits.
    std::fs::write(ws_dir.join("index.html"), "<h1>Slime HQ</h1>\n").unwrap();
    let ev = adapter
        .inspect_workspace_diff(&binding.path)
        .await
        .unwrap();
    assert!(ev.exists);
    assert!(ev.is_git_repo);
    assert_eq!(ev.changed_files, vec!["index.html".to_string()]);
    assert!(ev.status_short.contains("index.html"));

    // Sync the cache-preserving stack contract and confirm both extension & contract exist.
    adapter
        .sync_stack_contract(&pid, "# Active Lease\n- wi-1: Build Slime Website")
        .await
        .unwrap();
    let ext_file = sessions_dir.join("slime-hq").join("anvil-stack-section.ts");
    let contract_file = sessions_dir.join("slime-hq").join("stack-contract.md");
    assert!(ext_file.is_file());
    assert!(contract_file.is_file());
    let ext_src = std::fs::read_to_string(&ext_file).unwrap();
    assert!(ext_src.contains("systemPromptOptions.sections.anvil_project_stack"));
    let contract_src = std::fs::read_to_string(&contract_file).unwrap();
    assert!(contract_src.contains("wi-1: Build Slime Website"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn pi_proxies_extension_ui_request_and_writes_extension_ui_response() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let tmp = std::env::temp_dir().join(format!("anvil-pi-ui-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("ws");
    let sessions = tmp.join("pi-sessions");
    let reply_log = tmp.join("pi_ui_resp.jsonl");
    let mock_bin = tmp.join("mock-pi-ui.py");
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
    t = msg.get("type")
    if t == "get_state":
        print(json.dumps({{
            "type": "response",
            "id": msg.get("id"),
            "command": "get_state",
            "success": True,
            "data": {{"sessionId": "pi-ui-sess-1", "isStreaming": False}}
        }}), flush=True)
    elif t == "prompt":
        print(json.dumps({{
            "type": "response",
            "id": msg.get("id"),
            "command": "prompt",
            "success": True,
            "data": {{"disposition": "accepted"}}
        }}), flush=True)
        print(json.dumps({{
            "type": "extension_ui_request",
            "id": "ext-sel-7",
            "method": "select",
            "title": "Select deploy target",
            "options": ["Staging (Recommended)", "Production"]
        }}), flush=True)
    elif t == "extension_ui_response":
        with open(reply_log, "a", encoding="utf-8") as f:
            f.write(json.dumps(msg) + "\n")
        print(json.dumps({{"type": "agent_settled", "aborted": False}}), flush=True)
"#,
        reply_log = reply_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = PiLocalAdapter::new(sessions).with_pi_binary(&mock_bin);
    let mut rx = adapter.subscribe();
    let pid = ProjectId::new("pi-ui-proj");
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    adapter
        .ensure_managed_thread(&pid, &binding, "google-ai-ultra/gemini-4-neon")
        .await
        .unwrap();
    adapter
        .dispatch(&pid, anvil_workers::DispatchMode::Prompt, "Deploy app")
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
            assert_eq!(harness_kind, HarnessKind::Pi);
            assert_eq!(questions.len(), 1);
            assert_eq!(questions[0].options.len(), 2);
            assert!(questions[0].options[0].recommended);
            req_id_seen = Some(request_id);
            break;
        }
    }
    let request_id = req_id_seen.expect("expected Pi extension_ui_request UserInputRequested");

    adapter
        .respond_to_user_input(
            &pid,
            &request_id,
            anvil_workers::BuilderUserInputResolution::Answered {
                answers: vec![anvil_workers::BuilderQuestionAnswer {
                    question_id: "q1".into(),
                    answers: vec!["Staging (Recommended)".into()],
                }],
            },
        )
        .await
        .unwrap();

    let mut settled = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(CanonicalThreadEvent::AgentSettled { .. })) =
            tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
        {
            settled = true;
            break;
        }
    }
    assert!(settled);

    let ui_resp: serde_json::Value =
        serde_json::from_str(std::fs::read_to_string(&reply_log).unwrap().trim()).unwrap();
    assert_eq!(ui_resp["type"], "extension_ui_response");
    assert_eq!(ui_resp["id"], "ext-sel-7");
    assert_eq!(ui_resp["value"], "Staging (Recommended)");

    adapter.shutdown_project(&pid).await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[tokio::test]
async fn pi_dispatch_resets_is_busy_on_rpc_error_and_shutdown_kills_grandchild_pgid() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    use anvil_workers::DispatchMode;

    let tmp = std::env::temp_dir().join(format!("anvil-pi-audit-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("ws");
    let sessions = tmp.join("sessions");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&sessions).unwrap();
    let grandchild_pid_file = tmp.join("pi-grandchild.pid");

    let mock_bin = tmp.join("mock-pi-rpc.sh");
    let script = format!(
        r#"#!/bin/sh
sleep 30 &
echo $! > "{pid_file}"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
  if printf '%s' "$line" | grep -q '"type":"get_state"'; then
    printf '{{"type":"response","id":"%s","success":true,"data":{{"sessionId":"sess-err-test","sessionFile":"/tmp/sess.jsonl","model":{{"id":"mock-pi"}}}}}}\n' "$id"
  else
    printf '{{"type":"response","id":"%s","success":false,"error":"simulated prompt rejection"}}\n' "$id"
  fi
done
"#,
        pid_file = grandchild_pid_file.display()
    );
    std::fs::write(&mock_bin, script).unwrap();
    let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_bin, perms).unwrap();

    let adapter = PiLocalAdapter::new(sessions).with_pi_binary(mock_bin);
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());
    let pid = ProjectId::new("pi-err-reset");

    adapter
        .ensure_managed_thread(&pid, &binding, "mock-pi")
        .await
        .expect("managed pi thread should start");

    let err = adapter
        .dispatch(&pid, DispatchMode::Prompt, "run failing rpc")
        .await;
    assert!(err.is_err(), "expected RPC rejection error");

    let snap = adapter.thread_snapshot(&pid).await.unwrap().unwrap();
    assert!(
        !snap.is_busy,
        "PiLocalAdapter::dispatch must reset is_busy=false when send_rpc fails"
    );

    let gpid: u32 = std::fs::read_to_string(&grandchild_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    adapter.shutdown_project(&pid).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let alive = std::process::Command::new("kill")
        .args(["-0", &gpid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    assert!(
        !alive,
        "shutdown_project must kill pi grandchild pid {gpid} via process group"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}
