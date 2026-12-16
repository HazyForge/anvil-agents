use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    println!("cargo:rerun-if-env-changed=ANVIL_BUILD_GIT_SHA");
    println!("cargo:rerun-if-env-changed=ANVIL_BUILD_GIT_DIRTY");
    println!("cargo:rerun-if-env-changed=ANVIL_BUILD_EPOCH_SECS");
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    if let Ok(head) = std::fs::read_to_string("../../.git/HEAD")
        && let Some(ref_path) = head.trim().strip_prefix("ref: ")
    {
        println!("cargo:rerun-if-changed=../../.git/{ref_path}");
    }

    let git_sha = std::env::var("ANVIL_BUILD_GIT_SHA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["rev-parse", "--short=12", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_string());

    let git_dirty = std::env::var("ANVIL_BUILD_GIT_DIRTY")
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or_else(|| {
            Command::new("git")
                .args(["status", "--porcelain", "--untracked-files=no"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .is_some_and(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        });

    let epoch_secs = std::env::var("ANVIL_BUILD_EPOCH_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        });

    let target = std::env::var("TARGET").unwrap_or_else(|_| {
        format!("{}-unknown-{}", std::env::consts::ARCH, std::env::consts::OS)
    });

    println!("cargo:rustc-env=ANVIL_BUILD_GIT_SHA={git_sha}");
    println!(
        "cargo:rustc-env=ANVIL_BUILD_GIT_DIRTY={}",
        if git_dirty { "1" } else { "0" }
    );
    println!("cargo:rustc-env=ANVIL_BUILD_EPOCH_SECS={epoch_secs}");
    println!("cargo:rustc-env=ANVIL_BUILD_TARGET={target}");
}
