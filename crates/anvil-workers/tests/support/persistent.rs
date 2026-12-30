use anvil_projects::{ProjectId, WorkspaceBinding};
use anvil_workers::{CanonicalThreadEvent, DispatchMode, WorkerHarnessAdapter};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

pub async fn error_stops_queue(
    make: impl Fn(&std::path::Path, &std::path::Path) -> Box<dyn WorkerHarnessAdapter>,
    model: &str,
    partial: serde_json::Value,
    failure: serde_json::Value,
) {
    let dir = std::env::temp_dir().join(format!("persistent-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("mock");
    std::fs::write(
        &bin,
        format!(
            r#"#!/bin/sh
read -r first
echo edited > edit.txt
echo '{partial}'
while [ ! -f release ]; do sleep 0.01; done
echo '{failure}'
while read -r next; do echo "$next" >> unexpected; done
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let binding = WorkspaceBinding::local(dir.to_string_lossy().to_string());
    let adapter = make(&dir, &bin);
    let pid = ProjectId::new("failed-turn");
    let mut rx = adapter.subscribe();
    adapter
        .ensure_managed_thread(&pid, &binding, model)
        .await
        .unwrap();
    adapter
        .dispatch(&pid, DispatchMode::Prompt, "edit")
        .await
        .unwrap();
    assert_eq!(
        adapter
            .dispatch(&pid, DispatchMode::FollowUp, "queued")
            .await
            .unwrap(),
        "queued_follow_up"
    );
    std::fs::write(dir.join("release"), "").unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut narrated = false;
        loop {
            match rx.recv().await.unwrap() {
                CanonicalThreadEvent::AssistantMessage { text, .. } => narrated = text == "edited",
                CanonicalThreadEvent::Error { .. } => {
                    assert!(narrated);
                    break;
                }
                CanonicalThreadEvent::AgentSettled { .. } => panic!("unexpected settlement"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(dir.join("edit.txt").exists());
    assert!(!dir.join("unexpected").exists());
    assert!(
        !adapter
            .thread_snapshot(&pid)
            .await
            .unwrap()
            .unwrap()
            .is_busy
    );
    while let Ok(event) = rx.try_recv() {
        assert!(!matches!(
            event,
            CanonicalThreadEvent::AgentSettled { .. } | CanonicalThreadEvent::TurnStarted { .. }
        ));
    }
    adapter.shutdown_project(&pid).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

pub async fn failed_write_has_no_start(
    make: impl Fn(&std::path::Path, &std::path::Path) -> Box<dyn WorkerHarnessAdapter>,
    model: &str,
) {
    let dir = std::env::temp_dir().join(format!("closed-stdin-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("mock");
    std::fs::write(&bin, "#!/bin/sh\nexec 0<&-\ntouch ready\nexec sleep 30\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let binding = WorkspaceBinding::local(dir.to_string_lossy().to_string());
    let adapter = make(&dir, &bin);
    let pid = ProjectId::new("closed-stdin");
    adapter
        .ensure_managed_thread(&pid, &binding, model)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !dir.join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let mut rx = adapter.subscribe();
    assert!(
        adapter
            .dispatch(&pid, DispatchMode::Prompt, "broken pipe")
            .await
            .is_err()
    );
    assert!(
        !adapter
            .thread_snapshot(&pid)
            .await
            .unwrap()
            .unwrap()
            .is_busy
    );
    while let Ok(event) = rx.try_recv() {
        assert!(!matches!(event, CanonicalThreadEvent::TurnStarted { .. }));
    }
    adapter.shutdown_project(&pid).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}
