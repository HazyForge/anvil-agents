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
    assert_eq!(claude_cap.default_model, "claude-opus-5-5");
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
