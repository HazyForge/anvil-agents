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
  elif printf '%s' "$line" | grep -q 'accepted prompt'; then
    printf '{{"type":"response","id":"%s","success":true}}\n' "$id"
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

    adapter
        .dispatch(&pid, DispatchMode::Prompt, "accepted prompt")
        .await
        .unwrap();
    assert!(
        adapter
            .dispatch(&pid, DispatchMode::Prompt, "rejected")
            .await
            .is_err()
    );
    assert!(
        adapter
            .thread_snapshot(&pid)
            .await
            .unwrap()
            .unwrap()
            .is_busy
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

#[cfg(unix)]
#[tokio::test]
async fn pi_ephemeral_specialist_hardening_c2_h3_h4_h5_l1() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    // 0. C2: `pi/` prefix stripped cleanly in normalize_pi_model and split_provider_model.
    assert_eq!(
        anvil_workers::normalize_pi_model("pi/google-ai-ultra/gemini-4-neon:xhigh"),
        "google-ai-ultra/gemini-4-neon:xhigh"
    );
    assert_eq!(
        anvil_workers::split_provider_model("pi/google-ai-ultra/gemini-4-neon:xhigh"),
        (Some("google-ai-ultra"), "gemini-4-neon:xhigh")
    );
    assert_eq!(
        anvil_workers::normalize_pi_model("pi/neon:xhigh"),
        "google-ai-ultra/gemini-4-neon:xhigh"
    );

    let tmp = std::env::temp_dir().join(format!(
        "anvil-pi-wi41-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let ws = tmp.join("ws");
    let sessions = tmp.join("sessions");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&sessions).unwrap();

    let capture_log = tmp.join("capture.jsonl");
    let setsid_pid_file = tmp.join("setsid.pid");
    let inherited_pid_file = tmp.join("inherited.pid");
    let fail_closed_marker = tmp.join("should_not_spawn.marker");

    let mock_bin = tmp.join("mock-pi-wi41");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time

argv = sys.argv[1:]
capture_log = {capture_log:?}
setsid_pid_file = {setsid_pid_file:?}
inherited_pid_file = {inherited_pid_file:?}
fail_closed_marker = {fail_closed_marker:?}

if any("stall-model" in a for a in argv):
    time.sleep(30)
    sys.exit(0)

prompt = sys.stdin.read()
if "MODE=must_not_spawn" in prompt:
    with open(fail_closed_marker, "w", encoding="utf-8") as f:
        f.write("spawned")
    sys.exit(0)

agent_dir = ""
if "--agent-dir" in argv:
    idx = argv.index("--agent-dir")
    if idx + 1 < len(argv):
        agent_dir = argv[idx + 1]

with open(capture_log, "a", encoding="utf-8") as f:
    f.write(json.dumps({{
        "argv": argv,
        "agent_dir": agent_dir,
        "stdin_len": len(prompt),
        "stdin_head": prompt[:32]
    }}) + "\n")

if "MODE=large_leading_dash" in prompt:
    ans = f"pi_ok:len={{len(prompt)}}:head={{prompt[:16]}}"
    print(json.dumps({{"type":"message_end","message":{{"role":"assistant","content":[{{"type":"text","text":ans}}],"usage":{{"input":60,"output":15,"cacheRead":10}}}}}}), flush=True)
    print(json.dumps({{"type":"agent_end","messages":[{{"role":"assistant","content":[{{"type":"text","text":ans}}]}}]}}), flush=True)
elif "MODE=concurrent_" in prompt:
    settings_ok = os.path.isfile(os.path.join(agent_dir, "settings.json"))
    time.sleep(0.15)
    ans = f"dir={{agent_dir}}|settings={{settings_ok}}"
    print(json.dumps({{"type":"agent_end","messages":[{{"role":"assistant","content":[{{"type":"text","text":ans}}]}}]}}), flush=True)
elif "MODE=setsid_grandchild" in prompt:
    p = subprocess.Popen(["sleep", "120"], start_new_session=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    with open(setsid_pid_file, "w", encoding="utf-8") as f:
        f.write(str(p.pid))
    print(json.dumps({{"type":"agent_end","messages":[{{"role":"assistant","content":[{{"type":"text","text":"setsid_pi_ok"}}]}}]}}), flush=True)
    time.sleep(10)
elif "MODE=inherited_early_exit" in prompt:
    p = subprocess.Popen(["sleep", "120"])
    with open(inherited_pid_file, "w", encoding="utf-8") as f:
        f.write(str(p.pid))
    sys.stderr.write("pi crashed before agent_end\n")
    sys.stderr.flush()
    os._exit(2)
elif "MODE=early_eof_no_agent_end" in prompt:
    print(json.dumps({{"type":"message_end","message":{{"role":"assistant","content":[{{"type":"text","text":"partial without agent_end"}}]}}}}), flush=True)
elif "MODE=pretool_then_tool_empty" in prompt:
    print(json.dumps({{"type":"message_end","message":{{"role":"assistant","content":[{{"type":"text","text":"Checking file first"}}]}}}}) , flush=True)
    print(json.dumps({{"type":"tool_execution_start","toolCallId":"t1","toolName":"read"}}), flush=True)
    print(json.dumps({{"type":"tool_execution_end","toolCallId":"t1","toolName":"read","isError":False}}), flush=True)
    sys.stderr.write("pi diagnostic stderr hint on empty exit-0\n")
    sys.stderr.flush()
    print(json.dumps({{"type":"agent_end","messages":[{{"role":"assistant","content":[{{"type":"text","text":"Checking file first"}}]}},{{"role":"toolResult","content":[{{"type":"text","text":"ok"}}]}}]}}), flush=True)
elif "MODE=transient_error_recovered" in prompt:
    print(json.dumps({{"type":"message_end","message":{{"role":"assistant","stopReason":"error","errorMessage":"temporary 503 overload","content":[]}}}}), flush=True)
    print(json.dumps({{"type":"message_end","message":{{"role":"assistant","content":[{{"type":"text","text":"pi_recovered_ok"}}],"usage":{{"input":30,"output":12,"cacheRead":5}}}}}}), flush=True)
    print(json.dumps({{"type":"agent_end","messages":[{{"role":"assistant","stopReason":"stop","content":[{{"type":"text","text":"pi_recovered_ok"}}]}}]}}), flush=True)
"#,
        capture_log = capture_log.to_string_lossy(),
        setsid_pid_file = setsid_pid_file.to_string_lossy(),
        inherited_pid_file = inherited_pid_file.to_string_lossy(),
        fail_closed_marker = fail_closed_marker.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = std::sync::Arc::new(
        PiLocalAdapter::new(sessions.clone())
            .with_pi_binary(&mock_bin)
            .with_ephemeral_min_timeout_secs(1),
    );
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // 1. C2 + H3: `pi/google-ai-ultra/gemini-4-neon:xhigh` strips `pi/` -> `--provider google-ai-ultra
    //    --model gemini-4-neon:xhigh` + >128 KiB leading-`-` prompt piped via `-p` stdin.
    let big_prompt = format!(
        "--no-tools MODE=large_leading_dash\n{}",
        "P".repeat(160 * 1024)
    );
    let out = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "pi/google-ai-ultra/gemini-4-neon:xhigh".into(),
                prompt: big_prompt.clone(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("pi/ prefixed model + large leading-dash stdin prompt must succeed");
    assert_eq!(
        out.final_text,
        format!("pi_ok:len={}:head=--no-tools MODE=", big_prompt.len())
    );
    assert_eq!(
        out.resolved_model.as_deref(),
        Some("google-ai-ultra/gemini-4-neon:xhigh")
    );
    let caps: Vec<serde_json::Value> = std::fs::read_to_string(&capture_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let argv: Vec<&str> = caps[0]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    let prov_idx = argv.iter().position(|a| *a == "--provider").unwrap();
    assert_eq!(argv[prov_idx + 1], "google-ai-ultra", "C2: must not emit --provider pi: {argv:?}");
    let model_idx = argv.iter().position(|a| *a == "--model").unwrap();
    assert_eq!(argv[model_idx + 1], "gemini-4-neon:xhigh");
    assert!(argv.contains(&"-p"), "H3: pi must run with -p reading prompt from stdin: {argv:?}");
    assert!(!argv.iter().any(|a| a.contains("MODE=large_leading_dash")));

    // 2. H3: Concurrent runs get unique `_ephemeral_runs/<uuid>/pi-agent-dir` dirs & RAII cleanup.
    let spec_a = anvil_workers::EphemeralHarnessRunSpec {
        model: "google-ai-ultra/gemini-4-neon".into(),
        prompt: "MODE=concurrent_a".into(),
        allow_web_research: false,
        allow_browseros: false,
        allow_shell: false,
        timeout_secs: 15,
    };
    let spec_b = anvil_workers::EphemeralHarnessRunSpec {
        model: "google-ai-ultra/gemini-4-neon".into(),
        prompt: "MODE=concurrent_b".into(),
        allow_web_research: false,
        allow_browseros: false,
        allow_shell: false,
        timeout_secs: 15,
    };
    let (res_a, res_b) = tokio::join!(
        adapter.run_ephemeral_specialist(&binding, &spec_a),
        adapter.run_ephemeral_specialist(&binding, &spec_b)
    );
    let text_a = res_a.expect("pi concurrent A ok").final_text;
    let text_b = res_b.expect("pi concurrent B ok").final_text;
    assert!(text_a.contains("|settings=True") && text_b.contains("|settings=True"));
    assert_ne!(text_a, text_b);
    let dir_a = text_a.strip_prefix("dir=").unwrap().split('|').next().unwrap();
    let dir_b = text_b.strip_prefix("dir=").unwrap().split('|').next().unwrap();
    assert!(dir_a.contains("_ephemeral_runs") && dir_b.contains("_ephemeral_runs"));
    assert!(
        !std::path::Path::new(dir_a).exists() && !std::path::Path::new(dir_b).exists(),
        "RAII guard must remove staged pi-agent-dir after run completes"
    );

    // 3. H3: Staging failure fails closed without spawning pi against host `~/.pi/agent`.
    let blocking_file = tmp.join("not-a-dir");
    std::fs::write(&blocking_file, "blocker").unwrap();
    let fail_adapter = PiLocalAdapter::new(blocking_file)
        .with_pi_binary(&mock_bin)
        .with_ephemeral_min_timeout_secs(1);
    let stage_err = fail_adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "google-ai-ultra/gemini-4-neon".into(),
                prompt: "MODE=must_not_spawn".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect_err("pi staging failure must fail closed");
    assert!(
        stage_err
            .to_string()
            .contains("stage isolated ephemeral PI_CODING_AGENT_DIR")
    );
    assert!(!fail_closed_marker.exists());

    // 4. H2/H3: >128 KiB stdin + stalled child times out promptly at 2s.
    let stall_start = std::time::Instant::now();
    let stall_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "stall-model".into(),
                prompt: "Q".repeat(160 * 1024),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 2,
            },
        )
        .await
        .expect_err("stalled pi must time out");
    assert!(stall_err.to_string().contains("timed out"));
    assert!(stall_start.elapsed() < Duration::from_secs(8));

    // 5. H4: `setsid()` grandchild reaped on normal exit + inherited-FD early exit finishes promptly.
    let setsid_out = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "google-ai-ultra/gemini-4-neon".into(),
                prompt: "MODE=setsid_grandchild".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("setsid pi ok");
    assert_eq!(setsid_out.final_text, "setsid_pi_ok");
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
    assert!(setsid_dead, "H4: setsid() grandchild pid {setsid_pid} survived Pi exit");

    let early_start = std::time::Instant::now();
    let early_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "google-ai-ultra/gemini-4-neon".into(),
                prompt: "MODE=inherited_early_exit".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 30,
            },
        )
        .await
        .expect_err("early exit must return Err");
    assert!(early_start.elapsed() < Duration::from_secs(4));
    assert!(early_err.to_string().contains("pi crashed before agent_end"));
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

    // 6. H5 + L1: Early EOF without `agent_end` returns Err; pre-tool text cleared on tool events +
    //    exit-0 empty output includes stderr excerpt; transient error recovered by clean `agent_end` succeeds.
    let eof_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "google-ai-ultra/gemini-4-neon".into(),
                prompt: "MODE=early_eof_no_agent_end".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect_err("early EOF without agent_end must return Err");
    assert!(eof_err.to_string().contains("agent_end"));

    let empty_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "google-ai-ultra/gemini-4-neon".into(),
                prompt: "MODE=pretool_then_tool_empty".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect_err("pre-tool text followed by toolResult without post-tool reply must return Err");
    assert!(
        empty_err
            .to_string()
            .contains("pi diagnostic stderr hint on empty exit-0"),
        "L1: exit-0 empty output must include stderr excerpt, got: {empty_err}"
    );

    let recovered = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "google-ai-ultra/gemini-4-neon".into(),
                prompt: "MODE=transient_error_recovered".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("transient error recovered by clean agent_end must succeed");
    assert_eq!(recovered.final_text, "pi_recovered_ok");
    assert_eq!(recovered.input_tokens, 35);
    assert_eq!(recovered.cached_input_tokens, 5);
    assert_eq!(recovered.output_tokens, 12);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[path = "support/consult.rs"]
mod consult;

#[tokio::test]
async fn pi_reject_partial_answers() {
    consult::reject_partial_answers(
        |dir, bin| Box::new(PiLocalAdapter::new(dir.join("sessions")).with_pi_binary(bin)),
        "mock-pi",
        json!({"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"edited"}]}}),
        json!({"type":"agent_end","messages":[{"role":"assistant","content":[{"type":"text","text":"done"}]}]}),
    ).await;
}
