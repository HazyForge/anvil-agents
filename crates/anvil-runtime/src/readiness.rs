//! Build environment & offline/yanked dependency readiness checks (AA-014).
//!
//! Provides one canonical pre-dispatch verification and cache-preparation module for:
//! - Discovering required project toolchains from workspace manifests and validating against a
//!   target node's probed `NodePlatform` (returning actionable per-OS remediation steps).
//! - Inspecting `Cargo.lock` against `$CARGO_HOME/registry/cache` & `<repo>/vendor` to detect
//!   missing offline crates and yanked crate versions in local Cargo registry index caches.
//! - Checksum-verified (`SHA-256`) delta dependency cache preparation without duplicating
//!   already-cached valid archives or installing unnecessary tools across nodes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anvil_protocol::NodePlatform;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// One locked dependency entry parsed from `Cargo.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedCrate {
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
}

/// Structured readiness report for building a workspace on a specific target node (AA-014).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceReadinessReport {
    pub ready: bool,
    #[serde(default)]
    pub required_toolchains: Vec<String>,
    #[serde(default)]
    pub missing_toolchains: Vec<String>,
    #[serde(default)]
    pub missing_offline_crates: Vec<String>,
    #[serde(default)]
    pub yanked_crates: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub remediations: Vec<String>,
}

/// Summary produced after checksum-verified delta preparation of Cargo `.crate` archives.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedCacheSyncSummary {
    pub copied_crates: Vec<String>,
    pub skipped_existing: Vec<String>,
    pub missing_in_source: Vec<String>,
    pub checksum_failures: Vec<String>,
}

/// Compute lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Inspect workspace manifests, target node toolchains, and (for Rust repos) offline crate cache +
/// yanked dependency status before dispatching a build (AA-014).
pub fn inspect_workspace_readiness(
    repo_dir: &Path,
    node_platform: &NodePlatform,
    cargo_home_override: Option<&Path>,
    check_offline_crates: bool,
) -> WorkspaceReadinessReport {
    let required_toolchains = anvil_workers::workspace_sync::detect_workspace_manifest_toolchains(repo_dir);
    let mut missing_toolchains = Vec::new();
    let mut missing_offline_crates = Vec::new();
    let mut yanked_crates = Vec::new();
    let mut warnings = Vec::new();
    let mut remediations = Vec::new();

    for tool in &required_toolchains {
        if !node_platform.has_capability(tool)
            && !node_platform
                .toolchains
                .iter()
                .any(|t| t.name.eq_ignore_ascii_case(tool))
        {
            missing_toolchains.push(tool.clone());
            remediations.push(remediation_for_missing_tool(tool, node_platform));
        }
    }

    // Rust offline cache & yanked crate inspection via `Cargo.lock`
    let cargo_lock_path = repo_dir.join("Cargo.lock");
    if cargo_lock_path.is_file()
        && let Ok(lock_content) = std::fs::read_to_string(&cargo_lock_path)
    {
        let packages = parse_cargo_lock_packages(&lock_content);
        let cargo_home = cargo_home_override
            .map(PathBuf::from)
            .or_else(default_cargo_home);
        let vendor_dir = repo_dir.join("vendor");
        let has_vendor = vendor_dir.is_dir();

        for pkg in &packages {
            let is_crates_io = pkg
                .source
                .as_deref()
                .is_some_and(|s| s.starts_with("registry+"));
            if !is_crates_io {
                continue;
            }
            let slug = format!("{}-{}", pkg.name, pkg.version);

            if let Some(ref ch) = cargo_home
                && check_cargo_index_yanked(ch, &pkg.name, &pkg.version)
            {
                yanked_crates.push(format!("{} {}", pkg.name, pkg.version));
            }

            if check_offline_crates {
                let vendored = has_vendor
                    && (vendor_dir.join(&slug).is_dir() || vendor_dir.join(&pkg.name).is_dir());
                let cached = cargo_home
                    .as_deref()
                    .is_some_and(|ch| find_cached_crate_archive(ch, &slug).is_some());
                if !vendored && !cached {
                    missing_offline_crates.push(format!("{} {}", pkg.name, pkg.version));
                }
            }
        }

        if !yanked_crates.is_empty() {
            warnings.push(format!(
                "Yanked crate version(s) detected in Cargo.lock: {}",
                yanked_crates.join(", ")
            ));
            remediations.push(format!(
                "Upgrade yanked crate(s) ({}) to verified non-yanked versions in Cargo.toml/Cargo.lock before offline builds.",
                yanked_crates.join(", ")
            ));
        }

        if !missing_offline_crates.is_empty() {
            let preview: Vec<_> = missing_offline_crates.iter().take(6).cloned().collect();
            let extra = missing_offline_crates.len().saturating_sub(preview.len());
            let suffix = if extra > 0 {
                format!(" (+{extra} more)")
            } else {
                String::new()
            };
            warnings.push(format!(
                "Missing {} offline Cargo crate(s) in local cache/vendor: {}{}",
                missing_offline_crates.len(),
                preview.join(", "),
                suffix
            ));
            remediations.push(
                "Populate only the missing .crate archives via checksum-verified cache sync (`prepare_verified_cargo_crate_cache`) or `cargo fetch` on a connected host."
                    .to_string(),
            );
        }
    }

    let ready = missing_toolchains.is_empty()
        && yanked_crates.is_empty()
        && (!check_offline_crates || missing_offline_crates.is_empty());

    WorkspaceReadinessReport {
        ready,
        required_toolchains,
        missing_toolchains,
        missing_offline_crates,
        yanked_crates,
        warnings,
        remediations,
    }
}

/// Generate a crisp, host-appropriate remediation hint for a missing build toolchain (AA-014).
pub fn remediation_for_missing_tool(tool: &str, platform: &NodePlatform) -> String {
    let is_arch = platform.has_capability("archlinux");
    let is_ubuntu_or_debian =
        platform.has_capability("ubuntu") || platform.has_capability("debian");
    let is_macos = platform.os.eq_ignore_ascii_case("macos");

    match tool.to_ascii_lowercase().as_str() {
        "python" | "python3" => {
            if is_arch {
                "Install Python on Arch (`sudo pacman -S --needed python`) or route Python tasks/scripts to a host with Python (or use `bash`/`sh`).".to_string()
            } else if is_ubuntu_or_debian {
                "Install Python on Ubuntu/Debian (`sudo apt-get install -y python3`) or route to another capable node.".to_string()
            } else if is_macos {
                "Install Python on macOS (`brew install python`) or route to another capable node.".to_string()
            } else {
                "Install `python3` on the target host or route this workload to a node advertising `python`.".to_string()
            }
        }
        "rust" | "cargo" => {
            "Install Rust via rustup (`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`) or route to a node advertising `rust`.".to_string()
        }
        "node" | "npm" => {
            if is_arch {
                "Install Node.js on Arch (`sudo pacman -S --needed nodejs npm`) or route to a node advertising `node`.".to_string()
            } else {
                "Install Node.js/npm on the target host or route to a node advertising `node`.".to_string()
            }
        }
        "go" => "Install Go (`go`) on the target host or route to a node advertising `go`.".to_string(),
        other => format!(
            "Install required toolchain `{other}` on target host or route this workload to a capable cluster node."
        ),
    }
}

/// Parse `[[package]]` entries from a `Cargo.lock` document (v3/v4 TOML format).
pub fn parse_cargo_lock_packages(content: &str) -> Vec<LockedCrate> {
    let mut out = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur_version: Option<String> = None;
    let mut cur_source: Option<String> = None;
    let mut cur_checksum: Option<String> = None;

    let flush = |out: &mut Vec<LockedCrate>,
                 name: &mut Option<String>,
                 version: &mut Option<String>,
                 source: &mut Option<String>,
                 checksum: &mut Option<String>| {
        if let (Some(n), Some(v)) = (name.take(), version.take()) {
            out.push(LockedCrate {
                name: n,
                version: v,
                source: source.take(),
                checksum: checksum.take(),
            });
        } else {
            *source = None;
            *checksum = None;
        }
    };

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line == "[[package]]" {
            flush(
                &mut out,
                &mut cur_name,
                &mut cur_version,
                &mut cur_source,
                &mut cur_checksum,
            );
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').to_string();
            match key {
                "name" => cur_name = Some(val),
                "version" => cur_version = Some(val),
                "source" => cur_source = Some(val),
                "checksum" => cur_checksum = Some(val),
                _ => {}
            }
        }
    }
    flush(
        &mut out,
        &mut cur_name,
        &mut cur_version,
        &mut cur_source,
        &mut cur_checksum,
    );
    out
}

/// Check local Cargo registry index cache (`.cache/<prefix>/<crate>` or plain `<prefix>/<crate>`)
/// to detect whether `(name, version)` is marked `"yanked":true` (AA-014).
pub fn check_cargo_index_yanked(cargo_home: &Path, name: &str, version: &str) -> bool {
    let index_root = cargo_home.join("registry/index");
    let Ok(entries) = std::fs::read_dir(&index_root) else {
        return false;
    };
    let rel = cargo_index_rel_path(name);
    for entry in entries.flatten() {
        let idx_dir = entry.path();
        if !idx_dir.is_dir() {
            continue;
        }
        for candidate in [idx_dir.join(".cache").join(&rel), idx_dir.join(&rel)] {
            if let Ok(bytes) = std::fs::read(&candidate)
                && index_blob_marks_yanked(&bytes, version)
            {
                return true;
            }
        }
    }
    false
}

/// Inspect raw bytes from a Cargo sparse index `.cache` file or plain JSONL index file to determine
/// if `version` is marked `"yanked":true`.
pub fn index_blob_marks_yanked(bytes: &[u8], version: &str) -> bool {
    // Cargo sparse `.cache` files store NUL-separated version + JSON chunks; plain git index files
    // store newline-separated JSON objects. Splitting on both `\n` and `\0` cleanly parses both!
    let text = String::from_utf8_lossy(bytes);
    for segment in text.split(['\n', '\0']) {
        let trimmed = segment.trim();
        if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
            && val.get("vers").and_then(|v| v.as_str()) == Some(version)
            && val.get("yanked").and_then(|v| v.as_bool()) == Some(true)
        {
            return true;
        }
    }
    false
}

/// Copy ONLY missing `.crate` archives from `source_cache_dir` to `target_cache_dir`, verifying
/// every copied archive's SHA-256 against `Cargo.lock`'s `checksum` (preventing both corrupted
/// cache poisoning and unnecessary duplication across nodes; AA-014).
pub fn prepare_verified_cargo_crate_cache(
    source_cache_dir: &Path,
    target_cache_dir: &Path,
    packages: &[LockedCrate],
) -> std::io::Result<VerifiedCacheSyncSummary> {
    std::fs::create_dir_all(target_cache_dir)?;
    let mut summary = VerifiedCacheSyncSummary::default();
    let mut seen = BTreeSet::new();

    for pkg in packages {
        if !pkg
            .source
            .as_deref()
            .is_some_and(|s| s.starts_with("registry+"))
        {
            continue;
        }
        let filename = format!("{}-{}.crate", pkg.name, pkg.version);
        if !seen.insert(filename.clone()) {
            continue;
        }
        let dst = target_cache_dir.join(&filename);
        if dst.is_file() {
            if let Some(ref expected) = pkg.checksum {
                let bytes = std::fs::read(&dst)?;
                if sha256_hex(&bytes).eq_ignore_ascii_case(expected) {
                    summary.skipped_existing.push(filename);
                    continue;
                }
            } else {
                summary.skipped_existing.push(filename);
                continue;
            }
        }

        let src = source_cache_dir.join(&filename);
        if !src.is_file() {
            summary.missing_in_source.push(filename);
            continue;
        }
        let bytes = std::fs::read(&src)?;
        if let Some(ref expected) = pkg.checksum {
            let actual = sha256_hex(&bytes);
            if !actual.eq_ignore_ascii_case(expected) {
                summary.checksum_failures.push(format!(
                    "{filename}: expected sha256 {expected}, got {actual}"
                ));
                continue;
            }
        }
        std::fs::write(&dst, &bytes)?;
        summary.copied_crates.push(filename);
    }

    Ok(summary)
}

fn default_cargo_home() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("CARGO_HOME") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".cargo"))
}

fn find_cached_crate_archive(cargo_home: &Path, slug: &str) -> Option<PathBuf> {
    let cache_root = cargo_home.join("registry/cache");
    let entries = std::fs::read_dir(cache_root).ok()?;
    let target_file = format!("{slug}.crate");
    for entry in entries.flatten() {
        let p = entry.path().join(&target_file);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn cargo_index_rel_path(name: &str) -> PathBuf {
    let low = name.to_ascii_lowercase();
    match low.len() {
        0 => PathBuf::new(),
        1 => PathBuf::from("1").join(&low),
        2 => PathBuf::from("2").join(&low),
        3 => PathBuf::from("3").join(&low[..1]).join(&low),
        _ => PathBuf::from(&low[..2]).join(&low[2..4]).join(&low),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn aa014_detects_missing_toolchains_yanked_serde_and_prepares_checksum_verified_cache() {
        let root = std::env::temp_dir().join(format!("anvil-aa014-{}", Uuid::new_v4().simple()));
        let repo = root.join("forgeplan");
        let cargo_home = root.join("cargo-home");
        let src_cache = root.join("src-cache");
        let dst_cache = cargo_home.join("registry/cache/index.crates.io-test");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&src_cache).unwrap();
        std::fs::create_dir_all(&dst_cache).unwrap();

        // Create a Rust + Python manifest repo with a Cargo.lock containing a yanked serde crate
        // and a valid non-yanked crate whose archive is missing from target cache.
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"forgeplan\"\n").unwrap();
        std::fs::write(repo.join("pyproject.toml"), "[project]\nname = \"helper\"\n").unwrap();

        let good_bytes = b"verified-non-yanked-crate-tarball";
        let good_sha = sha256_hex(good_bytes);
        std::fs::write(src_cache.join("anyhow-1.0.95.crate"), good_bytes).unwrap();
        // Corrupt archive for bad-crate to verify checksum rejection
        std::fs::write(src_cache.join("badcrate-0.1.0.crate"), b"tampered-bytes").unwrap();

        std::fs::write(
            repo.join("Cargo.lock"),
            format!(
                r#"version = 3

[[package]]
name = "serde"
version = "1.0.219"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0000000000000000000000000000000000000000000000000000000000000000"

[[package]]
name = "anyhow"
version = "1.0.95"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{good_sha}"

[[package]]
name = "badcrate"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
"#
            ),
        )
        .unwrap();

        // Populate a local sparse index cache entry marking serde 1.0.219 as yanked!
        let serde_index = cargo_home.join("registry/index/index.crates.io-test/.cache/se/rd/serde");
        std::fs::create_dir_all(serde_index.parent().unwrap()).unwrap();
        std::fs::write(
            &serde_index,
            b"\x01\01.0.219\0{\"name\":\"serde\",\"vers\":\"1.0.219\",\"yanked\":true}\01.0.220\0{\"name\":\"serde\",\"vers\":\"1.0.220\",\"yanked\":false}\0",
        )
        .unwrap();

        // Simulate Arch Linux lacking Python
        let arch_platform = NodePlatform {
            os: "linux".into(),
            arch: "x86_64".into(),
            environment: "wsl".into(),
            capabilities: vec!["linux".into(), "wsl".into(), "archlinux".into(), "rust".into()],
            physical_host_id: Some("wsl2-abc".into()),
            physical_host_label: Some("WSL2 Shared VM".into()),
            toolchains: Vec::new(),
            ready_harnesses: Vec::new(),
            sandbox: false,
            sandbox_root: None,
            worker_only: false,
        };

        let report = inspect_workspace_readiness(&repo, &arch_platform, Some(&cargo_home), true);
        assert!(!report.ready);
        assert_eq!(report.missing_toolchains, vec!["python".to_string()]);
        assert_eq!(report.yanked_crates, vec!["serde 1.0.219".to_string()]);
        assert!(report.missing_offline_crates.contains(&"anyhow 1.0.95".to_string()));
        assert!(report.remediations.iter().any(|r| r.contains("pacman -S")));
        assert!(report.remediations.iter().any(|r| r.contains("yanked")));

        // Verify checksum-verified delta cache sync: copies anyhow, rejects tampered badcrate,
        // and skips anyhow on second run without unnecessary duplication!
        let packages = parse_cargo_lock_packages(&std::fs::read_to_string(repo.join("Cargo.lock")).unwrap());
        let sync1 = prepare_verified_cargo_crate_cache(&src_cache, &dst_cache, &packages).unwrap();
        assert_eq!(sync1.copied_crates, vec!["anyhow-1.0.95.crate".to_string()]);
        assert_eq!(sync1.checksum_failures.len(), 1);
        assert!(sync1.checksum_failures[0].contains("badcrate-0.1.0.crate"));

        let sync2 = prepare_verified_cargo_crate_cache(&src_cache, &dst_cache, &packages).unwrap();
        assert!(sync2.copied_crates.is_empty());
        assert_eq!(sync2.skipped_existing, vec!["anyhow-1.0.95.crate".to_string()]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
