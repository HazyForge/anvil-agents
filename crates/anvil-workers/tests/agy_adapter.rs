use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use anvil_projects::{HarnessKind, ProjectId, WorkerId, WorkspaceBinding};
use anvil_workers::{
    AgyLocalAdapter, AgyStreamParserState, CanonicalThreadEvent, DEFAULT_AGY_MODEL, DispatchMode,
    WorkerHarnessAdapter, WorkerRegistry, discover_agy_external_sessions, normalize_agy_model,
    normalize_agy_tool_name, parse_agy_stream_events, summarize_agy_raw_event,
    workspace_uris_match,
};
use serde_json::json;

#[test]
fn agy_model_normalization_defaults_to_gemini_4_neon_high() {
    assert_eq!(DEFAULT_AGY_MODEL, "gemini-4-neon-high");
    assert_eq!(HarnessKind::Agy.default_model(), "gemini-4-neon-high");
    assert_eq!(HarnessKind::Agy.as_str(), "agy");
    assert_eq!(HarnessKind::parse_loose("agy"), Some(HarnessKind::Agy));
    assert_eq!(
        HarnessKind::parse_loose("antigravity"),
        Some(HarnessKind::Agy)
    );
    assert_eq!(
        HarnessKind::parse_loose("antigravity-cli"),
        Some(HarnessKind::Agy)
    );

    assert_eq!(normalize_agy_model(""), "gemini-4-neon-high");
    assert_eq!(normalize_agy_model("neon"), "gemini-4-neon-high");
    assert_eq!(normalize_agy_model("neon-xhigh"), "gemini-4-neon-xhigh");
    assert_eq!(normalize_agy_model("carbon"), "gemini-4-carbon-high");
    assert_eq!(
        normalize_agy_model("antigravity/gemini-4-neon-low"),
        "gemini-4-neon-low"
    );
    assert_eq!(
        normalize_agy_model("google/gemini-4-hydrogen-medium"),
        "gemini-4-hydrogen-medium"
    );
}

#[test]
fn agy_stream_json_parser_maps_tools_steps_deltas_and_results() {
    let pid = ProjectId::new("anvil-core");
    let mut state = AgyStreamParserState::default();

    assert_eq!(normalize_agy_tool_name("run_command"), "bash");
    assert_eq!(normalize_agy_tool_name("edit_file"), "edit");
    assert_eq!(normalize_agy_tool_name("replace_file_content"), "edit");
    assert_eq!(normalize_agy_tool_name("write_file"), "write");
    assert_eq!(normalize_agy_tool_name("write_to_file"), "write");
    assert_eq!(normalize_agy_tool_name("read_file"), "read");
    assert_eq!(normalize_agy_tool_name("grep_search"), "grep");
    assert_eq!(normalize_agy_tool_name("find_by_name"), "find");

    let init_val = json!({
        "event": "init",
        "conversation_id": "agy-conv-1",
        "init": {
            "model": "gemini-4-neon-high",
            "cwd": "/tmp/repo",
            "permission_mode": "always-proceed"
        }
    });
    assert_eq!(
        summarize_agy_raw_event(&init_val),
        Some((
            "init".to_string(),
            "conversation agy-conv-1 initialized".to_string()
        ))
    );

    // update_steps ACTIVE emits PlanUpdated + ToolStarted
    let steps_active = json!({
        "event": "step_update",
        "step_update": {
            "conversation_id": "agy-conv-1",
            "step_index": 2,
            "state": "ACTIVE",
            "step_type": "tool",
            "tool_name": "update_steps",
            "tool_info": {
                "name": "update_steps",
                "parameters": {
                    "steps": [
                        { "title": "Implement agy adapter", "status": "in_progress" },
                        { "title": "Run cargo test", "status": "pending" }
                    ]
                }
            }
        }
    });
    let evs = parse_agy_stream_events(&pid, "agy-conv-1", &steps_active, &mut state);
    assert_eq!(evs.len(), 2);
    assert!(matches!(
        &evs[0],
        CanonicalThreadEvent::PlanUpdated { items, .. }
            if items == &vec![
                "[in_progress] Implement agy adapter".to_string(),
                "[pending] Run cargo test".to_string()
            ]
    ));
    assert!(matches!(
        &evs[1],
        CanonicalThreadEvent::ToolStarted { tool_name, args_summary, .. }
            if tool_name == "update_steps" && args_summary == "2 step(s)"
    ));

    // Fast edit_file completing directly with DONE still emits ToolStarted then ToolFinished
    let edit_done = json!({
        "event": "step_update",
        "step_update": {
            "conversation_id": "agy-conv-1",
            "step_index": 3,
            "state": "DONE",
            "step_type": "tool",
            "tool_name": "edit_file",
            "tool_info": {
                "name": "edit_file",
                "parameters": { "Path": "crates/anvil-workers/src/lib.rs" },
                "output": "Made 1 replacement"
            }
        }
    });
    let edit_evs = parse_agy_stream_events(&pid, "agy-conv-1", &edit_done, &mut state);
    assert_eq!(edit_evs.len(), 2);
    assert!(matches!(
        &edit_evs[0],
        CanonicalThreadEvent::ToolStarted { tool_name, args_summary, .. }
            if tool_name == "edit" && args_summary == "crates/anvil-workers/src/lib.rs"
    ));
    assert!(matches!(
        &edit_evs[1],
        CanonicalThreadEvent::ToolFinished { tool_name, is_error, result_summary, .. }
            if tool_name == "edit" && !is_error && result_summary == "Made 1 replacement"
    ));

    // Streaming agent_response accumulates ACTIVE delta and flushes on DONE
    let delta_1 = json!({
        "event": "step_update",
        "step_update": {
            "conversation_id": "agy-conv-1",
            "step_index": 4,
            "state": "ACTIVE",
            "step_type": "agent_response",
            "text_delta": "Implemented agy "
        }
    });
    assert!(parse_agy_stream_events(&pid, "agy-conv-1", &delta_1, &mut state).is_empty());

    let delta_2 = json!({
        "event": "step_update",
        "step_update": {
            "conversation_id": "agy-conv-1",
            "step_index": 4,
            "state": "DONE",
            "step_type": "agent_response",
            "text_delta": "adapter cleanly."
        }
    });
    let txt_evs = parse_agy_stream_events(&pid, "agy-conv-1", &delta_2, &mut state);
    assert!(matches!(
        txt_evs.as_slice(),
        [CanonicalThreadEvent::AssistantMessage { text, .. }]
            if text == "Implemented agy adapter cleanly."
    ));

    // Result settles the turn cleanly without duplicating AssistantMessage
    let result_ok = json!({
        "event": "result",
        "result": {
            "conversation_id": "agy-conv-1",
            "status": "SUCCESS",
            "response": "Implemented agy adapter cleanly.",
            "num_turns": 1
        }
    });
    let res_evs = parse_agy_stream_events(&pid, "agy-conv-1", &result_ok, &mut state);
    assert!(matches!(
        res_evs.as_slice(),
        [CanonicalThreadEvent::AgentSettled { aborted: false, last_assistant_text: Some(t), .. }]
            if t == "Implemented agy adapter cleanly."
    ));
}

#[test]
fn discovers_external_agy_sessions_readonly_from_conversation_summaries_db() {
    let tmp = std::env::temp_dir().join(format!("anvil-agy-ext-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("my-repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws_canon = std::fs::canonicalize(&ws).unwrap();
    let ws_uri = format!("file://{}", ws_canon.to_string_lossy());
    assert!(workspace_uris_match(
        &json!([ws_uri]).to_string(),
        &ws.to_string_lossy(),
        &ws_canon.to_string_lossy(),
    ));

    let db_path = tmp.join("conversation_summaries.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT NOT NULL DEFAULT '',
            preview TEXT NOT NULL DEFAULT '',
            step_count INTEGER NOT NULL DEFAULT 0,
            last_modified_time DATETIME NOT NULL,
            workspace_uris TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT '',
            parent_conversation_id TEXT NOT NULL DEFAULT ''
        );",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            "agy-sess-1",
            "Refactor Auth Layer",
            "Switch token verifier to ZITADEL JWKS",
            14i64,
            "2026-12-05 22:08:58.120562432+00:00",
            json!([format!("file://{}/", ws_canon.to_string_lossy())]).to_string(),
            "CASCADE_RUN_STATUS_IDLE",
            "",
        ],
    )
    .unwrap();
    // Subagent child conversation should be skipped
    conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            "agy-child-1",
            "Child Subagent",
            "Helper task",
            3i64,
            "2026-12-05 22:09:58+00:00",
            json!([format!("file://{}", ws_canon.to_string_lossy())]).to_string(),
            "CASCADE_RUN_STATUS_IDLE",
            "agy-sess-1",
        ],
    )
    .unwrap();
    // Unrelated workspace should be ignored
    conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            "agy-other-1",
            "Other Repo",
            "Unrelated",
            5i64,
            "2026-12-05 22:10:00+00:00",
            json!(["file:///tmp/some-other-repo"]).to_string(),
            "CASCADE_RUN_STATUS_IDLE",
            "",
        ],
    )
    .unwrap();
    drop(conn);

    let found = discover_agy_external_sessions(
        &db_path,
        &WorkerId::local(),
        &ws_canon.to_string_lossy(),
        5,
    )
    .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id, "agy-sess-1");
    assert_eq!(found[0].session_ref, "agy-sess-1");
    assert_eq!(found[0].harness_kind, HarnessKind::Agy);
    assert_eq!(found[0].model, "gemini-4-neon-high");
    assert_eq!(found[0].cursor, 14);
    assert_eq!(found[0].summary, "Refactor Auth Layer");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn agy_local_adapter_persistent_stream_json_follow_up_contract_delta_abort_and_resume() {
    let tmp = std::env::temp_dir().join(format!("anvil-agy-e2e-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("repo");
    let contracts = tmp.join("agy-contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let argv_log = tmp.join("argv.log");
    let mock_bin = tmp.join("mock-agy");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys, time

argv_log = {argv_path:?}
with open(argv_log, "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")

# One-shot side consultation: `agy --input-format stream-json --output-format stream-json --mode plan ...`
if "--mode" in sys.argv[1:] and "plan" in sys.argv[1:]:
    turns = list(sys.stdin)
    assert len(turns) == 1 and turns[0].endswith("\n")
    assert json.loads(turns[0]) == {{
        "event": "user",
        "message": {{"content": "--model is a flag\nHow does WorkerRegistry route?"}}
    }}
    print(json.dumps({{
        "event": "result",
        "result": {{
            "conversation_id": "agy-side-1",
            "status": "SUCCESS",
            "response": "WorkerRegistry routes by (WorkerId, HarnessKind).",
            "num_turns": 1
        }}
    }}), flush=True)
    sys.exit(0)

# Persistent stream-json session
conv_id = "agy-mock-conv-42"
if "--conversation" in sys.argv[1:]:
    idx = sys.argv[1:].index("--conversation")
    conv_id = sys.argv[1:][idx + 1]

print(json.dumps({{
    "event": "init",
    "conversation_id": conv_id,
    "init": {{
        "cwd": ".",
        "model": "gemini-4-neon-high",
        "permission_mode": "always-proceed",
        "tools": ["edit_file", "run_command", "update_steps"]
    }}
}}), flush=True)

turn = 0
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    if msg.get("event") != "user":
        print(json.dumps({{
            "event": "result",
            "result": {{"conversation_id": conv_id, "status": "ERROR", "error": "unsupported event"}}
        }}), flush=True)
        sys.exit(2)
    turn += 1
    content = msg.get("message", {{}}).get("content", "")
    if "SLEEP_FOREVER" in content:
        print(json.dumps({{
            "event": "step_update",
            "step_update": {{
                "conversation_id": conv_id,
                "step_index": 1,
                "state": "ACTIVE",
                "step_type": "tool",
                "tool_name": "run_command",
                "tool_info": {{"name": "run_command", "parameters": {{"CommandLine": "sleep 60"}}}}
            }}
        }}), flush=True)
        time.sleep(60)
        sys.exit(0)

    has_initial = "[ANVIL STACK CONTRACT]" in content
    has_delta = "[ANVIL STACK CONTRACT UPDATE]" in content
    if turn == 1:
        print(json.dumps({{
            "event": "step_update",
            "step_update": {{
                "conversation_id": conv_id,
                "step_index": 1,
                "state": "ACTIVE",
                "step_type": "tool",
                "tool_name": "edit_file",
                "tool_info": {{"name": "edit_file", "parameters": {{"Path": "src/main.rs"}}}}
            }}
        }}), flush=True)
        time.sleep(0.25)
        print(json.dumps({{
            "event": "step_update",
            "step_update": {{
                "conversation_id": conv_id,
                "step_index": 1,
                "state": "DONE",
                "step_type": "tool",
                "tool_name": "edit_file",
                "tool_info": {{"name": "edit_file", "parameters": {{"Path": "src/main.rs"}}, "output": "Updated src/main.rs"}}
            }}
        }}), flush=True)

    reply = f"Turn {{turn}} done (initial={{has_initial}}, delta={{has_delta}})."
    print(json.dumps({{
        "event": "step_update",
        "step_update": {{
            "conversation_id": conv_id,
            "step_index": turn * 10,
            "state": "DONE",
            "step_type": "agent_response",
            "text_delta": reply
        }}
    }}), flush=True)
    print(json.dumps({{
        "event": "result",
        "result": {{
            "conversation_id": conv_id,
            "status": "SUCCESS",
            "response": reply,
            "num_turns": turn
        }}
    }}), flush=True)
"#,
        argv_path = argv_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = AgyLocalAdapter::new(contracts).with_agy_binary(&mock_bin);
    let mut rx = adapter.subscribe();
    let pid = ProjectId::new("agy-demo");
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    adapter
        .sync_stack_contract(&pid, "# Active Lease r1\n- wi-1 Wire agy")
        .await
        .unwrap();

    let thread = adapter
        .ensure_managed_thread(&pid, &binding, "gemini-4-neon-high")
        .await
        .unwrap();
    assert_eq!(thread.harness_kind, HarnessKind::Agy);
    assert_eq!(thread.model, "gemini-4-neon-high");

    let status1 = adapter
        .dispatch(&pid, DispatchMode::Prompt, "Wire agy builder")
        .await
        .unwrap();
    assert_eq!(status1, "started");

    let mut saw_edit_start = false;
    let mut saw_edit_done = false;
    let mut saw_queue_updated = false;
    let mut turn1_text: Option<String> = None;
    let mut settled_text: Option<String> = None;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            Ok(Ok(CanonicalThreadEvent::ToolStarted { tool_name, .. })) if tool_name == "edit" => {
                saw_edit_start = true;
                adapter
                    .sync_stack_contract(&pid, "# Active Lease r2\n- wi-2 Add tests")
                    .await
                    .unwrap();
                let status2 = adapter
                    .dispatch(&pid, DispatchMode::FollowUp, "Add integration tests")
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
            Ok(Ok(CanonicalThreadEvent::AssistantMessage { text, .. })) => {
                if turn1_text.is_none() {
                    turn1_text = Some(text);
                }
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
            _ => {}
        }
    }

    assert!(saw_edit_start, "expected ToolStarted(edit)");
    assert!(saw_edit_done, "expected ToolFinished(edit)");
    assert!(saw_queue_updated, "expected QueueUpdated(1)");
    assert_eq!(
        turn1_text.as_deref(),
        Some("Turn 1 done (initial=True, delta=False)."),
        "turn 1 should attach initial stack contract"
    );
    assert_eq!(
        settled_text.as_deref(),
        Some("Turn 2 done (initial=False, delta=True)."),
        "follow-up should auto-drain with contract delta before AgentSettled"
    );

    let snap = adapter.thread_snapshot(&pid).await.unwrap().unwrap();
    assert_eq!(snap.thread_id, "agy-mock-conv-42");
    assert_eq!(snap.model, "gemini-4-neon-high");
    assert_eq!(snap.harness_kind, HarnessKind::Agy);

    // Side-thread read-only consultation works without disturbing managed session.
    let side_answer = adapter
        .consult_side_thread(
            &binding,
            "neon-low",
            "--model is a flag\nHow does WorkerRegistry route?",
        )
        .await
        .unwrap();
    assert_eq!(
        side_answer,
        "WorkerRegistry routes by (WorkerId, HarnessKind)."
    );

    // Abort kills the running process and preserves conversation_id so next ensure_managed_thread resumes via --conversation.
    adapter
        .dispatch(&pid, DispatchMode::Prompt, "SLEEP_FOREVER")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    adapter.abort(&pid).await.unwrap();

    let resumed = adapter
        .ensure_managed_thread(&pid, &binding, "gemini-4-neon-high")
        .await
        .unwrap();
    assert_eq!(resumed.thread_id, "agy-mock-conv-42");

    // Dispatch one turn on the resumed session to confirm end-to-end resume & argv logging.
    adapter
        .dispatch(&pid, DispatchMode::Prompt, "Confirm resumed session")
        .await
        .unwrap();
    let mut saw_resumed_settle = false;
    let resume_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < resume_deadline {
        if let Ok(Ok(CanonicalThreadEvent::AgentSettled {
            aborted: false,
            thread_id,
            ..
        })) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
            && thread_id == "agy-mock-conv-42"
        {
            saw_resumed_settle = true;
            break;
        }
    }
    assert!(saw_resumed_settle, "expected resumed session to settle");

    // Verify exact CLI arguments across spawn 1, side consult, and resume spawn 2.
    let argv_raw = std::fs::read_to_string(&argv_log).unwrap();
    let argv_lines: Vec<Vec<String>> = argv_raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(argv_lines.len(), 3);
    assert!(!argv_lines[0].contains(&"-p".to_string()));
    assert!(argv_lines[0].contains(&"--input-format".to_string()));
    assert!(argv_lines[0].contains(&"stream-json".to_string()));
    assert!(argv_lines[0].contains(&"gemini-4-neon-high".to_string()));
    assert!(argv_lines[0].contains(&"--dangerously-skip-permissions".to_string()));
    assert!(argv_lines[0].contains(&"--disable-slash-commands".to_string()));

    assert_eq!(
        format!("agy {}", argv_lines[1].join(" ")),
        format!(
            "{} --model gemini-4-neon-low --effort low",
            adapter.capabilities().side_thread_strategy
        )
    );
    assert!(!argv_lines[1].iter().any(|arg| matches!(arg.as_str(), "-p" | "--print")));

    assert!(argv_lines[2].contains(&"--conversation".to_string()));
    assert!(argv_lines[2].contains(&"agy-mock-conv-42".to_string()));

    adapter.shutdown_project(&pid).await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn worker_registry_defaults_include_agy_gemini_4_neon_high() {
    let tmp = std::env::temp_dir().join(format!("anvil-agy-reg-{}", uuid::Uuid::new_v4()));
    let reg = WorkerRegistry::with_local_defaults(tmp.clone()).await;

    let caps = reg.list_capabilities(&WorkerId::local()).await;
    let agy = caps
        .iter()
        .find(|c| c.harness_kind == HarnessKind::Agy)
        .expect("agy adapter must be registered in local defaults");
    assert_eq!(agy.default_model, "gemini-4-neon-high");
    assert_eq!(agy.transport, "agy-stream-json");
    assert_eq!(agy.contract_injection, "turn_prefix_contract_delta");
    assert!(!agy.native_follow_up_queue);
    assert!(!agy.supports_mid_turn_steer);
    assert!(agy.native_plan_stream);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
#[ignore = "exercises the real locally installed `agy` CLI binary and live model API"]
async fn live_agy_cli_smoke_test_side_consult_and_stream_json() {
    let tmp = std::env::temp_dir().join(format!("anvil-agy-live-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("repo");
    let contracts = tmp.join("agy-contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let adapter = AgyLocalAdapter::new(contracts);
    assert!(
        adapter.agy_binary().is_file(),
        "expected resolve_cli_binary to find agy at {:?}",
        adapter.agy_binary()
    );

    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());
    let side = adapter
        .consult_side_thread(
            &binding,
            "gemini-4-neon-low",
            "Reply with only the single token AGY_SIDE_OK",
        )
        .await
        .expect("live agy side consultation should succeed");
    assert!(
        side.contains("AGY_SIDE_OK"),
        "unexpected side consult response: {side:?}"
    );

    let mut rx = adapter.subscribe();
    let pid = ProjectId::new("live-agy-smoke");
    adapter
        .ensure_managed_thread(&pid, &binding, "gemini-4-neon-low")
        .await
        .expect("live agy managed thread should spawn");
    adapter
        .dispatch(
            &pid,
            DispatchMode::Prompt,
            "Reply with only the single token AGY_STREAM_OK",
        )
        .await
        .expect("live agy stream dispatch should succeed");

    let mut settled_reply: Option<String> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(CanonicalThreadEvent::AgentSettled {
            aborted,
            last_assistant_text,
            ..
        })) = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await
        {
            assert!(!aborted);
            settled_reply = last_assistant_text;
            break;
        }
    }
    let reply = settled_reply.expect("live agy stream turn should settle");
    assert!(
        reply.contains("AGY_STREAM_OK"),
        "unexpected stream reply: {reply:?}"
    );

    let snap = adapter.thread_snapshot(&pid).await.unwrap().unwrap();
    assert!(
        !snap.thread_id.starts_with("agy-"),
        "expected real UUID conversation_id from live agy, got {}",
        snap.thread_id
    );

    adapter.shutdown_project(&pid).await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn normalizes_antigravity_3p_claude_and_gemini_effort_slugs() {
    assert_eq!(
        anvil_workers::normalize_agy_model_and_effort("claude-sonnet-5-5:low"),
        ("claude-sonnet-5-5-low".to_string(), Some("low".to_string()))
    );
    assert_eq!(
        anvil_workers::normalize_agy_model_and_effort("claude-sonnet-5-5"),
        ("claude-sonnet-5-5-high".to_string(), Some("high".to_string()))
    );
    assert_eq!(
        anvil_workers::normalize_agy_model_and_effort("claude-opus-5-5:medium"),
        ("claude-opus-5-5-medium".to_string(), Some("medium".to_string()))
    );
    assert_eq!(
        anvil_workers::normalize_agy_model_and_effort("gemini-4-hydrogen:low"),
        ("gemini-4-hydrogen-low".to_string(), Some("low".to_string()))
    );
}

#[cfg(unix)]
#[tokio::test]
async fn agy_side_consult_avoids_grandchild_stderr_deadlock_and_specialist_surfaces_result_error() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!("anvil-agy-audit-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("ws");
    let contracts = tmp.join("contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();
    let grandchild_pid_file = tmp.join("grandchild.pid");

    // Mock `agy` script that:
    // - On side consult (`--disable-slash-commands` without `--sandbox`): spawns a long-lived
    //   grandchild inheriting stderr, prints stderr, and exits non-zero without emitting a result
    //   frame. Previously this deadlocked forever on `stderr_task.await`!
    // - On specialist mode (`--mode plan --sandbox`): streams partial agent_response text and THEN
    //   emits `result.status == "ERROR"`. Previously this was masked as `Ok(partial_text)`!
    let mock_bin = tmp.join("mock-agy.sh");
    let script = format!(
        r#"#!/bin/sh
if ! echo "$*" | grep -q -- "--sandbox"; then
  read -r _line
  sleep 30 &
  echo $! > "{pid_file}"
  echo "simulated side consult crash" >&2
  exit 2
fi
read -r _line
echo '{{"event":"step_update","step_update":{{"step_type":"agent_response","text_delta":"partial streamed output"}}}}'
echo '{{"event":"result","result":{{"status":"ERROR","error":"provider quota exhausted"}}}}'
exit 0
"#,
        pid_file = grandchild_pid_file.display()
    );
    std::fs::write(&mock_bin, script).unwrap();
    let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_bin, perms).unwrap();

    let adapter = AgyLocalAdapter::new(contracts).with_agy_binary(mock_bin);
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // 1. Side consultation must finish promptly (no deadlock) with an error and kill the grandchild.
    let side_res = tokio::time::timeout(
        Duration::from_secs(5),
        adapter.consult_side_thread(&binding, "gemini-4-neon-high", "check status"),
    )
    .await
    .expect("consult_side_thread must not deadlock when grandchild holds stderr open");
    assert!(
        side_res.is_err(),
        "non-zero side consult must return Err, got: {side_res:?}"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    if let Ok(raw) = std::fs::read_to_string(&grandchild_pid_file)
        && let Ok(gpid) = raw.trim().parse::<u32>()
    {
        let alive = std::process::Command::new("kill")
            .args(["-0", &gpid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(!alive, "grandchild pid {gpid} must be terminated with pgid");
    }

    // 2. Ephemeral specialist with `result.status == "ERROR"` after streamed text must return Err.
    let spec = anvil_workers::EphemeralHarnessRunSpec {
        model: "gemini-4-neon-high".into(),
        prompt: "inspect repo".into(),
        allow_web_research: false,
        allow_browseros: false,
        allow_shell: false,
        timeout_secs: 30,
    };
    let spec_res = adapter.run_ephemeral_specialist(&binding, &spec).await;
    match spec_res {
        Err(err) => assert!(
            err.to_string().contains("provider quota exhausted"),
            "unexpected error: {err}"
        ),
        Ok(out) => panic!("expected Err for result.status=ERROR, got Ok({out:?})"),
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[tokio::test]
async fn agy_managed_shutdown_kills_grandchild_process_group() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!("anvil-agy-pgid-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("ws");
    let contracts = tmp.join("contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();
    let grandchild_pid_file = tmp.join("managed-grandchild.pid");

    let mock_bin = tmp.join("mock-agy-managed.sh");
    let script = format!(
        r#"#!/bin/sh
sleep 30 &
echo $! > "{pid_file}"
while read -r _line; do
  sleep 1
done
"#,
        pid_file = grandchild_pid_file.display()
    );
    std::fs::write(&mock_bin, script).unwrap();
    let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_bin, perms).unwrap();

    let adapter = AgyLocalAdapter::new(contracts).with_agy_binary(mock_bin);
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());
    let pid = ProjectId::new("agy-pgid-cleanup");
    adapter
        .ensure_managed_thread(&pid, &binding, "gemini-4-neon-high")
        .await
        .unwrap();

    // Wait for mock script to write the grandchild PID.
    let mut gpid = None;
    for _ in 0..40 {
        if let Ok(raw) = std::fs::read_to_string(&grandchild_pid_file)
            && let Ok(parsed) = raw.trim().parse::<u32>()
        {
            gpid = Some(parsed);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let gpid = gpid.expect("mock managed agy should record grandchild pid");

    adapter.shutdown_project(&pid).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let alive = std::process::Command::new("kill")
        .args(["-0", &gpid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    assert!(
        !alive,
        "shutdown_project must kill managed agy grandchild pid {gpid} via process group"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[tokio::test]
async fn agy_ephemeral_specialist_hardening_c1_h2_h4_h5_m1_m2_l1() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!(
        "anvil-agy-wi41-{}",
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

    let mock_bin = tmp.join("mock-agy-wi41");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time

argv = sys.argv[1:]
capture_log = {capture_log:?}
setsid_pid_file = {setsid_pid_file:?}
inherited_pid_file = {inherited_pid_file:?}

# Check argv first so stall mode does NOT read stdin (>64 KiB pipe deadlock test).
if any("stall-model" in a for a in argv):
    time.sleep(30)
    sys.exit(0)

raw_line = sys.stdin.readline()
msg = json.loads(raw_line)
prompt = msg.get("message", {{}}).get("content", "")
with open(capture_log, "a", encoding="utf-8") as f:
    f.write(json.dumps({{"argv": argv, "prompt_len": len(prompt), "has_dev_server_hint": "temporary local dev server" in prompt}}) + "\n")

if "MODE=multichunk_pretool_utf8" in prompt:
    # Pre-tool narration, then tool step (must clear pre-tool narration!), then invalid UTF-8,
    # then multi-chunk text_delta without response in result frame -> must reassemble cleanly.
    print(json.dumps({{"event":"step_update","step_update":{{"step_type":"agent_response","text_delta":"STALE PRE-TOOL NARRATION"}}}}), flush=True)
    print(json.dumps({{"event":"step_update","step_update":{{"step_type":"tool","tool_name":"read_file","state":"DONE"}}}}), flush=True)
    sys.stdout.buffer.write(b"\xff\xfe non-utf8 diagnostic noise\n")
    sys.stdout.buffer.flush()
    print(json.dumps({{"event":"step_update","step_update":{{"step_type":"agent_response","text_delta":"Hello"}}}}), flush=True)
    print(json.dumps({{"event":"step_update","step_update":{{"step_type":"agent_response","text_delta":" world"}}}}), flush=True)
    print(json.dumps({{"event":"step_update","step_update":{{"step_type":"agent_response","text_delta":"!"}}}}), flush=True)
    print(json.dumps({{"event":"result","result":{{"status":"SUCCESS","usage":{{"input_tokens":40,"output_tokens":12,"cache_read_tokens":10}}}}}}), flush=True)
elif "MODE=scorecard" in prompt:
    head = '### Summary Scorecard\n' + "PASS — verified\n" * 5000
    for step in [dict(step_type="agent_response", text_delta="Starting"),
                 dict(step_type="tool"), dict(step_type="agent_response", text_delta=head),
                 dict(step_type="usage"), dict(step_type="agent_response", text_delta="FINAL VERDICT")]:
        print(json.dumps(dict(event="step_update", step_update=step)))
    response = "Starting" if "stale" in prompt else head
    print(json.dumps(dict(event="result", result=dict(status="SUCCESS", response=response))), end="")
elif "MODE=snapshot" in prompt:
    print(json.dumps(dict(event="step_update", step_update=dict(step_type="agent_response", text_delta="final"))))
    print(json.dumps(dict(event="assistant", message=dict(content="final answer"))))
    print(json.dumps(dict(event="result", result=dict(status="SUCCESS", response="final"))))
elif "MODE=timeout" in prompt:
    if "partial" in prompt:
        print(json.dumps(dict(event="assistant", text="scorecard" * 900 + "MID-JSON")))
        print(json.dumps(dict(event="result", result=dict(status="SUCCESS", response="stale"))), flush=True)
        time.sleep(0.25)
        print("[agy] print timeout after 11m25s with turn in progress; returning partial output", file=sys.stderr)
    print("AGY_ERROR: " + json.dumps(dict(short_error="print timeout", detail="z" * 45000 + "END")), file=sys.stderr)
    sys.exit(0 if "partial" in prompt else 9)
elif "MODE=huge_stderr" in prompt:
    sys.stderr.write("x" * 2000000)
    sys.exit(7)
elif "MODE=exit_failure" in prompt:
    print(json.dumps(dict(event="result", result=dict(status="SUCCESS", response="apparent pass"))))
    sys.stderr.write("start\n" + "x" * 50000 + "stderr tail")
    sys.exit(7)
elif "MODE=large_leading_dash" in prompt:
    print(json.dumps({{"event":"result","result":{{"status":"SUCCESS","response":f"len={{len(prompt)}}"}}}}), flush=True)
elif "MODE=setsid_grandchild" in prompt:
    p = subprocess.Popen(["sleep", "120"], start_new_session=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    with open(setsid_pid_file, "w", encoding="utf-8") as f:
        f.write(str(p.pid))
    print(json.dumps({{"event":"result","result":{{"status":"SUCCESS","response":"setsid_ok"}}}}), flush=True)
    time.sleep(10)
elif "MODE=inherited_early_exit" in prompt:
    p = subprocess.Popen(["sleep", "120"])
    with open(inherited_pid_file, "w", encoding="utf-8") as f:
        f.write(str(p.pid))
    sys.stderr.write("agy child crashed early\n")
    sys.stderr.flush()
    os._exit(2)
elif "MODE=result_error_quota" in prompt:
    print(json.dumps({{"event":"result","result":{{"status":"ERROR","error":"HTTP 429 Too Many Requests: quota exceeded"}}}}), flush=True)
"#,
        capture_log = capture_log.to_string_lossy(),
        setsid_pid_file = setsid_pid_file.to_string_lossy(),
        inherited_pid_file = inherited_pid_file.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = AgyLocalAdapter::new(contracts)
        .with_agy_binary(&mock_bin)
        .with_ephemeral_min_timeout_secs(1);
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // 1. C1 + H5 + M1 + L1: Read-only run with timeout_secs=30 and explicit effort override
    //    `gemini-4-neon-high:low` -> `--mode plan --sandbox`, NO `--dangerously-skip-permissions`,
    //    inner `--print-timeout 24s` (< 30s grace headroom), no dev-server prompt, clean
    //    multi-chunk text_delta reassembly with pre-tool clearing + non-UTF-8 resilience, and
    //    no double effort suffix on resolved_model!
    let out = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gemini-4-neon-high:low".into(),
                prompt: "MODE=multichunk_pretool_utf8".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 30,
            },
        )
        .await
        .expect("multi-chunk + non-UTF-8 + pre-tool clearing must succeed");
    assert_eq!(out.final_text, "Hello world!");
    assert_eq!(
        out.resolved_model.as_deref(),
        Some("gemini-4-neon-low"),
        "M1: resolved_model must remap explicit effort without double-suffixing"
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
    assert_eq!(flag_val("--mode"), "plan", "C1: read-only agy must use --mode plan: {argv:?}");
    assert!(argv.contains(&"--sandbox"), "C1: read-only agy must use --sandbox: {argv:?}");
    assert!(
        !argv.contains(&"--dangerously-skip-permissions"),
        "C1: read-only agy must NOT pass --dangerously-skip-permissions: {argv:?}"
    );
    assert_eq!(flag_val("--model"), "gemini-4-neon-low");
    assert_eq!(flag_val("--effort"), "low");
    assert_eq!(
        flag_val("--print-timeout"),
        "24s",
        "L1: timeout_secs=30 must keep inner-timeout grace headroom"
    );
    assert_eq!(
        cap_lines[0]["has_dev_server_hint"],
        serde_json::json!(false),
        "L1: pure read-only specialist must omit dev-server cleanup guidance"
    );

    // 2. H2 + L1: >128 KiB prompt with leading `-` and allow_browseros=true includes dev-server hint.
    let big_prompt = format!("--model bogus MODE=large_leading_dash\n{}", "A".repeat(160 * 1024));
    let big_out = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gemini-4-neon-high".into(),
                prompt: big_prompt.clone(),
                allow_web_research: false,
                allow_browseros: true,
                allow_shell: false,
                timeout_secs: 30,
            },
        )
        .await
        .expect("large agy prompt must succeed over stdin");
    assert!(big_out.final_text.starts_with("len="));
    assert_eq!(
        big_out.resolved_model.as_deref(),
        Some("gemini-4-neon-high"),
        "M1: gemini-4-neon-high must not double-suffix as gemini-4-neon-high:high"
    );
    let cap_lines: Vec<serde_json::Value> = std::fs::read_to_string(&capture_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(cap_lines[1]["has_dev_server_hint"], serde_json::json!(true));

    let run = |mode: &str| anvil_workers::EphemeralHarnessRunSpec {
        model: "gemini-4-neon-high".into(),
        prompt: mode.to_owned(),
        allow_browseros: true,
        allow_shell: false,
        allow_web_research: false,
        timeout_secs: 30,
    };
    for mode in ["MODE=scorecard prefix", "MODE=scorecard stale"] {
        let output = adapter
            .run_ephemeral_specialist(&binding, &run(mode))
            .await
            .unwrap();
        assert_eq!(
            output.final_text,
            format!(
                "### Summary Scorecard\n{}FINAL VERDICT",
                "PASS — verified\n".repeat(5000)
            )
        );
    }
    let snapshot = adapter
        .run_ephemeral_specialist(&binding, &run("MODE=snapshot"))
        .await
        .unwrap();
    assert_eq!(snapshot.final_text, "final answer");
    let error = adapter
        .run_ephemeral_specialist(&binding, &run("MODE=exit_failure"))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("exit status: 7") && error.contains("stderr tail"));
    assert!(error.contains("apparent pass"));
    assert!(error.contains(&"x".repeat(50000)));
    let noisy = adapter
        .run_ephemeral_specialist(&binding, &run("MODE=huge_stderr"))
        .await
        .unwrap_err()
        .to_string();
    assert!(noisy.contains("[stderr truncated]"));
    assert!(noisy.len() < 1_100_000);
    for (mode, code) in [("MODE=timeout partial", 0), ("MODE=timeout empty", 9)] {
        let err = adapter
            .run_ephemeral_specialist(&binding, &run(mode))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("timed out (agy print timeout"));
        assert!(err.contains(&format!("exit status: {code}")));
        assert!(err.contains("elapsed=") && !err.contains("empty final result"));
        let json = err
            .split_once("AGY_ERROR: ")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(parsed["detail"], format!("{}END", "z".repeat(45000)));
        if code == 0 {
            assert!(err.contains("returning partial output"));
            assert!(err.contains(&format!("{}MID-JSON", "scorecard".repeat(900))));
        }
    }

    // 3. H2: >128 KiB stdin + stalled child times out promptly at 2s (no pre-timeout stdin deadlock).
    let stall_start = std::time::Instant::now();
    let stall_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "stall-model".into(),
                prompt: "B".repeat(160 * 1024),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 2,
            },
        )
        .await
        .expect_err("stalled agy child with >128 KiB stdin must time out");
    assert!(stall_err.to_string().contains("timed out"));
    assert!(stall_start.elapsed() < Duration::from_secs(8));

    // 4. H4: `setsid()` grandchild reaped on completion.
    let setsid_out = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gemini-4-neon-high".into(),
                prompt: "MODE=setsid_grandchild".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("setsid run ok");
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
        "H4: setsid() grandchild pid {setsid_pid} survived Agy ephemeral completion"
    );

    // 5. H4: Inherited-FD early exit finishes promptly without waiting for timeout.
    let early_start = std::time::Instant::now();
    let early_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gemini-4-neon-high".into(),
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
    assert!(early_err.to_string().contains("agy child crashed early"));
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

    // 6. M2: `result.status == "ERROR"` records quota signal for `google-ai-ultra`.
    let prev_env = std::env::var_os("ANVIL_PROVIDER_EXHAUSTION_FILE");
    unsafe {
        std::env::set_var("ANVIL_PROVIDER_EXHAUSTION_FILE", &exhaustion_file);
    }
    let q_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gemini-4-neon-high".into(),
                prompt: "MODE=result_error_quota".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect_err("result.status=ERROR must return Err");
    assert!(q_err.to_string().contains("quota exceeded"));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let rec = anvil_cli_runtime::get_provider_quota_exhausted_at(
        Some(&exhaustion_file),
        "google-ai-ultra",
        now,
    );
    match prev_env {
        Some(v) => unsafe { std::env::set_var("ANVIL_PROVIDER_EXHAUSTION_FILE", v) },
        None => unsafe { std::env::remove_var("ANVIL_PROVIDER_EXHAUSTION_FILE") },
    }
    assert!(
        rec.is_some(),
        "M2: result.status=ERROR must latch `google-ai-ultra` quota signal"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[path = "support/consult.rs"]
mod consult;

#[tokio::test]
async fn agy_reject_partial_answers() {
    consult::reject_partial_answers(
        |dir, bin| Box::new(AgyLocalAdapter::new(dir.join("sessions")).with_agy_binary(bin)),
        "gemini-4-neon-high",
        json!({"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"edited"}}),
        json!({"event":"result","result":{"status":"SUCCESS","response":"done"}}),
    ).await;
}

#[path = "support/persistent.rs"]
mod persistent;

#[tokio::test]
async fn agy_error_stops_queue() {
    persistent::error_stops_queue(
        |dir, bin| Box::new(AgyLocalAdapter::new(dir.join("sessions")).with_agy_binary(bin)),
        "gemini-4-neon-high",
        json!({"event":"step_update","step_update":{"step_type":"agent_response","state":"DONE","text_delta":"edited"}}),
        json!({"event":"result","result":{"status":"ERROR","error":"failed"}}),
    ).await;
}

#[path = "support/queue.rs"]
mod queue;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_follow_up_racing_settlement_drains_once() {
    queue::race_settlement(
        |dir, bin| Box::new(AgyLocalAdapter::new(dir.join("sessions")).with_agy_binary(bin)),
        "gemini-4-neon-high",
        json!({"event":"result","result":{"status":"SUCCESS","response":"done"}}),
    )
    .await;
}

#[tokio::test]
async fn agy_failed_write_has_no_start() {
    persistent::failed_write_has_no_start(
        |dir, bin| Box::new(AgyLocalAdapter::new(dir.join("sessions")).with_agy_binary(bin)),
        "gemini-4-neon-high",
    )
    .await;
}

#[test]
fn agy_error_status_or_error_text_alone_is_terminal() {
    let mut state = AgyStreamParserState::default();
    for result in [
        json!({"status": "ERROR", "response": "partial"}),
        json!({"status": "SUCCESS", "error": "failed", "response": "partial"}),
    ] {
        let events = parse_agy_stream_events(
            &ProjectId::new("failed"),
            "agy",
            &json!({"event": "result", "result": result}),
            &mut state,
        );
        assert!(matches!(events.as_slice(), [CanonicalThreadEvent::Error { .. }]));
    }
}
