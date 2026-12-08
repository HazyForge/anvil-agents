//! Automatic local host platform & capability probing (`os`, `arch`, `environment`, `capabilities`).
//!
//! Runs cleanly on startup with zero external network calls so every `anvil-agentd` node
//! (Ubuntu WSL, Arch Linux, macOS / Xcode, etc.) automatically advertises what it can build
//! and execute across the mesh cluster.

use std::collections::BTreeSet;
use std::path::Path;

use anvil_protocol::NodePlatform;

/// Probe this machine's OS, architecture, environment (e.g. `wsl`, `archlinux`, `ubuntu`, `macos`),
/// installed toolchains/capabilities (e.g. `ios`, `xcode`, `swift`, `rust`, `docker`, `gpu`), and
/// merge any extra operator-configured tags (from `--capability`, `ANVIL_NODE_CAPABILITIES`, or persisted metadata).
pub fn probe_local_platform(extra_capabilities: &[String]) -> NodePlatform {
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let mut caps = BTreeSet::<String>::new();

    if !os.is_empty() {
        caps.insert(os.to_ascii_lowercase());
    }

    let environment = detect_environment(&os, &mut caps);
    if !environment.is_empty() {
        caps.insert(environment.to_ascii_lowercase());
    }

    // Platform-specific native SDK / toolchain capabilities
    if os == "macos" {
        caps.insert("macos".to_string());
        if binary_on_path("xcodebuild") {
            caps.insert("xcode".to_string());
            caps.insert("ios".to_string());
        }
        if binary_on_path("xcrun") {
            caps.insert("ios-simulator".to_string());
        }
        if binary_on_path("swift") {
            caps.insert("swift".to_string());
        }
        if binary_on_path("fastlane") {
            caps.insert("fastlane".to_string());
        }
    } else if os == "linux" {
        caps.insert("linux".to_string());
        if binary_on_path("systemctl") {
            caps.insert("systemd".to_string());
        }
    }

    // Cross-platform build/runtime toolchains
    if binary_on_path("cargo") {
        caps.insert("rust".to_string());
    }
    if binary_on_path("node") {
        caps.insert("node".to_string());
    }
    if binary_on_path("python3") || binary_on_path("python") {
        caps.insert("python".to_string());
    }
    if binary_on_path("docker") {
        caps.insert("docker".to_string());
    }
    if binary_on_path("nvidia-smi") {
        caps.insert("gpu".to_string());
        caps.insert("cuda".to_string());
    }
    if binary_on_path("adb") || binary_on_path("sdkmanager") {
        caps.insert("android".to_string());
    }

    // Env var operator capabilities (`ANVIL_NODE_CAPABILITIES="ios,fastlane,gpu"`)
    if let Ok(raw) = std::env::var("ANVIL_NODE_CAPABILITIES") {
        for tag in raw.split(',') {
            if let Some(norm) = normalize_capability_tag(tag) {
                caps.insert(norm);
            }
        }
    }

    for tag in extra_capabilities {
        if let Some(norm) = normalize_capability_tag(tag) {
            caps.insert(norm);
        }
    }

    NodePlatform {
        os,
        arch,
        environment,
        capabilities: caps.into_iter().collect(),
    }
}

/// Apply operator add/remove mutations onto a [`NodePlatform`], returning the updated platform.
pub fn apply_capability_updates(
    mut platform: NodePlatform,
    add: &[String],
    remove: &[String],
) -> NodePlatform {
    let mut caps: BTreeSet<String> = platform
        .capabilities
        .into_iter()
        .filter_map(|c| normalize_capability_tag(&c))
        .collect();
    for tag in add {
        if let Some(norm) = normalize_capability_tag(tag) {
            caps.insert(norm);
        }
    }
    for tag in remove {
        if let Some(norm) = normalize_capability_tag(tag) {
            caps.remove(&norm);
        }
    }
    platform.capabilities = caps.into_iter().collect();
    platform
}

pub fn normalize_capability_tag(raw: &str) -> Option<String> {
    let norm: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = norm.trim_matches('-');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn detect_environment(os: &str, caps: &mut BTreeSet<String>) -> String {
    if os == "macos" {
        return "macos".to_string();
    }
    if os == "windows" {
        return "windows".to_string();
    }
    if os != "linux" {
        return os.to_string();
    }

    let distro = read_linux_os_release_id();
    if let Some(ref d) = distro {
        caps.insert(d.clone());
    }

    let is_wsl = std::env::var("WSL_DISTRO_NAME")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
        || std::fs::read_to_string("/proc/version")
            .ok()
            .is_some_and(|v| {
                let low = v.to_ascii_lowercase();
                low.contains("microsoft") || low.contains("wsl")
            });

    if is_wsl {
        caps.insert("wsl".to_string());
        return "wsl".to_string();
    }

    distro.unwrap_or_else(|| "linux".to_string())
}

fn read_linux_os_release_id() -> Option<String> {
    let content = std::fs::read_to_string("/etc/os-release").ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("ID=") {
            let clean = val.trim_matches('"').trim_matches('\'').trim().to_ascii_lowercase();
            return match clean.as_str() {
                "arch" | "archlinux" => Some("archlinux".to_string()),
                "" => None,
                other => Some(other.to_string()),
            };
        }
    }
    None
}

fn binary_on_path(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return true;
        }
    }
    false
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_local_platform_detects_os_arch_and_merges_custom_tags() {
        let plat = probe_local_platform(&["Custom Tag".to_string(), "ios".to_string()]);
        assert_eq!(plat.os, std::env::consts::OS);
        assert_eq!(plat.arch, std::env::consts::ARCH);
        assert!(!plat.environment.is_empty());
        assert!(plat.has_capability("custom-tag"));
        assert!(plat.has_capability("ios"));
    }

    #[test]
    fn apply_capability_updates_adds_and_removes_cleanly() {
        let base = NodePlatform {
            os: "linux".into(),
            arch: "x86_64".into(),
            environment: "archlinux".into(),
            capabilities: vec!["linux".into(), "archlinux".into()],
        };
        let updated = apply_capability_updates(
            base,
            &["gpu".into(), "docker".into()],
            &["archlinux".into()],
        );
        assert!(updated.has_capability("gpu"));
        assert!(updated.has_capability("docker"));
        assert!(updated.capabilities.iter().all(|c| c != "archlinux"));
    }
}
