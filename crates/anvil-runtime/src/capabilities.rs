//! Automatic local host platform & capability probing (`os`, `arch`, `environment`, `capabilities`).
//!
//! Runs cleanly on startup with zero external network calls so every `anvil-agentd` node
//! (Ubuntu WSL, Arch Linux, macOS / Xcode, etc.) automatically advertises what it can build
//! and execute across the mesh cluster — including installed browsers (`browser`, `chromium`),
//! `trycua/cua` (`cua`, `cua-driver`), headless virtual display (`xvfb`), and local BrowserOS neo
//! (`browseros`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anvil_protocol::{NodePlatform, ToolchainInfo};
pub use anvil_workers::{LocalBrowserOsEndpoint, detect_local_browseros_neo};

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
    if binary_on_path("cargo") || binary_on_path("rustc") {
        caps.insert("rust".to_string());
    }
    if binary_on_path("node") {
        caps.insert("node".to_string());
    }
    if binary_on_path("python3") || binary_on_path("python") {
        caps.insert("python".to_string());
    }
    if binary_on_path("go") {
        caps.insert("go".to_string());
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

    let (physical_host_id, physical_host_label) = detect_physical_host_fingerprint(&os, &environment);
    let toolchains = probe_local_toolchains();
    let ready_harnesses = probe_local_ready_harnesses();

    NodePlatform {
        os,
        arch,
        environment,
        capabilities: caps.into_iter().collect(),
        physical_host_id,
        physical_host_label,
        toolchains,
        ready_harnesses,
        sandbox: false,
        sandbox_root: None,
        worker_only: false,
    }
}

/// Detect a deterministic fingerprint identifying the underlying physical/VM host (AA-011).
///
/// Multiple WSL2 distros on the same Windows machine share the identical Linux kernel
/// `/proc/sys/kernel/random/boot_id` and WSL2 VM hardware, so they automatically resolve to the
/// exact same `physical_host_id` (preventing CPU/RAM double-counting while retaining independent
/// per-distro disk measurements).
pub fn detect_physical_host_fingerprint(
    os: &str,
    environment: &str,
) -> (Option<String>, Option<String>) {
    if let Ok(explicit) = std::env::var("ANVIL_PHYSICAL_HOST_ID") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let label = std::env::var("ANVIL_PHYSICAL_HOST_LABEL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| trimmed.to_string());
            return (Some(trimmed.to_string()), Some(label));
        }
    }

    let hostname = std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "host".to_string());

    if os == "linux" && environment.eq_ignore_ascii_case("wsl") {
        if let Ok(boot_id) = std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
            let clean = boot_id.trim().to_ascii_lowercase();
            if !clean.is_empty() {
                let short = clean.chars().take(12).collect::<String>();
                return (
                    Some(format!("wsl2-{short}")),
                    Some(format!("WSL2 Shared VM ({hostname})")),
                );
            }
        }
        return (
            Some(format!("wsl2-{}", hostname.to_ascii_lowercase())),
            Some(format!("WSL2 Shared VM ({hostname})")),
        );
    }

    if os == "linux" {
        for path in [
            "/sys/class/dmi/id/product_uuid",
            "/etc/machine-id",
            "/var/lib/dbus/machine-id",
        ] {
            if let Ok(raw) = std::fs::read_to_string(path) {
                let clean = raw.trim().to_ascii_lowercase();
                if !clean.is_empty() {
                    let short = clean.chars().take(12).collect::<String>();
                    return (
                        Some(format!("linux-{short}")),
                        Some(format!("Linux Host ({hostname})")),
                    );
                }
            }
        }
    }

    if os == "macos" {
        return (
            Some(format!("macos-{}", hostname.to_ascii_lowercase())),
            Some(format!("macOS ({hostname})")),
        );
    }

    (
        Some(format!("{os}-{}", hostname.to_ascii_lowercase())),
        Some(format!("{os} ({hostname})")),
    )
}

/// Fast, zero-network local check for coding harnesses that are BOTH installed on this machine
/// (via `anvil_workers::resolve_cli_binary`) AND have non-empty local auth credentials or API keys.
///
/// Propagated via `NodePlatform` heartbeats so canonical placement routes new workloads to nodes
/// whose harnesses are actually ready rather than failing immediately on unauthenticated hosts.
pub fn probe_local_ready_harnesses() -> Vec<String> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let has_bin = |env_override: &str, bin_name: &str| {
        let p = anvil_workers::resolve_cli_binary(env_override, bin_name);
        is_executable_file(&p)
    };
    let has_env = |name: &str| {
        std::env::var(name)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
    };
    probe_local_ready_harnesses_with(home.as_deref(), codex_home.as_deref(), has_bin, has_env)
}

fn probe_local_ready_harnesses_with<FB, FE>(
    home: Option<&Path>,
    codex_home_override: Option<&Path>,
    has_bin: FB,
    has_env: FE,
) -> Vec<String>
where
    FB: Fn(&str, &str) -> bool,
    FE: Fn(&str) -> bool,
{
    let mut ready = BTreeSet::<String>::new();

    if has_bin("ANVIL_AGY_BIN", "agy")
        && (has_env("GEMINI_API_KEY")
            || has_env("GOOGLE_API_KEY")
            || home.is_some_and(has_agy_local_credentials))
    {
        ready.insert("agy".to_string());
    }

    if has_bin("ANVIL_CLAUDE_BIN", "claude")
        && (has_env("ANTHROPIC_API_KEY")
            || has_env("CLAUDE_CODE_OAUTH_TOKEN")
            || home.is_some_and(has_claude_local_credentials))
    {
        ready.insert("claude".to_string());
    }

    if has_bin("ANVIL_CODEX_BIN", "codex")
        && (has_env("OPENAI_API_KEY")
            || home.is_some_and(|h| has_codex_local_credentials(h, codex_home_override)))
    {
        ready.insert("codex".to_string());
    }

    if has_bin("ANVIL_PI_BIN", "pi")
        && (has_env("OPENAI_API_KEY")
            || has_env("ANTHROPIC_API_KEY")
            || has_env("GEMINI_API_KEY")
            || home.is_some_and(has_pi_local_credentials))
    {
        ready.insert("pi".to_string());
    }

    if has_bin("ANVIL_GEMINI_BIN", "gemini")
        && (has_env("GEMINI_API_KEY")
            || has_env("GOOGLE_API_KEY")
            || home.is_some_and(has_gemini_local_credentials))
    {
        ready.insert("gemini".to_string());
    }

    if !ready.is_empty() {
        ready.insert("master".to_string());
    }

    ready.into_iter().collect()
}

/// Canonical check for whether a coding harness (`codex`, `claude`, `pi`, `gemini`, `agy`) has
/// non-empty local auth credentials or API keys on this machine (zero network calls).
pub fn has_local_credentials_for_harness(harness: &str) -> bool {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let has_env = |name: &str| {
        std::env::var(name)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
    };
    match anvil_protocol::normalize_auth_harness(harness) {
        Some("codex") => {
            has_env("OPENAI_API_KEY")
                || home
                    .as_deref()
                    .is_some_and(|h| has_codex_local_credentials(h, codex_home.as_deref()))
        }
        Some("claude") => {
            has_env("ANTHROPIC_API_KEY")
                || has_env("CLAUDE_CODE_OAUTH_TOKEN")
                || home.as_deref().is_some_and(has_claude_local_credentials)
        }
        Some("pi") => {
            has_env("OPENAI_API_KEY")
                || has_env("ANTHROPIC_API_KEY")
                || has_env("GEMINI_API_KEY")
                || home.as_deref().is_some_and(has_pi_local_credentials)
        }
        Some("gemini") => {
            has_env("GEMINI_API_KEY")
                || has_env("GOOGLE_API_KEY")
                || home.as_deref().is_some_and(has_gemini_local_credentials)
        }
        Some("agy") => {
            has_env("GEMINI_API_KEY")
                || has_env("GOOGLE_API_KEY")
                || home.as_deref().is_some_and(has_agy_local_credentials)
        }
        _ => false,
    }
}

/// Canonical credential file path watched to detect whether an in-app login flow updated disk state.
pub fn credential_stamp_for_harness(harness: &str) -> Option<String> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)?;
    let path = match anvil_protocol::normalize_auth_harness(harness) {
        Some("codex") => anvil_cli_runtime::resolve_codex_auth_path(None)?,
        Some("claude") => home.join(".claude").join(".credentials.json"),
        Some("pi") => home.join(".pi").join("agent").join("auth.json"),
        Some("gemini") => home.join(".gemini").join("oauth_creds.json"),
        Some("agy") => {
            let p1 = home.join(".gemini").join("jetski-standalone-oauth-token");
            if p1.exists() {
                p1
            } else {
                home.join(".gemini").join("oauth_creds.json")
            }
        }
        _ => return None,
    };
    anvil_cli_runtime::credential_stamp_for_path(&path)
}

fn has_nonempty_str(val: &serde_json::Value, key: &str) -> bool {
    val.get(key)
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
}

fn has_codex_local_credentials(home: &Path, codex_home_override: Option<&Path>) -> bool {
    anvil_cli_runtime::has_codex_local_credentials(home, codex_home_override)
}

fn has_claude_local_credentials(home: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(home.join(".claude").join(".credentials.json")) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    val.get("claudeAiOauth")
        .is_some_and(|oauth| has_nonempty_str(oauth, "accessToken"))
}

fn has_gemini_local_credentials(home: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(home.join(".gemini").join("oauth_creds.json")) else {
        return false;
    };
    !raw.trim().is_empty()
}

fn has_agy_local_credentials(home: &Path) -> bool {
    for rel in [
        ".gemini/jetski-standalone-oauth-token",
        ".gemini/oauth_creds.json",
    ] {
        if let Ok(raw) = std::fs::read_to_string(home.join(rel))
            && !raw.trim().is_empty()
        {
            return true;
        }
    }
    false
}

fn has_pi_local_credentials(home: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(home.join(".pi").join("agent").join("auth.json")) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(obj) = val.as_object() else {
        return false;
    };
    obj.values().any(|entry| {
        has_nonempty_str(entry, "access")
            || has_nonempty_str(entry, "access_token")
            || has_nonempty_str(entry, "key")
            || has_nonempty_str(entry, "apiKey")
    })
}

/// Discover installed build/runtime toolchains, versions, and resolved binary paths (AA-014).
pub fn probe_local_toolchains() -> Vec<ToolchainInfo> {
    let specs: &[(&str, &[&str], &[&str])] = &[
        ("rust", &["rustc", "cargo"], &["--version"]),
        ("cargo", &["cargo"], &["--version"]),
        ("python", &["python3", "python"], &["--version"]),
        ("node", &["node"], &["--version"]),
        ("npm", &["npm"], &["--version"]),
        ("go", &["go"], &["version"]),
        ("git", &["git"], &["--version"]),
        ("sqlite3", &["sqlite3"], &["--version"]),
        ("docker", &["docker"], &["--version"]),
        ("swift", &["swift"], &["--version"]),
    ];

    let mut out = Vec::new();
    for (name, candidates, args) in specs {
        let found = candidates.iter().find_map(|bin| find_binary_on_path(bin));
        if let Some(path) = found {
            let version = probe_binary_version(&path, args);
            out.push(ToolchainInfo {
                name: (*name).to_string(),
                version,
                path: Some(path),
            });
        }
    }
    out
}

fn probe_binary_version(binary_path: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(binary_path)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let first = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(first.chars().take(120).collect())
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
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    // AA-014: Also inspect standard user/system toolchain directories so systemd services
    // with minimal default PATH still discover rustup/cargo, pyenv, nvm, or homebrew tools.
    let mut fallback_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(&home);
        fallback_dirs.push(h.join(".cargo/bin"));
        fallback_dirs.push(h.join(".local/bin"));
    }
    fallback_dirs.push(PathBuf::from("/usr/local/bin"));
    fallback_dirs.push(PathBuf::from("/opt/homebrew/bin"));
    fallback_dirs.push(PathBuf::from("/usr/bin"));
    for dir in fallback_dirs {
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
            physical_host_id: None,
            physical_host_label: None,
            toolchains: Vec::new(),
            ready_harnesses: Vec::new(),
            sandbox: false,
            sandbox_root: None,
            worker_only: false,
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

    #[test]
    fn probe_local_ready_harnesses_requires_both_binary_and_nonempty_credentials() {
        let root = std::env::temp_dir().join(format!(
            "anvil-ready-harnesses-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(root.join(".codex")).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        std::fs::create_dir_all(root.join(".gemini")).unwrap();
        std::fs::create_dir_all(root.join(".pi/agent")).unwrap();

        // Codex + Agy have valid credentials; Claude has empty creds; Pi has empty object.
        std::fs::write(
            root.join(".codex/auth.json"),
            r#"{"tokens":{"access_token":"tok-123"}}"#,
        )
        .unwrap();
        std::fs::write(root.join(".gemini/jetski-standalone-oauth-token"), "oauth-tok").unwrap();
        std::fs::write(
            root.join(".claude/.credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":""}}"#,
        )
        .unwrap();
        std::fs::write(root.join(".pi/agent/auth.json"), r#"{}"#).unwrap();

        let ready = probe_local_ready_harnesses_with(
            Some(&root),
            None,
            |_env, bin| matches!(bin, "codex" | "agy" | "claude" | "pi"),
            |_env| false,
        );
        assert_eq!(ready, vec!["agy", "codex", "master"]);

        // Now add valid Claude + Pi auth; all 5 harnesses become ready.
        std::fs::write(
            root.join(".claude/.credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"claude-tok"}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".pi/agent/auth.json"),
            r#"{"openai-codex":{"access":"pi-tok"}}"#,
        )
        .unwrap();
        let all_ready = probe_local_ready_harnesses_with(
            Some(&root),
            None,
            |_env, bin| matches!(bin, "codex" | "agy" | "claude" | "pi"),
            |_env| false,
        );
        assert_eq!(all_ready, vec!["agy", "claude", "codex", "master", "pi"]);

        // If no binaries exist on PATH, even valid credentials yield zero ready harnesses.
        let none_ready =
            probe_local_ready_harnesses_with(Some(&root), None, |_, _| false, |_| false);
        assert!(none_ready.is_empty());

        // Gemini CLI becomes ready when binary + ~/.gemini/oauth_creds.json exist.
        std::fs::write(root.join(".gemini/oauth_creds.json"), r#"{"access_token":"g"}"#).unwrap();
        let with_gemini = probe_local_ready_harnesses_with(
            Some(&root),
            None,
            |_env, bin| bin == "gemini",
            |_env| false,
        );
        assert_eq!(with_gemini, vec!["gemini", "master"]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
