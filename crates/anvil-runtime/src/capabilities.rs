//! Automatic local host platform & capability probing (`os`, `arch`, `environment`, `capabilities`).
//!
//! Runs cleanly on startup with zero external network calls so every `anvil-agentd` node
//! (Ubuntu WSL, Arch Linux, macOS / Xcode, etc.) automatically advertises what it can build
//! and execute across the mesh cluster — including installed browsers (`browser`, `chromium`),
//! `trycua/cua` (`cua`, `cua-driver`), headless virtual display (`xvfb`), and local BrowserOS neo
//! (`browseros`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anvil_protocol::NodePlatform;

/// Detected local BrowserOS neo MCP connection endpoint (HTTP or WSL stdio bridge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalBrowserOsEndpoint {
    Http(String),
    WslStdioBridge {
        node_exe: String,
        bridge_path: String,
    },
}

/// Probe this machine's OS, architecture, environment (e.g. `wsl`, `archlinux`, `ubuntu`, `macos`),
/// installed toolchains/capabilities (e.g. `ios`, `xcode`, `swift`, `rust`, `docker`, `gpu`,
/// `browser`, `chromium`, `cua`, `cua-driver`, `xvfb`, `browseros`), and merge any extra
/// operator-configured tags (from `--capability`, `ANVIL_NODE_CAPABILITIES`, or persisted metadata).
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

    // Browser, CUA (`trycua/cua` `cua-driver`), virtual display (`Xvfb`), and BrowserOS neo
    if let Some(browser_path) = detect_local_browser_binary() {
        caps.insert("browser".to_string());
        let lower = browser_path.to_ascii_lowercase();
        if lower.contains("chromium") {
            caps.insert("chromium".to_string());
        } else if lower.contains("chrome") {
            caps.insert("chrome".to_string());
        }
    }
    if detect_local_cua_driver_binary().is_some() {
        caps.insert("cua".to_string());
        caps.insert("cua-driver".to_string());
    }
    if detect_local_xvfb_binary().is_some() {
        caps.insert("xvfb".to_string());
    }
    if detect_local_browseros_neo().is_some() {
        caps.insert("browseros".to_string());
        caps.insert("browser".to_string());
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

/// Detect a usable local Chromium/Chrome-compatible browser executable (skipping broken Ubuntu snap stubs).
pub fn detect_local_browser_binary() -> Option<String> {
    if let Ok(explicit) = std::env::var("ANVIL_BROWSER_BIN") {
        let p = PathBuf::from(explicit.trim());
        if !explicit.trim().is_empty() && is_usable_browser_binary(&p) {
            return Some(p.to_string_lossy().into_owned());
        }
    }

    for name in [
        "chromium",
        "google-chrome-stable",
        "google-chrome",
        "chromium-browser",
        "brave-browser",
        "microsoft-edge",
    ] {
        if let Some(path) = find_binary_on_path(name)
            && is_usable_browser_binary(Path::new(&path))
        {
            return Some(path);
        }
    }

    let static_candidates: &[&str] = if std::env::consts::OS == "macos" {
        &[
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/opt/homebrew/bin/chromium",
        ]
    } else {
        &[
            "/usr/bin/chromium",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/google-chrome",
            "/usr/bin/chromium-browser",
            "/usr/local/bin/chromium",
        ]
    };
    for candidate in static_candidates {
        let p = Path::new(candidate);
        if is_usable_browser_binary(p) {
            return Some((*candidate).to_string());
        }
    }

    // Fallback: Playwright-managed Chromium under ~/.cache/ms-playwright/chromium-*/
    if let Ok(home) = std::env::var("HOME") {
        let cache_dir = PathBuf::from(&home).join(".cache/ms-playwright");
        if let Some(found) = find_playwright_chromium(&cache_dir) {
            return Some(found.to_string_lossy().into_owned());
        }
    }

    None
}

/// Detect an installed `trycua/cua` `cua-driver` binary on `PATH` or standard install paths.
pub fn detect_local_cua_driver_binary() -> Option<String> {
    if let Ok(explicit) = std::env::var("ANVIL_CUA_DRIVER_BIN") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() && is_executable_file(Path::new(trimmed)) {
            return Some(trimmed.to_string());
        }
    }
    if let Some(found) = find_binary_on_path("cua-driver") {
        return Some(found);
    }
    let mut candidates = vec![
        PathBuf::from("/usr/local/bin/cua-driver"),
        PathBuf::from("/usr/bin/cua-driver"),
        PathBuf::from("/opt/homebrew/bin/cua-driver"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        candidates.insert(0, PathBuf::from(&home).join(".local/bin/cua-driver"));
        candidates.insert(
            1,
            PathBuf::from(&home).join(".cua-driver/packages/current/cua-driver"),
        );
    }
    for path in candidates {
        if is_executable_file(&path) {
            return Some(path.to_string_lossy().into_owned());
        }
    }
    None
}

/// Detect `Xvfb` for headless Linux virtual X11 displays.
pub fn detect_local_xvfb_binary() -> Option<String> {
    if let Some(found) = find_binary_on_path("Xvfb") {
        return Some(found);
    }
    for candidate in ["/usr/bin/Xvfb", "/usr/local/bin/Xvfb"] {
        let p = Path::new(candidate);
        if is_executable_file(p) {
            return Some(candidate.to_string());
        }
    }
    None
}

/// Detect whether signed-in BrowserOS neo MCP is configured or reachable via WSL bridge on this host.
pub fn detect_local_browseros_neo() -> Option<LocalBrowserOsEndpoint> {
    if let Ok(url) = std::env::var("BROWSEROS_MCP_URL") {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            return Some(LocalBrowserOsEndpoint::Http(trimmed.to_string()));
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        let bridge = PathBuf::from(&home).join(".local/share/browseros-neo-mcp/windows-bridge.cjs");
        if bridge.is_file() {
            let node_candidates = [
                "/mnt/c/nvm4w/nodejs/node.exe",
                "/mnt/c/Program Files/nodejs/node.exe",
            ];
            let node_exe = node_candidates
                .iter()
                .find(|p| Path::new(p).is_file())
                .map(|s| (*s).to_string())
                .or_else(|| find_binary_on_path("node.exe"));
            if let Some(node_exe) = node_exe {
                return Some(LocalBrowserOsEndpoint::WslStdioBridge {
                    node_exe,
                    bridge_path: bridge.to_string_lossy().into_owned(),
                });
            }
        }
    }
    None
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
            let clean = val
                .trim_matches('"')
                .trim_matches('\'')
                .trim()
                .to_ascii_lowercase();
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
    find_binary_on_path(name).is_some()
}

fn find_binary_on_path(name: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn is_usable_browser_binary(path: &Path) -> bool {
    if !is_executable_file(path) {
        return false;
    }
    // Ubuntu's apt `chromium-browser` package is often a small shell script that fails when snapd is absent.
    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() < 4096
        && let Ok(text) = std::fs::read_to_string(path)
        && (text.contains("snap install chromium") || text.contains("requires the chromium snap"))
    {
        return false;
    }
    true
}

fn find_playwright_chromium(cache_dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(cache_dir).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("chromium-"))
        })
        .collect();
    dirs.sort();
    dirs.reverse();
    for dir in dirs {
        for rel in [
            "chrome-linux/chrome",
            "chrome-linux64/chrome",
            "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
            "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        ] {
            let candidate = dir.join(rel);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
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
            &["gpu".into(), "docker".into(), "browser".into(), "cua".into()],
            &["archlinux".into()],
        );
        assert!(updated.has_capability("gpu"));
        assert!(updated.has_capability("docker"));
        assert!(updated.has_capability("browser"));
        assert!(updated.has_capability("cua"));
        assert!(updated.capabilities.iter().all(|c| c != "archlinux"));
    }
}
