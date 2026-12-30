use anvil_projects::{HarnessKind, ProjectId, WorkerId, WorkspaceBinding};
use anvil_workers::{
    CanonicalThreadEvent, CodexLocalAdapter, WorkerHarnessAdapter, WorkerRegistry,
    discover_codex_external_sessions, normalize_codex_model, parse_codex_exec_last_agent_message,
    parse_codex_notification, summarize_codex_raw_event,
};
use serde_json::json;

#[test]
fn codex_model_normalization_strips_provider_prefix() {
    assert_eq!(normalize_codex_model("openai-codex/gpt-6.2-sol"), "gpt-6.2-sol");
    assert_eq!(normalize_codex_model("gpt-6.2-sol"), "gpt-6.2-sol");
    assert_eq!(normalize_codex_model("   "), "gpt-6.3-astra");
}

#[test]
fn parse_codex_notifications_normalize_tools_plans_messages_and_turn_completion() {
    let pid = ProjectId::new("slime-codex");
    let tid = "01a23d84-test";

    let ev_start = parse_codex_notification(
        &pid,
        tid,
        &json!({
            "method": "item/started",
            "params": {
                "threadId": tid,
                "turnId": "turn-1",
                "item": {
                    "type": "commandExecution",
                    "id": "cmd_1",
                    "command": "cargo test --workspace",
                    "status": "inProgress"
                }
            }
        }),
    )
    .expect("command start parsed");
    assert!(matches!(
        ev_start,
        CanonicalThreadEvent::ToolStarted { ref tool_name, ref args_summary, .. }
            if tool_name == "bash" && args_summary.contains("cargo test")
    ));

    let ev_end = parse_codex_notification(
        &pid,
        tid,
        &json!({
            "method": "item/completed",
            "params": {
                "threadId": tid,
                "turnId": "turn-1",
                "item": {
                    "type": "commandExecution",
                    "id": "cmd_1",
                    "command": "cargo test --workspace",
                    "exitCode": 0,
                    "status": "completed",
                    "aggregatedOutput": "test result: ok. 56 passed"
                }
            }
        }),
    )
    .expect("command end parsed");
    assert!(matches!(
        ev_end,
        CanonicalThreadEvent::ToolFinished { is_error: false, ref result_summary, .. }
            if result_summary.contains("56 passed")
    ));

    let ev_file = parse_codex_notification(
        &pid,
        tid,
        &json!({
            "method": "item/completed",
            "params": {
                "item": {
                    "type": "fileChange",
                    "id": "fc_1",
                    "status": "completed",
                    "changes": [{"path": "index.html", "kind": "add"}]
                }
            }
        }),
    )
    .expect("fileChange parsed");
    assert!(matches!(
        ev_file,
        CanonicalThreadEvent::ToolFinished { ref tool_name, is_error: false, ref result_summary, .. }
            if tool_name == "file_change" && result_summary.contains("index.html")
    ));

    let ev_plan = parse_codex_notification(
        &pid,
        tid,
        &json!({
            "method": "turn/plan/updated",
            "params": {
                "threadId": tid,
                "turnId": "turn-1",
                "plan": [
                    {"step": "Scaffold index.html", "status": "completed"},
                    {"step": "Verify git diff", "status": "inProgress"}
                ]
            }
        }),
    )
    .expect("plan updated parsed");
    assert!(matches!(
        ev_plan,
        CanonicalThreadEvent::PlanUpdated { ref items, .. }
            if items.len() == 2 && items[0].contains("Scaffold index.html")
    ));

    let ev_msg = parse_codex_notification(
        &pid,
        tid,
        &json!({
            "method": "item/completed",
            "params": {
                "item": {
                    "type": "agentMessage",
                    "id": "msg_1",
                    "text": "Created index.html with Slime Lab heading."
                }
            }
        }),
    )
    .expect("agentMessage parsed");
    assert!(matches!(
        ev_msg,
        CanonicalThreadEvent::AssistantMessage { ref text, .. }
            if text.contains("Created index.html")
    ));

    let ev_done = parse_codex_notification(
        &pid,
        tid,
        &json!({
            "method": "turn/completed",
            "params": {
                "threadId": tid,
                "turn": {"id": "turn-1", "status": "completed"}
            }
        }),
    )
    .expect("turn completed parsed");
    assert!(matches!(
        ev_done,
        CanonicalThreadEvent::AgentSettled { aborted: false, .. }
    ));

    let ev_aborted = parse_codex_notification(
        &pid,
        tid,
        &json!({
            "method": "turn/completed",
            "params": {
                "threadId": tid,
                "turn": {"id": "turn-1", "status": "interrupted"}
            }
        }),
    )
    .expect("turn interrupted parsed");
    assert!(matches!(
        ev_aborted,
        CanonicalThreadEvent::AgentSettled { aborted: true, .. }
    ));
}

#[test]
fn codex_raw_summarizer_skips_streaming_deltas_and_preserves_substantive_records() {
    assert!(summarize_codex_raw_event(&json!({"method": "item/agentMessage/delta", "params": {}})).is_none());
    assert!(summarize_codex_raw_event(&json!({"method": "item/commandExecution/outputDelta", "params": {}})).is_none());
    assert!(summarize_codex_raw_event(&json!({"method": "item/reasoning/textDelta", "params": {}})).is_none());
    assert!(summarize_codex_raw_event(&json!({"id": 1, "result": {}})).is_none());

    let (ev_t, summary) = summarize_codex_raw_event(&json!({
        "id": 2,
        "error": {"code": -32000, "message": "turn mismatch"}
    }))
    .expect("rpc error captured");
    assert_eq!(ev_t, "rpc_error");
    assert!(summary.contains("turn mismatch"));

    let (ev_t, summary) = summarize_codex_raw_event(&json!({
        "method": "item/completed",
        "params": {
            "item": {
                "type": "agentMessage",
                "text": "Index page ready."
            }
        }
    }))
    .expect("agent message captured");
    assert_eq!(ev_t, "item/completed");
    assert!(summary.contains("Index page ready."));

    let exec_out = [
        json!({"type": "thread.started", "thread_id": "t1"}).to_string(),
        json!({"type": "item.completed", "item": {"id": "i1", "type": "agent_message", "text": "Checking files."}}).to_string(),
        json!({"type": "item.completed", "item": {"id": "i2", "type": "agent_message", "text": "README.md"}}).to_string(),
    ]
    .join("\n");
    assert_eq!(
        parse_codex_exec_last_agent_message(&exec_out).as_deref(),
        Some("README.md")
    );
}

#[test]
fn discovers_external_codex_rollout_sessions_read_only() {
    let tmp = std::env::temp_dir().join(format!("anvil-codex-ext-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("demo-repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws_canon = std::fs::canonicalize(&ws).unwrap();
    let sessions_dir = tmp.join("sessions/2026/12/03");
    std::fs::create_dir_all(&sessions_dir).unwrap();

    let rollout = sessions_dir.join("rollout-2026-12-03-abc.jsonl");
    let lines = [
        json!({"timestamp":"2026-12-03T12:00:00Z","type":"session_meta","payload":{"id":"codex-ext-1","cwd":ws_canon.to_string_lossy(),"model":"gpt-6.2-sol"}}),
        json!({"timestamp":"2026-12-03T12:00:02Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Check tests"}]}}),
        json!({"timestamp":"2026-12-03T12:00:05Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"All Codex tests pass."}]}}),
    ];
    std::fs::write(
        &rollout,
        lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n"),
    )
    .unwrap();

    let found = discover_codex_external_sessions(
        &tmp.join("sessions"),
        &WorkerId::local(),
        &ws_canon.to_string_lossy(),
        5,
    )
    .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_id, "codex-ext-1");
    assert_eq!(found[0].harness_kind, HarnessKind::Codex);
    assert!(found[0].summary.contains("All Codex tests pass."));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn worker_registry_defaults_register_both_pi_and_codex_with_distinct_capabilities() {
    let tmp = std::env::temp_dir().join(format!("anvil-multi-harness-{}", uuid::Uuid::new_v4()));
    let reg = WorkerRegistry::with_local_defaults(tmp.clone()).await;

    let caps = reg.list_capabilities(&WorkerId::local()).await;
    assert_eq!(caps.len(), 5);
    let agy_cap = caps.iter().find(|c| c.harness_kind == HarnessKind::Agy).unwrap();
    let claude_cap = caps.iter().find(|c| c.harness_kind == HarnessKind::Claude).unwrap();
    let codex_cap = caps.iter().find(|c| c.harness_kind == HarnessKind::Codex).unwrap();
    let master_cap = caps.iter().find(|c| c.harness_kind == HarnessKind::Master).unwrap();
    let pi_cap = caps.iter().find(|c| c.harness_kind == HarnessKind::Pi).unwrap();
    assert_eq!(master_cap.transport, "master-paired-uds-bridge");
    assert_eq!(
        master_cap.default_model,
        "agy:gemini-4-neon-high -> codex:gpt-6.3-astra"
    );

    assert_eq!(agy_cap.transport, "agy-stream-json");
    assert_eq!(agy_cap.default_model, "gemini-4-neon-high");
    assert!(!agy_cap.native_follow_up_queue);
    assert!(agy_cap.native_plan_stream);

    assert_eq!(claude_cap.transport, "claude-stream-json");
    assert_eq!(claude_cap.default_model, "claude-opus-5-6");
    assert!(!claude_cap.native_follow_up_queue);
    assert!(claude_cap.native_plan_stream);

    assert_eq!(codex_cap.transport, "codex-app-server-jsonrpc2");
    assert!(!codex_cap.native_follow_up_queue);
    assert!(codex_cap.native_plan_stream);
    assert_eq!(codex_cap.persist_external_sessions, Some(true));

    assert_eq!(pi_cap.transport, "pi-rpc-jsonl");
    assert_eq!(pi_cap.default_model, "google-ai-ultra/gemini-4-neon");
    assert!(pi_cap.native_follow_up_queue);

    // Syncing stack contract persists stack-contract.md cleanly before thread spawn.
    let pid = ProjectId::new("multi-demo");
    let codex_adapter = CodexLocalAdapter::new(tmp.join("codex-sessions"));
    codex_adapter
        .sync_stack_contract(&pid, "# Active Brokered Lease\n- wi-1")
        .await
        .unwrap();
    assert!(tmp.join("codex-sessions/multi-demo/stack-contract.md").is_file());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn codex_persist_external_sessions_defaults_on_and_toggles_ephemeral_flag() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!("anvil-codex-eph-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("repo");
    let contracts = tmp.join("codex-contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let params_log = tmp.join("thread_start_params.jsonl");
    let mock_bin = tmp.join("mock-codex");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

params_log = {log_path:?}
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"userAgent": "mock"}}}}), flush=True)
    elif method == "thread/start":
        params = msg.get("params", {{}})
        with open(params_log, "a") as f:
            f.write(json.dumps(params) + "\n")
        print(json.dumps({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{"thread": {{"id": "codex-thread-1", "path": ""}}, "model": "gpt-6.2-sol"}}
        }}), flush=True)
"#,
        log_path = params_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = CodexLocalAdapter::new(contracts).with_codex_binary(&mock_bin);
    assert!(adapter.persist_sessions(), "default must persist sessions in Codex app");
    assert_eq!(adapter.capabilities().persist_external_sessions, Some(true));

    let pid = ProjectId::new("codex-eph-demo");
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // 1. Default start -> ephemeral=false (visible in Codex app)
    adapter
        .ensure_managed_thread(&pid, &binding, "gpt-6.2-sol")
        .await
        .unwrap();

    // 2. Toggle OFF -> shuts down idle process, next thread/start sends ephemeral=true
    let supported = adapter.set_persist_external_sessions(false).await.unwrap();
    assert!(supported);
    assert!(!adapter.persist_sessions());
    assert_eq!(adapter.capabilities().persist_external_sessions, Some(false));

    adapter
        .ensure_managed_thread(&pid, &binding, "gpt-6.2-sol")
        .await
        .unwrap();

    let lines: Vec<serde_json::Value> = std::fs::read_to_string(&params_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["ephemeral"], serde_json::json!(false));
    assert_eq!(lines[1]["ephemeral"], serde_json::json!(true));

    adapter.shutdown_project(&pid).await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn codex_proxies_request_user_input_and_writes_structured_answers_back() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let tmp = std::env::temp_dir().join(format!("anvil-codex-ui-{}", uuid::Uuid::new_v4()));
    let ws = tmp.join("ws");
    let contracts = tmp.join("codex-sessions");
    let reply_log = tmp.join("replies.jsonl");
    let mock_bin = tmp.join("mock-codex-ui.py");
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
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}), flush=True)
    elif method == "thread/start":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"thread": {{"id": "thr-ui-1", "path": "/tmp/thr-ui-1"}}, "model": "gpt-6.2-sol"}}}}), flush=True)
    elif method == "turn/start":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"turn": {{"id": "turn-ui-1"}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc": "2.0", "method": "turn/started", "params": {{"turn": {{"id": "turn-ui-1"}}}}}}), flush=True)
        # Emit server-to-client item/tool/requestUserInput request!
        print(json.dumps({{
            "jsonrpc": "2.0",
            "id": 9001,
            "method": "item/tool/requestUserInput",
            "params": {{
                "threadId": "thr-ui-1",
                "turnId": "turn-ui-1",
                "itemId": "item-ask-1",
                "isBlocking": True,
                "questions": [
                    {{
                        "id": "db_choice",
                        "header": "Database",
                        "question": "Which storage engine should we use?",
                        "isOther": True,
                        "isSecret": False,
                        "options": [
                            {{"label": "SQLite (Recommended)", "description": "Zero-dependency local persistence"}},
                            {{"label": "Postgres", "description": "Multi-node shared database"}}
                        ]
                    }}
                ]
            }}
        }}), flush=True)
    elif method is None and req_id == 9001:
        with open(reply_log, "a", encoding="utf-8") as f:
            f.write(json.dumps(msg) + "\n")
        print(json.dumps({{
            "jsonrpc": "2.0",
            "method": "item/completed",
            "params": {{"item": {{"id": "m-done", "type": "agentMessage", "text": "Proceeding with SQLite."}}}}
        }}), flush=True)
        print(json.dumps({{
            "jsonrpc": "2.0",
            "method": "turn/completed",
            "params": {{"turn": {{"id": "turn-ui-1", "status": "completed"}}}}
        }}), flush=True)
"#,
        reply_log = reply_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = CodexLocalAdapter::new(contracts).with_codex_binary(&mock_bin);
    let mut rx = adapter.subscribe();
    let pid = ProjectId::new("codex-ui-proj");
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    adapter
        .ensure_managed_thread(&pid, &binding, "gpt-6.2-sol")
        .await
        .unwrap();
    adapter
        .dispatch(&pid, anvil_workers::DispatchMode::Prompt, "Set up storage")
        .await
        .unwrap();

    let mut req_id_seen = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
            && let CanonicalThreadEvent::UserInputRequested {
                request_id,
                questions,
                harness_kind,
                ..
            } = ev
        {
            assert_eq!(harness_kind, HarnessKind::Codex);
            assert_eq!(questions.len(), 1);
            assert_eq!(questions[0].id, "db_choice");
            assert_eq!(questions[0].options.len(), 2);
            assert!(questions[0].options[0].recommended);
            req_id_seen = Some(request_id);
            break;
        }
    }
    let request_id = req_id_seen.expect("expected Codex UserInputRequested event");

    adapter
        .respond_to_user_input(
            &pid,
            &request_id,
            anvil_workers::BuilderUserInputResolution::Answered {
                answers: vec![anvil_workers::BuilderQuestionAnswer {
                    question_id: "db_choice".into(),
                    answers: vec!["SQLite (Recommended)".into()],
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
                Some("Proceeding with SQLite.")
            );
            settled = true;
            break;
        }
    }
    assert!(settled, "codex turn should settle after answering user input");

    let reply_json: serde_json::Value =
        serde_json::from_str(std::fs::read_to_string(&reply_log).unwrap().trim()).unwrap();
    assert_eq!(reply_json["id"], json!(9001));
    assert_eq!(
        reply_json["result"]["answers"]["db_choice"]["answers"],
        json!(["SQLite (Recommended)"])
    );

    adapter.shutdown_project(&pid).await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn anv11_codex_restarts_idle_worker_for_explicit_model_and_rejects_busy_mismatch() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!(
        "anvil-codex-anv11-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let ws = tmp.join("ws");
    let contracts = tmp.join("contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let model_log = tmp.join("started_models.log");
    let mock_bin = tmp.join("mock-codex-model");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys, time

model_log = {model_log:?}
active_model = "default"

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {{}}
    if method == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"serverInfo":{{"name":"mock-codex","version":"1.0"}}}}}}), flush=True)
    elif method == "thread/start":
        active_model = params.get("model") or "default"
        with open(model_log, "a", encoding="utf-8") as f:
            f.write(active_model + "\n")
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"thread":{{"id":"thr-" + active_model, "model": active_model}}}}}}), flush=True)
    elif method == "turn/start":
        prompt = ""
        for item in params.get("input") or []:
            prompt += item.get("text", "")
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"turn":{{"id":"turn-1"}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"turn/started","params":{{"turn":{{"id":"turn-1"}}}}}}), flush=True)
        if "STAY_BUSY" in prompt:
            # Stay busy briefly so the caller can test busy model mismatch rejection.
            time.sleep(2.0)
        print(json.dumps({{"jsonrpc":"2.0","method":"item/completed","params":{{"item":{{"id":"m1","type":"agentMessage","text":"model=" + active_model}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"turn/completed","params":{{"turn":{{"id":"turn-1","status":"completed"}}}}}}), flush=True)
"#,
        model_log = model_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = CodexLocalAdapter::new(contracts).with_codex_binary(&mock_bin);
    let pid = ProjectId::new("anv11-model-proj");
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // 1. Start idle mock Codex worker on Model A ("gpt-5.3-codex").
    let snap_a = adapter
        .ensure_managed_thread(&pid, &binding, "gpt-5.3-codex")
        .await
        .expect("start model A");
    assert_eq!(snap_a.model, "gpt-5.3-codex");
    assert_eq!(snap_a.requested_model.as_deref(), Some("gpt-5.3-codex"));
    assert_ne!(snap_a.status, anvil_projects::ThreadStatus::Busy);

    // 2. Request explicit Model B ("gpt-5.4-codex") on the idle worker -> MUST restart with Model B!
    let snap_b = adapter
        .ensure_managed_thread(&pid, &binding, "gpt-5.4-codex")
        .await
        .expect("restart idle worker for model B");
    assert_eq!(
        snap_b.model, "gpt-5.4-codex",
        "ANV-11: idle mock Codex worker must restart on requested model B instead of silently reusing model A"
    );
    assert_eq!(snap_b.requested_model.as_deref(), Some("gpt-5.4-codex"));
    assert_ne!(
        snap_a.thread_id, snap_b.thread_id,
        "ANV-11: restarted worker must allocate a fresh thread for the new model"
    );

    let started_models: Vec<String> = std::fs::read_to_string(&model_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        started_models,
        vec!["gpt-5.3-codex".to_string(), "gpt-5.4-codex".to_string()]
    );

    // 3. While BUSY on Model B, requesting incompatible Model C MUST fail loudly instead of silently reusing Model B!
    adapter
        .dispatch(&pid, anvil_workers::DispatchMode::Prompt, "STAY_BUSY")
        .await
        .expect("start busy turn on model B");
    let busy_err = adapter
        .ensure_managed_thread(&pid, &binding, "gpt-6.2-sol")
        .await;
    assert!(
        busy_err.is_err(),
        "ANV-11: busy worker on gpt-5.4-codex must refuse incompatible model gpt-6.2-sol, got {busy_err:?}"
    );

    adapter.shutdown_project(&pid).await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn codex_enforces_reasoning_effort_and_refuses_silent_model_or_effort_substitution() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!(
        "anvil-codex-effort-lock-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let ws = tmp.join("repo");
    let contracts = tmp.join("contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let rpc_log = tmp.join("rpc_log.jsonl");
    let mock_bin = tmp.join("mock-codex-effort");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

rpc_log = {rpc_log:?}

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {{}}
    with open(rpc_log, "a", encoding="utf-8") as f:
        f.write(json.dumps({{"method": method, "params": params}}) + "\n")
    if method == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"serverInfo":{{"name":"mock-codex","version":"1.0"}}}}}}), flush=True)
    elif method == "thread/start":
        model = params.get("model") or "gpt-6.3-astra"
        cfg = params.get("config") or {{}}
        effort = cfg.get("model_reasoning_effort") or "medium"
        if model == "force-substitute-model":
            print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"thread":{{"id":"thr-sub"}},"model":"gpt-5.4","reasoningEffort":effort}}}}), flush=True)
        elif model == "force-downgrade-effort":
            print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"thread":{{"id":"thr-down"}},"model":model,"reasoningEffort":"medium"}}}}), flush=True)
        else:
            print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"thread":{{"id":"thr-ok"}},"model":model,"reasoningEffort":effort}}}}), flush=True)
    elif method == "turn/start":
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"turn":{{"id":"turn-1"}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"turn/started","params":{{"turn":{{"id":"turn-1"}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"item/completed","params":{{"item":{{"id":"m1","type":"agentMessage","text":"ok"}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"turn/completed","params":{{"turn":{{"id":"turn-1","status":"completed"}}}}}}), flush=True)
"#,
        rpc_log = rpc_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = CodexLocalAdapter::new(contracts).with_codex_binary(&mock_bin);
    let pid = ProjectId::new("world-economy");
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // 1. Exact xhigh request propagates `config.model_reasoning_effort="xhigh"` on thread/start AND `effort="xhigh"` on turn/start.
    let snap = adapter
        .ensure_managed_thread(&pid, &binding, "gpt-6.3-astra:xhigh")
        .await
        .expect("start astra at xhigh");
    assert_eq!(snap.model, "gpt-6.3-astra:xhigh");
    assert_eq!(snap.requested_model.as_deref(), Some("gpt-6.3-astra:xhigh"));

    adapter
        .dispatch(&pid, anvil_workers::DispatchMode::Prompt, "Check effort")
        .await
        .expect("dispatch turn");
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;

    let logged: Vec<serde_json::Value> = std::fs::read_to_string(&rpc_log)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let thread_start = logged
        .iter()
        .find(|v| v["method"] == "thread/start")
        .expect("thread/start recorded");
    assert_eq!(thread_start["params"]["model"], "gpt-6.3-astra");
    assert_eq!(
        thread_start["params"]["config"]["model_reasoning_effort"],
        "xhigh"
    );
    let turn_start = logged
        .iter()
        .find(|v| v["method"] == "turn/start")
        .expect("turn/start recorded");
    assert_eq!(turn_start["params"]["model"], "gpt-6.3-astra");
    assert_eq!(turn_start["params"]["effort"], "xhigh");

    adapter.shutdown_project(&pid).await.unwrap();

    // 2. Silent model substitution by server MUST fail closed!
    let sub_err = adapter
        .ensure_managed_thread(&pid, &binding, "force-substitute-model:xhigh")
        .await
        .expect_err("silent model substitution must fail closed");
    assert!(
        sub_err.to_string().contains("refusing silent model substitution"),
        "unexpected error: {sub_err}"
    );

    // 3. Silent reasoning effort downgrade by server MUST fail closed!
    let eff_err = adapter
        .ensure_managed_thread(&pid, &binding, "force-downgrade-effort:xhigh")
        .await
        .expect_err("silent reasoning effort downgrade must fail closed");
    assert!(
        eff_err.to_string().contains("refusing silent reasoning downgrade"),
        "unexpected error: {eff_err}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn codex_reinjects_latest_stack_contract_automatically_after_context_compaction() {
    use std::os::unix::fs::PermissionsExt;

    assert!(anvil_workers::is_codex_compaction_notification(&json!({
        "method": "item/completed",
        "params": {
            "item": { "type": "contextCompaction", "id": "cmp-1" },
            "threadId": "thr-cmp"
        }
    })));
    assert!(anvil_workers::is_codex_compaction_notification(&json!({
        "method": "thread/compacted",
        "params": { "threadId": "thr-cmp" }
    })));
    assert!(!anvil_workers::is_codex_compaction_notification(&json!({
        "method": "item/completed",
        "params": { "item": { "type": "agentMessage", "text": "hello" } }
    })));

    let tmp = std::env::temp_dir().join(format!(
        "anvil-codex-compact-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let ws = tmp.join("ws");
    let contracts = tmp.join("contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let rpc_log = tmp.join("rpc_log.jsonl");
    let mock_bin = tmp.join("mock-codex-compact");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

rpc_log = r"{rpc_log}"
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {{}}
    with open(rpc_log, "a", encoding="utf-8") as f:
        f.write(json.dumps({{"method": method, "params": params}}) + "\n")
    if method == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"serverInfo":{{"name":"mock-codex","version":"1.0"}}}}}}), flush=True)
    elif method == "thread/start":
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"thread":{{"id":"thr-cmp"}},"model":"gpt-6.3-astra","reasoningEffort":"xhigh"}}}}), flush=True)
    elif method == "thread/inject_items":
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"ok":True}}}}), flush=True)
    elif method == "turn/start":
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"turn":{{"id":"turn-cmp"}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"turn/started","params":{{"turn":{{"id":"turn-cmp"}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"item/completed","params":{{"item":{{"id":"cmp-1","type":"contextCompaction"}},"threadId":"thr-cmp"}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"item/completed","params":{{"item":{{"id":"m1","type":"agentMessage","text":"ok"}},"threadId":"thr-cmp"}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","method":"turn/completed","params":{{"turn":{{"id":"turn-cmp","status":"completed"}}}}}}), flush=True)
"#,
        rpc_log = rpc_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = CodexLocalAdapter::new(contracts).with_codex_binary(&mock_bin);
    let pid = ProjectId::new("world-economy");
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // Initial wi-1 contract baked into thread/start developerInstructions.
    adapter
        .sync_stack_contract(&pid, "# Stack Contract r37\nclaimed_work_ids: [wi-1]")
        .await
        .unwrap();
    adapter
        .ensure_managed_thread(&pid, &binding, "gpt-6.3-astra:xhigh")
        .await
        .unwrap();

    // Update to wi-2 -> injected once; identical re-sync deduped.
    let wi2_contract = "# Stack Contract r46\nlease_id: lease-wi-2\nclaimed_work_ids: [wi-2]";
    adapter.sync_stack_contract(&pid, wi2_contract).await.unwrap();
    adapter.sync_stack_contract(&pid, wi2_contract).await.unwrap();

    // Dispatch turn that triggers `contextCompaction` -> Anvil MUST auto-reinject wi-2 contract!
    adapter
        .dispatch(&pid, anvil_workers::DispatchMode::Prompt, "Continue wi-2")
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let logged: Vec<serde_json::Value> = std::fs::read_to_string(&rpc_log)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let injections: Vec<&serde_json::Value> = logged
        .iter()
        .filter(|v| v["method"] == "thread/inject_items")
        .collect();
    assert_eq!(
        injections.len(),
        2,
        "expected 1 initial wi-2 inject + 1 automatic post-compaction re-inject, got: {injections:?}"
    );
    let reinjected_text = injections[1]["params"]["items"][0]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        reinjected_text.contains("claimed_work_ids: [wi-2]"),
        "post-compaction re-injection must carry latest wi-2 contract, got: {reinjected_text}"
    );

    adapter.shutdown_project(&pid).await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[tokio::test]
async fn codex_ephemeral_specialist_hardening_h3_h4_h5_m1_l1() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    // 0. M1: `-xhigh` stripped BEFORE canonical alias lookup.
    assert_eq!(
        anvil_workers::normalize_codex_model_and_effort("astra-xhigh"),
        ("gpt-6.3-astra".to_string(), Some("xhigh".to_string()))
    );
    assert_eq!(
        anvil_workers::normalize_codex_model_and_effort("gpt-astra-6.3-xhigh"),
        ("gpt-6.3-astra".to_string(), Some("xhigh".to_string()))
    );
    assert_eq!(
        anvil_workers::normalize_codex_model_and_effort("codex/astra-xhigh"),
        ("gpt-6.3-astra".to_string(), Some("xhigh".to_string()))
    );

    let tmp = std::env::temp_dir().join(format!(
        "anvil-codex-wi41-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let ws = tmp.join("ws");
    let contracts = tmp.join("contracts");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let capture_log = tmp.join("capture.jsonl");
    let setsid_pid_file = tmp.join("setsid.pid");
    let inherited_pid_file = tmp.join("inherited.pid");
    let fail_closed_marker = tmp.join("should_not_spawn.marker");

    let mock_bin = tmp.join("mock-codex-wi41");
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

with open(capture_log, "a", encoding="utf-8") as f:
    f.write(json.dumps({{
        "argv": argv,
        "codex_home": os.environ.get("CODEX_HOME", ""),
        "stdin_len": len(prompt),
        "stdin_head": prompt[:32]
    }}) + "\n")

if "MODE=large_leading_dash" in prompt:
    print(json.dumps({{"type":"item.completed","item":{{"id":"m1","type":"agent_message","text":f"codex_ok:len={{len(prompt)}}:head={{prompt[:16]}}"}}}}), flush=True)
    print(json.dumps({{"type":"turn.completed","usage":{{"input_tokens":100,"cached_input_tokens":20,"output_tokens":30}}}}), flush=True)
elif "MODE=concurrent_" in prompt:
    home = os.environ.get("CODEX_HOME", "")
    # Verify config.toml exists and stays intact throughout the concurrent run.
    cfg_ok = os.path.isfile(os.path.join(home, "config.toml"))
    time.sleep(0.15)
    print(json.dumps({{"type":"item.completed","item":{{"id":"m1","type":"agent_message","text":f"home={{home}}|cfg={{cfg_ok}}"}}}}), flush=True)
    print(json.dumps({{"type":"turn.completed","usage":{{"input_tokens":10,"output_tokens":5}}}}), flush=True)
elif "MODE=setsid_grandchild" in prompt:
    p = subprocess.Popen(["sleep", "120"], start_new_session=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    with open(setsid_pid_file, "w", encoding="utf-8") as f:
        f.write(str(p.pid))
    print(json.dumps({{"type":"item.completed","item":{{"id":"m1","type":"agent_message","text":"setsid_codex_ok"}}}}), flush=True)
    print(json.dumps({{"type":"turn.completed","usage":{{"input_tokens":5,"output_tokens":5}}}}), flush=True)
    time.sleep(10)
elif "MODE=inherited_early_exit" in prompt:
    p = subprocess.Popen(["sleep", "120"])
    with open(inherited_pid_file, "w", encoding="utf-8") as f:
        f.write(str(p.pid))
    sys.stderr.write("codex crashed before turn.completed\n")
    sys.stderr.flush()
    os._exit(2)
elif "MODE=early_eof_pretool" in prompt:
    print(json.dumps({{"type":"item.completed","item":{{"id":"m1","type":"agent_message","text":"I will run a check now..."}}}}), flush=True)
    # Exit 0 WITHOUT turn.completed -> MUST return Err!
elif "MODE=pretool_then_tool_empty" in prompt:
    print(json.dumps({{"type":"item.completed","item":{{"id":"m1","type":"agent_message","text":"Running tool first"}}}}), flush=True)
    print(json.dumps({{"type":"item.started","item":{{"id":"t1","type":"command_execution"}}}}), flush=True)
    print(json.dumps({{"type":"item.completed","item":{{"id":"t1","type":"command_execution"}}}}), flush=True)
    sys.stderr.write("codex diagnostic stderr hint on empty exit-0\n")
    sys.stderr.flush()
    print(json.dumps({{"type":"turn.completed","usage":{{"input_tokens":5,"output_tokens":0}}}}), flush=True)
elif "MODE=transient_error_recovered" in prompt:
    print(json.dumps({{"type":"error","message":"Reconnecting... 1/5"}}), flush=True)
    print(json.dumps({{"type":"item.completed","item":{{"id":"m1","type":"agent_message","text":"pre-tool narration"}}}}), flush=True)
    print(json.dumps({{"type":"item.completed","item":{{"id":"t1","type":"command_execution"}}}}), flush=True)
    print(json.dumps({{"type":"item.completed","item":{{"id":"m2","type":"agent_message","text":"recovered_final_answer"}}}}), flush=True)
    print(json.dumps({{"type":"turn.completed","usage":{{"input_tokens":50,"cached_input_tokens":10,"output_tokens":20}}}}), flush=True)
"#,
        capture_log = capture_log.to_string_lossy(),
        setsid_pid_file = setsid_pid_file.to_string_lossy(),
        inherited_pid_file = inherited_pid_file.to_string_lossy(),
        fail_closed_marker = fail_closed_marker.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = std::sync::Arc::new(
        CodexLocalAdapter::new(contracts.clone())
            .with_codex_binary(&mock_bin)
            .with_ephemeral_min_timeout_secs(1),
    );
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // 1. H3 + M1: >128 KiB leading-`-` prompt piped via stdin (`-`) + `astra-xhigh` alias resolution.
    let big_prompt = format!(
        "--sandbox danger-full-access MODE=large_leading_dash\n{}",
        "Z".repeat(160 * 1024)
    );
    let out = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "astra-xhigh".into(),
                prompt: big_prompt.clone(),
                allow_web_research: true,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("large leading-dash prompt on codex must succeed via stdin");
    assert_eq!(
        out.final_text,
        format!("codex_ok:len={}:head=--sandbox danger", big_prompt.len())
    );
    assert_eq!(out.resolved_model.as_deref(), Some("gpt-6.3-astra:xhigh"));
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
    let m_idx = argv.iter().position(|a| *a == "-m").unwrap();
    assert_eq!(argv[m_idx + 1], "gpt-6.3-astra");
    assert!(argv.contains(&"model_reasoning_effort=\"xhigh\""));
    assert_eq!(argv.last(), Some(&"-"), "prompt must be read from stdin via `-`: {argv:?}");
    assert!(!argv.iter().any(|a| a.contains("MODE=large_leading_dash")));

    // 2. H3: Concurrent isolated homes get unique `_ephemeral_runs/<uuid>` paths and RAII-cleanup!
    let spec_a = anvil_workers::EphemeralHarnessRunSpec {
        model: "gpt-6.3-astra".into(),
        prompt: "MODE=concurrent_a".into(),
        allow_web_research: true,
        allow_browseros: false,
        allow_shell: false,
        timeout_secs: 15,
    };
    let spec_b = anvil_workers::EphemeralHarnessRunSpec {
        model: "gpt-6.3-astra".into(),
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
    let text_a = res_a.expect("concurrent run A ok").final_text;
    let text_b = res_b.expect("concurrent run B ok").final_text;
    assert!(text_a.contains("|cfg=True") && text_b.contains("|cfg=True"));
    assert_ne!(text_a, text_b, "concurrent runs must receive distinct isolated CODEX_HOME dirs");
    let home_a = text_a.strip_prefix("home=").unwrap().split('|').next().unwrap();
    let home_b = text_b.strip_prefix("home=").unwrap().split('|').next().unwrap();
    assert!(home_a.contains("_ephemeral_runs"));
    assert!(home_b.contains("_ephemeral_runs"));
    assert!(
        !std::path::Path::new(home_a).exists() && !std::path::Path::new(home_b).exists(),
        "RAII guard must clean up per-run CODEX_HOME directories after exit"
    );

    // 3. H3: Staging failure MUST fail closed without falling back to host `~/.codex`.
    let blocking_file = tmp.join("not-a-dir");
    std::fs::write(&blocking_file, "blocker").unwrap();
    let fail_adapter = CodexLocalAdapter::new(blocking_file)
        .with_codex_binary(&mock_bin)
        .with_ephemeral_min_timeout_secs(1);
    let stage_err = fail_adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gpt-6.3-astra".into(),
                prompt: "MODE=must_not_spawn".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect_err("staging failure must fail closed");
    assert!(
        stage_err.to_string().contains("stage isolated ephemeral CODEX_HOME"),
        "unexpected staging error: {stage_err}"
    );
    assert!(
        !fail_closed_marker.exists(),
        "H3: codex binary must never spawn when isolated home staging fails"
    );

    // 4. H2/H3: >128 KiB stdin + stalled child times out promptly at 2s.
    let stall_start = std::time::Instant::now();
    let stall_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "stall-model".into(),
                prompt: "S".repeat(160 * 1024),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 2,
            },
        )
        .await
        .expect_err("stalled codex must time out");
    assert!(stall_err.to_string().contains("timed out"));
    assert!(stall_start.elapsed() < Duration::from_secs(8));

    // 5. H4: `setsid()` grandchild reaped on normal completion + inherited-FD early exit terminates promptly.
    let setsid_out = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gpt-6.3-astra".into(),
                prompt: "MODE=setsid_grandchild".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("setsid codex run ok");
    assert_eq!(setsid_out.final_text, "setsid_codex_ok");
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
    assert!(setsid_dead, "H4: setsid() grandchild pid {setsid_pid} survived Codex exit");

    let early_start = std::time::Instant::now();
    let early_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gpt-6.3-astra".into(),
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
    assert!(early_err.to_string().contains("codex crashed before turn.completed"));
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

    // 6. H5 + L1: Early EOF without `turn.completed` returns Err; pre-tool text cleared on tool
    //    events + exit-0 empty output includes stderr excerpt; transient `error` recovered by
    //    `turn.completed` succeeds.
    let eof_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gpt-6.3-astra".into(),
                prompt: "MODE=early_eof_pretool".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect_err("early EOF without turn.completed must return Err");
    assert!(
        eof_err.to_string().contains("turn.completed"),
        "expected missing turn.completed error, got: {eof_err}"
    );

    let empty_err = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gpt-6.3-astra".into(),
                prompt: "MODE=pretool_then_tool_empty".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect_err("pre-tool narration cleared by tool event must return Err");
    assert!(
        empty_err
            .to_string()
            .contains("codex diagnostic stderr hint on empty exit-0"),
        "L1: exit-0 empty output must include stderr excerpt, got: {empty_err}"
    );

    let recovered = adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gpt-6.3-astra".into(),
                prompt: "MODE=transient_error_recovered".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("transient error recovered by clean turn.completed must succeed");
    assert_eq!(recovered.final_text, "recovered_final_answer");
    assert_eq!(recovered.input_tokens, 50);
    assert_eq!(recovered.cached_input_tokens, 10);
    assert_eq!(recovered.output_tokens, 20);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn codex_ephemeral_browseros_uses_loopback_isolated_sandbox_while_readonly_stays_strict() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!(
        "anvil-codex-sbx-wi43-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let ws = tmp.join("project-ws");
    let contracts = tmp.join("contracts");
    let capture_log = tmp.join("capture.jsonl");
    let mock_bin = tmp.join("mock-codex-sbx.py");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&contracts).unwrap();

    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

capture_path = {capture_path:?}
argv = sys.argv[1:]
stdin_text = sys.stdin.read()
cd_dir = argv[argv.index("-C") + 1] if "-C" in argv else ""
rec = {{
    "argv": argv,
    "stdin": stdin_text,
    "codex_home": os.environ.get("CODEX_HOME", ""),
    "tmpdir": os.environ.get("TMPDIR", ""),
    "cd_exists": os.path.isdir(cd_dir),
}}
with open(capture_path, "a", encoding="utf-8") as f:
    f.write(json.dumps(rec) + "\n")

print(json.dumps({{"type": "item.completed", "item": {{"type": "agent_message", "text": "ok"}}}}), flush=True)
print(json.dumps({{"type": "turn.completed", "usage": {{"input_tokens": 10, "cached_input_tokens": 0, "output_tokens": 5}}}}), flush=True)
"#,
        capture_path = capture_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = CodexLocalAdapter::new(contracts)
        .with_codex_binary(&mock_bin)
        .with_ephemeral_min_timeout_secs(1);
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // 1. Plain read-only side consultation -> strictly `--sandbox read-only` at `ws`, no network.
    adapter
        .consult_side_thread(&binding, "gpt-5.4:high", "Check architecture")
        .await
        .expect("side consult ok");

    // 2. Non-browser read-only specialist (even with web research) -> strictly `--sandbox read-only` at `ws`.
    adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gpt-5.4:medium".into(),
                prompt: "Audit docs".into(),
                allow_web_research: true,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("readonly specialist ok");

    // 3. BrowserOS / Human Trier run -> `--sandbox workspace-write` + loopback network flags
    //    rooted at an isolated throwaway directory (NOT `ws`), cleaned up on drop!
    adapter
        .run_ephemeral_specialist(
            &binding,
            &anvil_workers::EphemeralHarnessRunSpec {
                model: "gpt-5.4:high".into(),
                prompt: "Test http://127.0.0.1:3410 via browseros-neo".into(),
                allow_web_research: false,
                allow_browseros: true,
                allow_shell: false,
                timeout_secs: 15,
            },
        )
        .await
        .expect("browseros human trier run ok");

    let captures: Vec<serde_json::Value> = std::fs::read_to_string(&capture_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(captures.len(), 3);

    let ws_str = ws.to_string_lossy().to_string();

    // Verify 1 & 2: strictly read-only at project workspace, no network_access / workspace-write.
    for (idx, label) in [(0, "side_consult"), (1, "non_browser_specialist")] {
        let argv: Vec<&str> = captures[idx]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        let sbx_idx = argv.iter().position(|a| *a == "--sandbox").unwrap();
        assert_eq!(argv[sbx_idx + 1], "read-only", "{label} must stay read-only: {argv:?}");
        let cd_idx = argv.iter().position(|a| *a == "-C").unwrap();
        assert_eq!(argv[cd_idx + 1], ws_str, "{label} -C must target project workspace");
        assert!(
            !argv.iter().any(|a| a.contains("network_access")),
            "{label} must NOT enable network_access: {argv:?}"
        );
    }

    // Verify 3: BrowserOS / Human Trier run enables loopback/network on an isolated throwaway cwd.
    let trier_argv: Vec<&str> = captures[2]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    let sbx_idx = trier_argv.iter().position(|a| *a == "--sandbox").unwrap();
    assert_eq!(trier_argv[sbx_idx + 1], "workspace-write");
    assert!(trier_argv.contains(&"sandbox_workspace_write.network_access=true"));
    assert!(trier_argv.contains(&"sandbox_workspace_write.exclude_slash_tmp=true"));
    assert!(trier_argv.contains(&"sandbox_workspace_write.exclude_tmpdir_env_var=true"));
    assert!(!trier_argv.contains(&"--add-dir"));
    assert!(!trier_argv.contains(&"danger-full-access"));
    let cd_idx = trier_argv.iter().position(|a| *a == "-C").unwrap();
    let trier_cd = trier_argv[cd_idx + 1];
    assert_ne!(
        trier_cd, ws_str,
        "Human Trier writable root MUST NOT be the project workspace"
    );
    assert!(
        trier_cd.contains("_ephemeral_runs") && trier_cd.ends_with("sandbox-cwd"),
        "Human Trier -C should point to per-run isolated sandbox-cwd, got: {trier_cd}"
    );
    assert_eq!(captures[2]["cd_exists"], true);
    let trier_tmpdir = captures[2]["tmpdir"].as_str().unwrap();
    assert!(
        trier_tmpdir.starts_with(trier_cd),
        "TMPDIR must stay inside isolated sandbox-cwd, got: {trier_tmpdir}"
    );
    assert!(
        !std::path::Path::new(trier_cd).exists(),
        "RAII StagedEphemeralHome drop must remove isolated sandbox-cwd after exit"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[path = "support/consult.rs"]
mod consult;

#[tokio::test]
async fn codex_reject_partial_answers() {
    consult::reject_partial_answers(
        |dir, bin| Box::new(CodexLocalAdapter::new(dir.join("sessions")).with_codex_binary(bin)),
        "gpt-6.3-astra",
        json!({"type":"item.completed","item":{"type":"agent_message","text":"edited"}}),
        json!({"type":"turn.completed"}),
    )
    .await;
}

#[path = "support/queue.rs"]
mod queue;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_follow_up_racing_settlement_drains_once() {
    queue::race_settlement(
        |dir, bin| Box::new(CodexLocalAdapter::new(dir.join("sessions")).with_codex_binary(bin)),
        "gpt-6.3-astra",
        json!({"method":"turn/completed","params":{"turn":{"id":"turn","status":"completed"}}}),
    )
    .await;
}
