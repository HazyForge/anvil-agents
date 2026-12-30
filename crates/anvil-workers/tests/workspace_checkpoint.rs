use std::process::Command;

use anvil_workers::capture_local_workspace_checkpoint;
use uuid::Uuid;

fn run_git(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .args(args)
        .status()
        .expect("spawn git");
    assert!(status.success(), "git {args:?} failed");
}

#[tokio::test]
async fn capture_workspace_checkpoint_pins_git_ref_and_detects_drift() {
    let dir = std::env::temp_dir().join(format!(
        "anvil-worker-cp-test-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");

    run_git(&dir, &["init", "-b", "main"]);
    run_git(&dir, &["config", "user.email", "test@anvil.local"]);
    run_git(&dir, &["config", "user.name", "Anvil Test"]);

    std::fs::write(dir.join("README.md"), "# Checkpoint Demo\n").expect("write readme");
    run_git(&dir, &["add", "README.md"]);
    run_git(&dir, &["commit", "-m", "initial commit"]);

    // Modify tracked file without committing (dirty working tree)
    std::fs::write(dir.join("README.md"), "# Checkpoint Demo\nWork in progress\n")
        .expect("modify readme");

    let path_str = dir.to_string_lossy().to_string();
    let cp1 = capture_local_workspace_checkpoint(&path_str, "cp-test-001")
        .await
        .expect("capture checkpoint 1");
    assert!(cp1.git_head.is_some());
    assert!(
        cp1.git_checkpoint_ref
            .as_deref()
            .is_some_and(|r| r.contains("refs/anvil/checkpoints/cp-test-001"))
    );
    assert!(cp1.dirty_files.iter().any(|f| f.contains("README.md")));
    assert!(!cp1.fingerprint.is_empty());

    // Capturing again on unchanged working tree yields identical fingerprint
    let cp1_repeat = capture_local_workspace_checkpoint(&path_str, "cp-test-002")
        .await
        .expect("capture checkpoint repeat");
    assert_eq!(cp1.fingerprint, cp1_repeat.fingerprint);

    // Mutating the workspace produces a different fingerprint (drift detection)
    std::fs::write(
        dir.join("README.md"),
        "# Checkpoint Demo\nFurther edits made\n",
    )
    .expect("modify readme again");
    let cp2 = capture_local_workspace_checkpoint(&path_str, "cp-test-003")
        .await
        .expect("capture checkpoint 2");
    assert_ne!(cp1.fingerprint, cp2.fingerprint);

    // Verify non-destructive capture kept the working tree intact
    let body = std::fs::read_to_string(dir.join("README.md")).expect("read readme");
    assert!(body.contains("Further edits made"));

    use anvil_workers::workspace::{
        CheckpointRefs, manage_checkpoint_refs, verify_local_checkpoint_ref,
    };
    let expired = cp1.git_checkpoint_ref.unwrap();
    let retained = cp1_repeat.git_checkpoint_ref.unwrap();
    let orphan = cp2.git_checkpoint_ref.unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(90000);
    std::fs::File::open(dir.join(".git").join(&orphan))
        .unwrap()
        .set_modified(old)
        .unwrap();
    manage_checkpoint_refs(
        &path_str,
        CheckpointRefs::Prune {
            expired: [expired.clone(), retained.clone()].into(),
            retained: [retained.clone()].into(),
        },
    )
    .await
    .unwrap();
    assert!(
        !verify_local_checkpoint_ref(&path_str, &expired)
            .await
            .unwrap()
    );
    assert!(
        !verify_local_checkpoint_ref(&path_str, &orphan)
            .await
            .unwrap()
    );
    assert!(
        verify_local_checkpoint_ref(&path_str, &retained)
            .await
            .unwrap()
    );
    assert!(
        !verify_local_checkpoint_ref(&path_str, &format!("{retained}^"))
            .await
            .unwrap()
    );

    let _ = std::fs::remove_dir_all(&dir);
}
