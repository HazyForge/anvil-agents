#![cfg(unix)]

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anvil_projects::{HarnessKind, ProjectId, WorkspaceBinding};
use anvil_workers::{
    AgyLocalAdapter, CanonicalThreadEvent, ClaudeLocalAdapter, CodexLocalAdapter, DispatchMode,
    MasterHarnessAdapter, PiLocalAdapter, WorkerHarnessAdapter,
};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::broadcast;
use uuid::Uuid;

fn make_temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("anvil-wi93-{prefix}-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_executable(path: &Path, script: &str) {
    std::fs::write(path, script).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

#[cfg(target_os = "linux")]
fn pid_is_alive_non_zombie(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(rparen) = stat.rfind(')') else {
        return false;
    };
    let state = stat[rparen + 1..].split_whitespace().next();
    !matches!(state, Some("Z") | Some("X") | None)
}

#[cfg(target_os = "linux")]
async fn wait_pid_dead(pid: i32, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if !pid_is_alive_non_zombie(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    !pid_is_alive_non_zombie(pid)
}

async fn recv_until<F>(
    rx: &mut broadcast::Receiver<CanonicalThreadEvent>,
    timeout: Duration,
    mut pred: F,
) -> Option<CanonicalThreadEvent>
where
    F: FnMut(&CanonicalThreadEvent) -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(rem, rx.recv()).await {
            Ok(Ok(ev)) => {
                if pred(&ev) {
                    return Some(ev);
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            _ => break,
        }
    }
    None
}

#[tokio::test]
async fn wi93_c1_bidirectional_large_payload_does_not_deadlock_agy_claude_codex() {
    let tmp = make_temp_dir("c1-abba");
    let ws = tmp.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());
    // 256 KiB payload exceeds Linux's 64 KiB pipe buffer by 4x.
    let big_prompt = "P".repeat(256 * 1024);
    let big_followup = "F".repeat(256 * 1024);

    // 1. Agy: child floods 192 KiB of stdout + 192 KiB of stderr BEFORE reading full stdin,
    //    exercising both initial dispatch and queued follow-up offloaded from stdout reader.
    let agy_bin = tmp.join("mock-agy-abba.py");
    write_executable(
        &agy_bin,
        r#"#!/usr/bin/env python3
import json, os, sys

def read_line_with_backpressure():
    # Read only 1 KiB first (leaving >250 KiB blocked in parent's stdin write), then flood
    # stdout + stderr with >192 KiB BEFORE draining the rest of stdin.
    head = sys.stdin.buffer.read(1024)
    if not head:
        return None
    for i in range(64):
        sys.stderr.write(f"noisy stderr chunk {i}: " + ("E" * 3000) + "\n")
        sys.stderr.flush()
        sys.stdout.write(json.dumps({"event":"step_update","step_update":{"step_type":"thinking","state":"ACTIVE","text_delta":"T" * 3000}}) + "\n")
        sys.stdout.flush()
    rest = sys.stdin.buffer.readline()
    return (head + rest).decode("utf-8", errors="replace")

turn = 0
while True:
    line = read_line_with_backpressure()
    if line is None:
        break
    turn += 1
    msg = json.loads(line)
    content_len = len(msg["message"]["content"])
    print(json.dumps({
        "event": "result",
        "conversation_id": "conv-abba",
        "result": {"status": "SUCCESS", "response": f"agy-ok-{turn}:{content_len}"}
    }), flush=True)
"#,
    );
    let agy = AgyLocalAdapter::new(tmp.join("agy-sessions")).with_agy_binary(&agy_bin);
    let agy_pid = ProjectId::new("c1-agy");
    let mut agy_rx = agy.subscribe();
    agy.ensure_managed_thread(&agy_pid, &binding, "gemini-4-neon-high")
        .await
        .unwrap();
    let start = Instant::now();
    let (r1, r2) = tokio::join!(
        agy.dispatch(&agy_pid, DispatchMode::Prompt, &big_prompt),
        async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            agy.dispatch(&agy_pid, DispatchMode::FollowUp, &big_followup)
                .await
        }
    );
    assert_eq!(r1.unwrap(), "started");
    assert!(matches!(r2.unwrap().as_str(), "queued_follow_up" | "started"));

    let settled = recv_until(&mut agy_rx, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            CanonicalThreadEvent::AgentSettled {
                aborted: false,
                last_assistant_text: Some(t),
                ..
            } if t.starts_with("agy-ok-2:")
        )
    })
    .await;
    assert!(
        settled.is_some(),
        "agy must complete large prompt + large queued follow-up without AB-BA deadlock"
    );
    assert!(start.elapsed() < Duration::from_secs(10));
    agy.shutdown_project(&agy_pid).await.unwrap();

    // 2. Claude: while reading >256 KiB prompt, child sends control_request (which previously
    //    wrote back to stdin synchronously from the stdout reader!) AND floods stdout/stderr.
    let claude_bin = tmp.join("mock-claude-abba.py");
    write_executable(
        &claude_bin,
        r#"#!/usr/bin/env python3
import json, sys

turn = 0
while True:
    head = sys.stdin.buffer.read(1024)
    if not head:
        break
    turn += 1
    # Flood stderr + stdout and emit a control_request BEFORE finishing reading the rest of stdin!
    for i in range(48):
        sys.stderr.write(f"claude stderr {i}: " + ("S" * 3000) + "\n")
        sys.stderr.flush()
    print(json.dumps({
        "type": "control_request",
        "request_id": f"req-{turn}",
        "request": {"subtype": "can_use_tool", "tool_name": "Read", "input": {"file_path": "a.rs"}}
    }), flush=True)
    rest = sys.stdin.buffer.readline()
    user_msg = json.loads((head + rest).decode("utf-8"))
    # Read the adapter's auto-reply control_response on stdin (stay on .buffer to match head/rest).
    ctrl_line = sys.stdin.buffer.readline().decode("utf-8")
    ctrl_resp = json.loads(ctrl_line)
    assert ctrl_resp["type"] == "control_response"
    content_len = len(user_msg["message"]["content"])
    print(json.dumps({
        "type": "result",
        "subtype": "success",
        "is_error": False,
        "session_id": "claude-abba",
        "result": f"claude-ok-{turn}:{content_len}"
    }), flush=True)
"#,
    );
    let claude = ClaudeLocalAdapter::new(tmp.join("claude-sessions")).with_claude_binary(&claude_bin);
    let claude_pid = ProjectId::new("c1-claude");
    let mut claude_rx = claude.subscribe();
    claude
        .ensure_managed_thread(&claude_pid, &binding, "claude-opus-5-6")
        .await
        .unwrap();
    assert_eq!(
        claude
            .dispatch(&claude_pid, DispatchMode::Prompt, &big_prompt)
            .await
            .unwrap(),
        "started"
    );
    let settled_claude = recv_until(&mut claude_rx, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            CanonicalThreadEvent::AgentSettled {
                aborted: false,
                last_assistant_text: Some(t),
                ..
            } if t.starts_with("claude-ok-1:")
        )
    })
    .await;
    assert!(
        settled_claude.is_some(),
        "claude must complete large prompt + concurrent control_request without AB-BA deadlock"
    );
    claude.shutdown_project(&claude_pid).await.unwrap();

    // 3. Codex: during >256 KiB turn/start write, child emits approval server request + stdout flood
    //    before finishing reading stdin, then verifies the approval reply arrives!
    let codex_bin = tmp.join("mock-codex-abba.py");
    write_executable(
        &codex_bin,
        r#"#!/usr/bin/env python3
import json, sys

# Handshake lines (`initialize`, `initialized`, `thread/start`) are small; read them cleanly.
for _ in range(3):
    line = sys.stdin.buffer.readline()
    if not line:
        sys.exit(0)
    msg = json.loads(line.decode("utf-8"))
    method = msg.get("method")
    if method == "initialize":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"serverInfo": {"name": "mock"}}}), flush=True)
    elif method == "initialized":
        continue
    elif method == "thread/start":
        print(json.dumps({
            "jsonrpc": "2.0",
            "id": msg["id"],
            "result": {"thread": {"id": "thr-abba", "path": "/tmp/abba"}, "model": "gpt-6.3-astra"}
        }), flush=True)

# Now read only 1 KiB of the >256 KiB `turn/start` request, then flood stderr + stdout AND send
# a server-initiated `requestApproval` BEFORE finishing reading stdin!
head = sys.stdin.buffer.read(1024)
if not head:
    sys.exit(0)
for i in range(48):
    sys.stderr.write(f"codex stderr {i}: " + ("C" * 3000) + "\n")
    sys.stderr.flush()
    sys.stdout.write(json.dumps({
        "jsonrpc": "2.0",
        "method": "item/reasoning/summaryTextDelta",
        "params": {"delta": "R" * 3000}
    }) + "\n")
    sys.stdout.flush()
print(json.dumps({
    "jsonrpc": "2.0",
    "id": 9001,
    "method": "item/commandExecution/requestApproval",
    "params": {"command": "echo hi"}
}), flush=True)

rest = sys.stdin.buffer.readline()
msg = json.loads((head + rest).decode("utf-8"))
assert msg.get("method") == "turn/start"
print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"turn": {"id": "t-1"}}}), flush=True)
# Wait for the approval response enqueued non-blockingly by the stdout reader!
reply = json.loads(sys.stdin.buffer.readline().decode("utf-8"))
assert reply.get("id") == 9001 and reply.get("result", {}).get("decision") == "accept"
text_len = len(msg["params"]["input"][0]["text"])
print(json.dumps({
    "jsonrpc": "2.0",
    "method": "item/completed",
    "params": {"item": {"id": "m1", "type": "agentMessage", "text": f"codex-ok:{text_len}"}}
}), flush=True)
print(json.dumps({
    "jsonrpc": "2.0",
    "method": "turn/completed",
    "params": {"turn": {"id": "t-1", "status": "completed"}}
}), flush=True)
"#,
    );
    let codex = CodexLocalAdapter::new(tmp.join("codex-sessions")).with_codex_binary(&codex_bin);
    let codex_pid = ProjectId::new("c1-codex");
    let mut codex_rx = codex.subscribe();
    codex
        .ensure_managed_thread(&codex_pid, &binding, "gpt-6.3-astra")
        .await
        .unwrap();
    assert_eq!(
        codex
            .dispatch(&codex_pid, DispatchMode::Prompt, &big_prompt)
            .await
            .unwrap(),
        "started"
    );
    let settled_codex = recv_until(&mut codex_rx, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            CanonicalThreadEvent::AgentSettled {
                aborted: false,
                last_assistant_text: Some(t),
                ..
            } if t.starts_with("codex-ok:")
        )
    })
    .await;
    assert!(
        settled_codex.is_some(),
        "codex must complete large turn/start + concurrent approval server request without deadlock"
    );
    codex.shutdown_project(&codex_pid).await.unwrap();

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn wi93_c1_wedged_stdin_times_out_tears_down_and_recovers_all_four_adapters() {
    let tmp = make_temp_dir("c1-wedge");
    let ws = tmp.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());
    let big_payload = "W".repeat(512 * 1024);
    let short_timeout = Duration::from_millis(250);

    // 1. Agy wedged child: never reads stdin, spawns a setsid grandchild, sleeps forever.
    let agy_pid_file = tmp.join("agy_grandchild.pid");
    let agy_bin = tmp.join("wedged-agy.py");
    write_executable(
        &agy_bin,
        &format!(
            r#"#!/usr/bin/env python3
import os, subprocess, sys, time
p = subprocess.Popen(["sleep", "120"], start_new_session=True)
with open({pid_file:?}, "w") as f:
    f.write(str(p.pid))
time.sleep(120)
"#,
            pid_file = agy_pid_file.to_string_lossy()
        ),
    );
    let agy = AgyLocalAdapter::new(tmp.join("agy-sessions"))
        .with_agy_binary(&agy_bin)
        .with_stdin_write_timeout(short_timeout);
    let pid_agy = ProjectId::new("wedge-agy");
    let mut agy_rx = agy.subscribe();
    agy.ensure_managed_thread(&pid_agy, &binding, "gemini-4-neon-high")
        .await
        .unwrap();
    // Wait briefly so the mock spawns its setsid grandchild.
    tokio::time::sleep(Duration::from_millis(80)).await;
    let started = Instant::now();
    let err = agy
        .dispatch(&pid_agy, DispatchMode::Prompt, &big_payload)
        .await
        .expect_err("wedged agy stdin must time out");
    assert!(
        err.to_string().contains("timed out"),
        "expected timeout error, got: {err}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "wedged stdin write must bound promptly, took {:?}",
        started.elapsed()
    );
    while let Ok(ev) = agy_rx.try_recv() {
        assert!(
            !matches!(ev, CanonicalThreadEvent::TurnStarted { .. }),
            "failed/timed-out agy write must never publish TurnStarted"
        );
    }
    assert!(!agy.thread_snapshot(&pid_agy).await.unwrap().unwrap().is_busy);
    assert!(!agy.managed_thread_alive(&pid_agy).await.unwrap());
    #[cfg(target_os = "linux")]
    if let Ok(raw) = std::fs::read_to_string(&agy_pid_file)
        && let Ok(gpid) = raw.trim().parse::<i32>()
    {
        let dead = wait_pid_dead(gpid, Duration::from_secs(3)).await;
        if !dead {
            anvil_cli_runtime::kill_process_group(gpid as u32);
        }
        assert!(dead, "setsid grandchild {gpid} must be killed when wedged agy stdin times out");
    }
    agy.shutdown_project(&pid_agy).await.unwrap();

    // 2. Claude wedged child: never reads stdin.
    let claude = ClaudeLocalAdapter::new(tmp.join("claude-sessions"))
        .with_claude_binary(&agy_bin)
        .with_stdin_write_timeout(short_timeout);
    let pid_claude = ProjectId::new("wedge-claude");
    let mut claude_rx = claude.subscribe();
    claude
        .ensure_managed_thread(&pid_claude, &binding, "claude-opus-5-6")
        .await
        .unwrap();
    let started = Instant::now();
    let err = claude
        .dispatch(&pid_claude, DispatchMode::Prompt, &big_payload)
        .await
        .expect_err("wedged claude stdin must time out");
    assert!(err.to_string().contains("timed out"), "got: {err}");
    assert!(started.elapsed() < Duration::from_secs(3));
    while let Ok(ev) = claude_rx.try_recv() {
        assert!(!matches!(ev, CanonicalThreadEvent::TurnStarted { .. }));
    }
    assert!(!claude.thread_snapshot(&pid_claude).await.unwrap().unwrap().is_busy);
    assert!(!claude.managed_thread_alive(&pid_claude).await.unwrap());
    claude.shutdown_project(&pid_claude).await.unwrap();

    // 3. Codex wedged child: completes handshake, then stops reading stdin forever.
    let codex_bin = tmp.join("wedged-codex.py");
    write_executable(
        &codex_bin,
        r#"#!/usr/bin/env python3
import json, sys, time
for _ in range(3):
    line = sys.stdin.readline()
    if not line:
        break
    msg = json.loads(line)
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{}}), flush=True)
    elif m == "thread/start":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"thread":{"id":"t-w","path":"/tmp/w"},"model":"gpt-6.3-astra"}}), flush=True)
time.sleep(120)
"#,
    );
    let codex = CodexLocalAdapter::new(tmp.join("codex-sessions"))
        .with_codex_binary(&codex_bin)
        .with_stdin_write_timeout(short_timeout);
    let pid_codex = ProjectId::new("wedge-codex");
    codex
        .ensure_managed_thread(&pid_codex, &binding, "gpt-6.3-astra")
        .await
        .unwrap();
    let started = Instant::now();
    let err = codex
        .dispatch(&pid_codex, DispatchMode::Prompt, &big_payload)
        .await
        .expect_err("wedged codex stdin must time out");
    assert!(err.to_string().contains("timed out"), "got: {err}");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(!codex.thread_snapshot(&pid_codex).await.unwrap().unwrap().is_busy);
    assert!(!codex.managed_thread_alive(&pid_codex).await.unwrap());
    codex.shutdown_project(&pid_codex).await.unwrap();

    // 4. Pi wedged child: completes get_state handshake, then stops reading stdin forever.
    let pi_bin = tmp.join("wedged-pi.py");
    write_executable(
        &pi_bin,
        r#"#!/usr/bin/env python3
import json, sys, time
line = sys.stdin.readline()
msg = json.loads(line)
print(json.dumps({
    "type": "response",
    "id": msg["id"],
    "success": True,
    "data": {"sessionId": "pi-w", "sessionFile": "/tmp/pi-w.jsonl", "model": {"id": "mock-pi"}}
}), flush=True)
time.sleep(120)
"#,
    );
    let pi = PiLocalAdapter::new(tmp.join("pi-sessions"))
        .with_pi_binary(&pi_bin)
        .with_stdin_write_timeout(short_timeout);
    let pid_pi = ProjectId::new("wedge-pi");
    pi.ensure_managed_thread(&pid_pi, &binding, "mock-pi")
        .await
        .unwrap();
    let started = Instant::now();
    let err = pi
        .dispatch(&pid_pi, DispatchMode::Prompt, &big_payload)
        .await
        .expect_err("wedged pi stdin must time out");
    assert!(err.to_string().contains("timed out"), "got: {err}");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(!pi.thread_snapshot(&pid_pi).await.unwrap().unwrap().is_busy);
    assert!(!pi.managed_thread_alive(&pid_pi).await.unwrap());
    pi.shutdown_project(&pid_pi).await.unwrap();

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn wi93_oversized_single_line_is_bounded_without_breaking_subsequent_jsonl_across_adapters() {
    let tmp = make_temp_dir("oversized-line");
    let ws = tmp.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // Emit a 2 MiB single-line stdout payload AND 512 KiB single-line stderr payload, followed by
    // a clean terminal JSONL event, for Agy, Claude, Codex, and Pi.
    let agy_bin = tmp.join("giant-agy.py");
    write_executable(
        &agy_bin,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    sys.stderr.write("STDERR_GIANT:" + ("Z" * (512 * 1024)) + "\n")
    sys.stderr.flush()
    sys.stdout.write('{"event":"step_update","giant":"' + ("A" * (2 * 1024 * 1024)) + '"}\n')
    sys.stdout.write(json.dumps({"event":"result","result":{"status":"SUCCESS","response":"agy-survived"}}) + "\n")
    sys.stdout.flush()
"#,
    );
    let agy = AgyLocalAdapter::new(tmp.join("agy-sessions")).with_agy_binary(&agy_bin);
    let pid = ProjectId::new("giant-proj");
    let mut rx = agy.subscribe();
    agy.ensure_managed_thread(&pid, &binding, "gemini-4-neon-high")
        .await
        .unwrap();
    agy.dispatch(&pid, DispatchMode::Prompt, "go").await.unwrap();
    let ev = recv_until(&mut rx, Duration::from_secs(10), |e| {
        matches!(e, CanonicalThreadEvent::AgentSettled { last_assistant_text: Some(t), .. } if t == "agy-survived")
    })
    .await;
    assert!(ev.is_some(), "agy must skip 2 MiB line and process following result");
    agy.shutdown_project(&pid).await.unwrap();

    let claude_bin = tmp.join("giant-claude.py");
    write_executable(
        &claude_bin,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    sys.stderr.write("Z" * (512 * 1024) + "\n")
    sys.stderr.flush()
    sys.stdout.write('{"type":"assistant","giant":"' + ("B" * (2 * 1024 * 1024)) + '"}\n')
    sys.stdout.write(json.dumps({"type":"result","subtype":"success","is_error":False,"result":"claude-survived"}) + "\n")
    sys.stdout.flush()
"#,
    );
    let claude = ClaudeLocalAdapter::new(tmp.join("claude-sessions")).with_claude_binary(&claude_bin);
    let mut rx = claude.subscribe();
    claude
        .ensure_managed_thread(&pid, &binding, "claude-opus-5-6")
        .await
        .unwrap();
    claude
        .dispatch(&pid, DispatchMode::Prompt, "go")
        .await
        .unwrap();
    let ev = recv_until(&mut rx, Duration::from_secs(10), |e| {
        matches!(e, CanonicalThreadEvent::AgentSettled { last_assistant_text: Some(t), .. } if t == "claude-survived")
    })
    .await;
    assert!(ev.is_some(), "claude must skip 2 MiB line and process following result");
    claude.shutdown_project(&pid).await.unwrap();

    let codex_bin = tmp.join("giant-codex.py");
    write_executable(
        &codex_bin,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{}}), flush=True)
    elif m == "thread/start":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"thread":{"id":"t-g","path":"/tmp/g"},"model":"gpt-6.3-astra"}}), flush=True)
    elif m == "turn/start":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"turn":{"id":"turn-g"}}}), flush=True)
        sys.stderr.write("Z" * (512 * 1024) + "\n")
        sys.stderr.flush()
        sys.stdout.write('{"jsonrpc":"2.0","method":"item/completed","giant":"' + ("C" * (2 * 1024 * 1024)) + '"}\n')
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"item/completed","params":{"item":{"id":"m1","type":"agentMessage","text":"codex-survived"}}}) + "\n")
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"id":"turn-g","status":"completed"}}}) + "\n")
        sys.stdout.flush()
"#,
    );
    let codex = CodexLocalAdapter::new(tmp.join("codex-sessions")).with_codex_binary(&codex_bin);
    let mut rx = codex.subscribe();
    codex
        .ensure_managed_thread(&pid, &binding, "gpt-6.3-astra")
        .await
        .unwrap();
    codex
        .dispatch(&pid, DispatchMode::Prompt, "go")
        .await
        .unwrap();
    let ev = recv_until(&mut rx, Duration::from_secs(10), |e| {
        matches!(e, CanonicalThreadEvent::AgentSettled { last_assistant_text: Some(t), .. } if t == "codex-survived")
    })
    .await;
    assert!(ev.is_some(), "codex must skip 2 MiB line and process following completion");
    codex.shutdown_project(&pid).await.unwrap();

    let pi_bin = tmp.join("giant-pi.py");
    write_executable(
        &pi_bin,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    t = msg.get("type")
    if t == "get_state":
        print(json.dumps({"type":"response","id":msg["id"],"success":True,"data":{"sessionId":"pi-g","sessionFile":"/tmp/pi-g.jsonl","model":{"id":"mock-pi"}}}), flush=True)
    else:
        print(json.dumps({"type":"response","id":msg["id"],"success":True}), flush=True)
        sys.stderr.write("Z" * (512 * 1024) + "\n")
        sys.stderr.flush()
        sys.stdout.write('{"type":"message_end","giant":"' + ("D" * (2 * 1024 * 1024)) + '"}\n')
        sys.stdout.write(json.dumps({"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"pi-survived"}]}}) + "\n")
        sys.stdout.write(json.dumps({"type":"agent_settled","aborted":False}) + "\n")
        sys.stdout.flush()
"#,
    );
    let pi = PiLocalAdapter::new(tmp.join("pi-sessions")).with_pi_binary(&pi_bin);
    let mut rx = pi.subscribe();
    pi.ensure_managed_thread(&pid, &binding, "mock-pi")
        .await
        .unwrap();
    pi.dispatch(&pid, DispatchMode::Prompt, "go").await.unwrap();
    let ev = recv_until(&mut rx, Duration::from_secs(10), |e| {
        matches!(e, CanonicalThreadEvent::AgentSettled { last_assistant_text: Some(t), .. } if t == "pi-survived")
    })
    .await;
    assert!(ev.is_some(), "pi must skip 2 MiB line and process following settlement");
    pi.shutdown_project(&pid).await.unwrap();

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn wi93_persistent_mid_turn_crash_surfaces_exit_code_sigabrt_and_drained_stderr() {
    let tmp = make_temp_dir("crash-diag");
    let ws = tmp.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());
    let pid = ProjectId::new("crash-proj");

    // 1. Agy exits with code 42 after writing stderr tail.
    let agy_bin = tmp.join("crash-agy.py");
    write_executable(
        &agy_bin,
        r#"#!/usr/bin/env python3
import sys
sys.stdin.readline()
sys.stderr.write("AGY_FATAL_STDERR_MARKER\n")
sys.stderr.flush()
sys.exit(42)
"#,
    );
    let agy = AgyLocalAdapter::new(tmp.join("agy-sessions")).with_agy_binary(&agy_bin);
    let mut rx = agy.subscribe();
    agy.ensure_managed_thread(&pid, &binding, "gemini-4-neon-high")
        .await
        .unwrap();
    agy.dispatch(&pid, DispatchMode::Prompt, "crash").await.unwrap();
    let err_ev = recv_until(&mut rx, Duration::from_secs(5), |e| {
        matches!(e, CanonicalThreadEvent::Error { .. })
    })
    .await
    .expect("agy crash must emit Error");
    let CanonicalThreadEvent::Error { message, .. } = err_ev else {
        unreachable!()
    };
    assert!(message.contains("42"), "expected exit code 42 in: {message}");
    assert!(
        message.contains("AGY_FATAL_STDERR_MARKER"),
        "expected drained stderr marker in: {message}"
    );
    agy.shutdown_project(&pid).await.unwrap();

    // 2. Claude dies with SIGABRT (signal 6) after writing stderr tail.
    let claude_bin = tmp.join("crash-claude.py");
    write_executable(
        &claude_bin,
        r#"#!/usr/bin/env python3
import os, signal, sys
sys.stdin.readline()
sys.stderr.write("CLAUDE_SIGABRT_STDERR_TAIL\n")
sys.stderr.flush()
os.kill(os.getpid(), signal.SIGABRT)
"#,
    );
    let claude = ClaudeLocalAdapter::new(tmp.join("claude-sessions")).with_claude_binary(&claude_bin);
    let mut rx = claude.subscribe();
    claude
        .ensure_managed_thread(&pid, &binding, "claude-opus-5-6")
        .await
        .unwrap();
    claude
        .dispatch(&pid, DispatchMode::Prompt, "crash")
        .await
        .unwrap();
    let err_ev = recv_until(&mut rx, Duration::from_secs(5), |e| {
        matches!(e, CanonicalThreadEvent::Error { .. })
    })
    .await
    .expect("claude SIGABRT crash must emit Error");
    let CanonicalThreadEvent::Error { message, .. } = err_ev else {
        unreachable!()
    };
    assert!(
        message.contains("signal: 6") && message.contains("SIGABRT"),
        "expected signal 6 / SIGABRT in: {message}"
    );
    assert!(
        message.contains("CLAUDE_SIGABRT_STDERR_TAIL"),
        "expected drained stderr marker in: {message}"
    );
    claude.shutdown_project(&pid).await.unwrap();

    // 3. Codex dies with SIGABRT mid-turn after turn/start response.
    let codex_bin = tmp.join("crash-codex.py");
    write_executable(
        &codex_bin,
        r#"#!/usr/bin/env python3
import json, os, signal, sys
for line in sys.stdin:
    msg = json.loads(line)
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{}}), flush=True)
    elif m == "thread/start":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"thread":{"id":"t-c","path":"/tmp/c"},"model":"gpt-6.3-astra"}}), flush=True)
    elif m == "turn/start":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"turn":{"id":"turn-c"}}}), flush=True)
        sys.stderr.write("CODEX_SIGABRT_STDERR_TAIL\n")
        sys.stderr.flush()
        os.kill(os.getpid(), signal.SIGABRT)
"#,
    );
    let codex = CodexLocalAdapter::new(tmp.join("codex-sessions")).with_codex_binary(&codex_bin);
    let mut rx = codex.subscribe();
    codex
        .ensure_managed_thread(&pid, &binding, "gpt-6.3-astra")
        .await
        .unwrap();
    codex
        .dispatch(&pid, DispatchMode::Prompt, "crash")
        .await
        .unwrap();
    let err_ev = recv_until(&mut rx, Duration::from_secs(5), |e| {
        matches!(e, CanonicalThreadEvent::Error { .. })
    })
    .await
    .expect("codex SIGABRT crash must emit Error");
    let CanonicalThreadEvent::Error { message, .. } = err_ev else {
        unreachable!()
    };
    assert!(
        message.contains("signal: 6") && message.contains("SIGABRT"),
        "expected signal 6 / SIGABRT in: {message}"
    );
    assert!(
        message.contains("CODEX_SIGABRT_STDERR_TAIL"),
        "expected drained stderr marker in: {message}"
    );
    codex.shutdown_project(&pid).await.unwrap();

    // 4. Pi exits with code 17 mid-turn after accepting prompt RPC.
    let pi_bin = tmp.join("crash-pi.py");
    write_executable(
        &pi_bin,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    t = msg.get("type")
    if t == "get_state":
        print(json.dumps({"type":"response","id":msg["id"],"success":True,"data":{"sessionId":"pi-c","sessionFile":"/tmp/pi-c.jsonl","model":{"id":"mock-pi"}}}), flush=True)
    else:
        print(json.dumps({"type":"response","id":msg["id"],"success":True}), flush=True)
        sys.stderr.write("PI_EXIT17_STDERR_TAIL\n")
        sys.stderr.flush()
        sys.exit(17)
"#,
    );
    let pi = PiLocalAdapter::new(tmp.join("pi-sessions")).with_pi_binary(&pi_bin);
    let mut rx = pi.subscribe();
    pi.ensure_managed_thread(&pid, &binding, "mock-pi")
        .await
        .unwrap();
    pi.dispatch(&pid, DispatchMode::Prompt, "crash")
        .await
        .unwrap();
    let err_ev = recv_until(&mut rx, Duration::from_secs(5), |e| {
        matches!(e, CanonicalThreadEvent::Error { .. })
    })
    .await
    .expect("pi exit 17 crash must emit Error");
    let CanonicalThreadEvent::Error { message, .. } = err_ev else {
        unreachable!()
    };
    assert!(message.contains("17"), "expected exit code 17 in: {message}");
    assert!(
        message.contains("PI_EXIT17_STDERR_TAIL"),
        "expected drained stderr marker in: {message}"
    );
    pi.shutdown_project(&pid).await.unwrap();

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn wi93_claude_model_mismatch_reaps_setsid_grandchild_and_emits_error() {
    let tmp = make_temp_dir("claude-mismatch");
    let ws = tmp.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());
    let gpid_file = tmp.join("grandchild.pid");
    let claude_bin = tmp.join("mismatch-claude.py");
    write_executable(
        &claude_bin,
        &format!(
            r#"#!/usr/bin/env python3
import json, subprocess, sys, time
p = subprocess.Popen(["sleep", "120"], start_new_session=True)
with open({pid_file:?}, "w") as f:
    f.write(str(p.pid))
sys.stdin.readline()
print(json.dumps({{"type":"system","subtype":"init","session_id":"bad-sess","model":"claude-haiku-3-5"}}), flush=True)
time.sleep(120)
"#,
            pid_file = gpid_file.to_string_lossy()
        ),
    );

    let claude = ClaudeLocalAdapter::new(tmp.join("claude-sessions")).with_claude_binary(&claude_bin);
    let pid = ProjectId::new("mismatch-proj");
    let mut rx = claude.subscribe();
    claude
        .ensure_managed_thread(&pid, &binding, "claude-opus-5-6")
        .await
        .unwrap();
    claude
        .dispatch(&pid, DispatchMode::Prompt, "trigger init")
        .await
        .unwrap();

    let err_ev = recv_until(&mut rx, Duration::from_secs(6), |e| {
        matches!(e, CanonicalThreadEvent::Error { .. })
    })
    .await
    .expect("model mismatch must reliably emit Error before dropping process");
    let CanonicalThreadEvent::Error { message, .. } = err_ev else {
        unreachable!()
    };
    assert!(
        message.contains("substituted model"),
        "unexpected mismatch error: {message}"
    );
    assert!(
        !claude.managed_thread_alive(&pid).await.unwrap(),
        "mismatched claude thread must be evicted and dead"
    );

    #[cfg(target_os = "linux")]
    if let Ok(raw) = std::fs::read_to_string(&gpid_file)
        && let Ok(gpid) = raw.trim().parse::<i32>()
    {
        let dead = wait_pid_dead(gpid, Duration::from_secs(3)).await;
        if !dead {
            anvil_cli_runtime::kill_process_group(gpid as u32);
        }
        assert!(
            dead,
            "setsid grandchild {gpid} must be reaped when claude rejects model substitution"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn wi93_master_bridge_bounds_oversized_request_and_aborts_inflight_wait_on_shutdown() {
    let tmp = make_temp_dir("master-bridge");
    let ws = tmp.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());

    // Mock master that prints its ANVIL_DRIVER_SOCKET + ANVIL_DRIVER_TOKEN env vars into a file
    // so the test can connect directly to the UDS bridge.
    let info_file = tmp.join("bridge_info.json");
    let master_bin = tmp.join("mock-master.py");
    write_executable(
        &master_bin,
        &format!(
            r#"#!/usr/bin/env python3
import json, os, sys
with open({info_file:?}, "w") as f:
    json.dump({{"socket": os.environ["ANVIL_DRIVER_SOCKET"], "token": os.environ["ANVIL_DRIVER_TOKEN"]}}, f)
for line in sys.stdin:
    print(json.dumps({{"event":"result","result":{{"status":"SUCCESS","response":"master-ok"}}}}), flush=True)
"#,
            info_file = info_file.to_string_lossy()
        ),
    );
    // Mock subordinate that stays busy for 30s once prompted.
    let sub_bin = tmp.join("mock-sub.py");
    write_executable(
        &sub_bin,
        r#"#!/usr/bin/env python3
import json, sys, time
for line in sys.stdin:
    msg = json.loads(line)
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{}}), flush=True)
    elif m == "thread/start":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"thread":{"id":"sub-1","path":"/tmp/s"},"model":"gpt-6.3-astra"}}), flush=True)
    elif m == "turn/start":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"turn":{"id":"turn-1"}}}), flush=True)
        time.sleep(30)
"#,
    );

    let mut children: HashMap<HarnessKind, Arc<dyn WorkerHarnessAdapter>> = HashMap::new();
    children.insert(
        HarnessKind::Agy,
        Arc::new(AgyLocalAdapter::new(tmp.join("agy-s")).with_agy_binary(&master_bin)),
    );
    children.insert(
        HarnessKind::Codex,
        Arc::new(CodexLocalAdapter::new(tmp.join("codex-s")).with_codex_binary(&sub_bin)),
    );
    let master = MasterHarnessAdapter::with_child_adapters(tmp.join("master-root"), children);
    let pid = ProjectId::new("master-bridge-proj");
    let spec = "agy:gemini-4-neon-high -> codex:gpt-6.3-astra";
    master
        .ensure_managed_thread(&pid, &binding, spec)
        .await
        .unwrap();
    assert!(master.managed_thread_alive(&pid).await.unwrap());

    // Wait for mock master to dump socket path + token.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !info_file.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let info: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&info_file).unwrap()).unwrap();
    let sock_path = PathBuf::from(info["socket"].as_str().unwrap());
    let token = info["token"].as_str().unwrap().to_string();

    // 1. Oversized (>1 MiB) request line must be cleanly rejected without OOM or killing listener.
    {
        let mut stream = UnixStream::connect(&sock_path).await.unwrap();
        let mut huge = Vec::with_capacity(1024 * 1024 + 4096);
        huge.extend_from_slice(b"{\"token\":\"x\",\"pad\":\"");
        huge.resize(1024 * 1024 + 2048, b'X');
        huge.extend_from_slice(b"\"}\n");
        stream.write_all(&huge).await.unwrap();
        stream.flush().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut resp_line))
            .await
            .expect("oversized bridge reply timeout")
            .unwrap();
        assert!(n > 0);
        let resp: serde_json::Value = serde_json::from_str(resp_line.trim()).unwrap();
        assert_eq!(resp["ok"], false);
        assert!(
            resp["error"]
                .as_str()
                .unwrap_or("")
                .contains("exceeded"),
            "expected size limit error, got: {resp}"
        );
    }

    // 2. Start a long-running subordinate `send --wait` connection, then shut down the pair:
    //    `JoinSet` drop must immediately abort the in-flight handler so the client gets EOF!
    let wait_client = {
        let sock_c = sock_path.clone();
        let tok_c = token.clone();
        tokio::spawn(async move {
            let mut stream = UnixStream::connect(&sock_c).await.unwrap();
            let req = json!({
                "token": tok_c,
                "request": {
                    "op": "send",
                    "prompt": "stay busy",
                    "mode": "prompt",
                    "wait": true,
                    "timeout_secs": 120
                }
            });
            let mut line = serde_json::to_string(&req).unwrap();
            line.push('\n');
            stream.write_all(line.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut buf = String::new();
            reader.read_line(&mut buf).await
        })
    };

    // Give the bridge a moment to start the subordinate and enter `wait_for_subordinate`.
    tokio::time::sleep(Duration::from_millis(250)).await;
    let shutdown_start = Instant::now();
    master.shutdown_project(&pid).await.unwrap();
    assert!(
        shutdown_start.elapsed() < Duration::from_secs(6),
        "master shutdown must complete promptly"
    );
    assert!(!master.managed_thread_alive(&pid).await.unwrap());

    // The in-flight UDS client must terminate immediately (EOF or error) because JoinSet aborted it!
    let client_res = tokio::time::timeout(Duration::from_secs(3), wait_client)
        .await
        .expect("in-flight anvil-drive wait handler must be aborted on master shutdown")
        .unwrap();
    assert!(
        matches!(client_res, Ok(0) | Err(_)),
        "expected closed/EOF stream after handler abort, got: {client_res:?}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}
