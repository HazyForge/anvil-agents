use anvil_projects::WorkspaceBinding;
use anvil_workers::WorkerHarnessAdapter;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

pub async fn reject_partial_answers(
    make: impl Fn(&std::path::Path, &std::path::Path) -> Box<dyn WorkerHarnessAdapter>,
    model: &str,
    partial: serde_json::Value,
    terminal: serde_json::Value,
) {
    let dir = std::env::temp_dir().join(format!("consult-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("mock");
    let binding = WorkspaceBinding::local(dir.to_string_lossy().to_string());
    let adapter = make(&dir, &bin);
    for (suffix, success) in [
        ("exit 0".to_string(), false),
        ("exit 7".to_string(), false),
        (format!("echo '{terminal}'\nexit 7"), false),
        (format!("echo '{terminal}'\nexit 0"), true),
        (
            format!("touch '{}/ready'\nexec sleep 120", dir.display()),
            false,
        ),
    ] {
        std::fs::write(&bin, format!("#!/bin/sh\necho '{partial}'\n{suffix}\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let consult = adapter.consult_side_thread(&binding, model, "read only");
        if suffix.contains("sleep") {
            let advance = async {
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while !dir.join("ready").exists() {
                    assert!(std::time::Instant::now() < deadline);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(65)).await;
                tokio::time::resume();
            };
            let (result, ()) = tokio::join!(consult, advance);
            assert!(result.unwrap_err().to_string().contains("timed out"));
        } else {
            let result = consult.await;
            assert_eq!(result.is_ok(), success, "{suffix}: {result:?}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}
