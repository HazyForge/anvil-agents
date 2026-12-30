use anvil_projects::{ProjectId, WorkspaceBinding};
use anvil_workers::{CanonicalThreadEvent, DispatchMode, WorkerHarnessAdapter};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

pub async fn race_settlement(
    make: impl Fn(&std::path::Path, &std::path::Path) -> Box<dyn WorkerHarnessAdapter>,
    model: &str,
    terminal: serde_json::Value,
) {
    let dir = std::env::temp_dir().join(format!("queue-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("mock");
    std::fs::write(
        &bin,
        format!(
            r#"#!/usr/bin/env python3
import json, sys, pathlib
log = pathlib.Path(__file__).with_name("turns")
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get("method")
    if method:
        if "id" not in msg:
            continue
        result = dict(thread=dict(id="thread"), model="{model}", turn=dict(id="turn"))
        print(json.dumps(dict(jsonrpc="2.0", id=msg["id"], result=result)), flush=True)
        if method != "turn/start":
            continue
    with log.open("a") as f:
        f.write(line)
    print('{terminal}', flush=True)
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let binding = WorkspaceBinding::local(dir.to_string_lossy().to_string());
    let adapter = make(&dir, &bin);
    let pid = ProjectId::new("race");
    adapter
        .ensure_managed_thread(&pid, &binding, model)
        .await
        .unwrap();
    let mut rx = adapter.subscribe();
    adapter
        .dispatch(&pid, DispatchMode::Prompt, "first")
        .await
        .unwrap();
    for i in 0..32 {
        tokio::task::yield_now().await;
        adapter
            .dispatch(&pid, DispatchMode::FollowUp, &format!("next-{i}"))
            .await
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                rx.recv().await.unwrap(),
                CanonicalThreadEvent::AgentSettled { .. }
            ) {
                let snap = adapter.thread_snapshot(&pid).await.unwrap().unwrap();
                if !snap.is_busy {
                    assert_eq!(snap.pending_follow_up, 0);
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("turns"))
            .unwrap()
            .lines()
            .count(),
        33
    );
    adapter.shutdown_project(&pid).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}
