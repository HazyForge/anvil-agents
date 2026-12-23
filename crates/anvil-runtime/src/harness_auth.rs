//! Canonical per-node coding harness login process manager (`codex`, `claude`, `pi`, `gemini`, `agy`).
//!
//! Spawns the target CLI's native sign-in command on the node with a private `0700` `$BROWSER` /
//! `xdg-open` / `open` capture shim so headless, remote peer, and sandboxed nodes emit their OAuth
//! authorization URL, loopback callback port, and/or device code without opening a host GUI browser.
//!
//! Strict secret hygiene:
//! - NEVER logs authorization URLs, device codes, OAuth callback URLs, tokens, or raw stdout/stderr.
//! - Keeps ONLY extracted safe initiation metadata (`auth_url`, `callback_port`, `device_code`, and
//!   redacted error excerpts) in memory.
//! - Deletes the temporary shim directory immediately upon exit, cancellation, or drop.
//! - NEVER runs `codex logout` or deletes existing credential files on shared cluster nodes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use anvil_protocol::{
    HarnessLoginVerifyResult, NodeId, auth_pools_for_harness, normalize_auth_harness,
    normalize_pi_auth_provider, redact_auth_secrets, sanitize_oauth_initiation_url,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::Mutex;

use crate::capabilities::{
    credential_stamp_for_harness, has_local_credentials_for_harness, probe_local_ready_harnesses,
};

const MAX_ACTIVE_LOGINS: usize = 8;
const LOGIN_TTL: Duration = Duration::from_secs(10 * 60);
const INITIAL_CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

/// Resolved login CLI binary and arguments for one harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessLoginCommandSpec {
    pub harness: &'static str,
    pub provider: Option<String>,
    pub binary: PathBuf,
    pub args: Vec<String>,
}

/// Resolve the local CLI login command for `harness` (`codex`, `claude`, `pi`, `gemini`, `agy`).
pub fn build_harness_login_command(
    harness: &str,
    provider: Option<&str>,
    device_auth: bool,
) -> std::result::Result<HarnessLoginCommandSpec, String> {
    let norm = normalize_auth_harness(harness).ok_or_else(|| {
        format!(
            "unsupported harness '{harness}' (expected one of: codex, claude, pi, gemini, agy)"
        )
    })?;
    let (env_override, bin_name, args, resolved_provider) = match norm {
        "codex" => {
            let mut a = vec!["login".to_string()];
            if device_auth {
                a.push("--device-auth".to_string());
            }
            ("ANVIL_CODEX_BIN", "codex", a, None)
        }
        "claude" => (
            "ANVIL_CLAUDE_BIN",
            "claude",
            vec!["auth".to_string(), "login".to_string(), "--claudeai".to_string()],
            None,
        ),
        "pi" => {
            let prov = normalize_pi_auth_provider(provider);
            let mut a = vec!["auth".to_string(), "login".to_string(), prov.clone()];
            if device_auth {
                a.push("--no-browser".to_string());
            }
            ("ANVIL_PI_BIN", "pi", a, Some(prov))
        }
        "gemini" => (
            "ANVIL_GEMINI_BIN",
            "gemini",
            Vec::new(),
            None,
        ),
        "agy" => (
            "ANVIL_AGY_BIN",
            "agy",
            vec!["login".to_string()],
            None,
        ),
        _ => unreachable!(),
    };
    let binary = anvil_cli_runtime::resolve_cli_binary(env_override, bin_name).ok_or_else(|| {
        format!("`{bin_name}` CLI binary is not installed on this node (set {env_override} or install `{bin_name}`)")
    })?;
    Ok(HarnessLoginCommandSpec {
        harness: norm,
        provider: resolved_provider,
        binary,
        args,
    })
}

/// Remove ANSI CSI/OSC escape sequences so URLs and device codes parse cleanly.
pub fn strip_ansi_escapes(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'[' => {
                    i += 2;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                    continue;
                }
                b']' => {
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                _ => {
                    i += 2;
                    continue;
                }
            }
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Extract the best safe OAuth initiation URL from CLI output or captured `$BROWSER` invocations.
pub fn extract_oauth_url_from_text(raw: &str) -> Option<String> {
    let clean = strip_ansi_escapes(raw);
    let mut best: Option<(u8, String)> = None;
    for token in clean.split_whitespace() {
        let Some(pos) = token.find("https://").or_else(|| token.find("http://")) else {
            continue;
        };
        let candidate = token[pos..]
            .trim_end_matches(|c: char| matches!(c, '"' | '\'' | '>' | ')' | ']' | ',' | '.' | ';'));
        // Skip bare loopback callback URLs printed as instructions rather than auth endpoints.
        if candidate.starts_with("http://localhost")
            || candidate.starts_with("http://127.0.0.1")
            || candidate.starts_with("http://[::1]")
        {
            continue;
        }
        let Some(safe) = sanitize_oauth_initiation_url(candidate) else {
            continue;
        };
        let lower = safe.to_ascii_lowercase();
        let rank = if lower.contains("oauth")
            || lower.contains("authorize")
            || lower.contains("device")
            || lower.contains("auth.openai.com")
            || lower.contains("claude.ai/oauth")
            || lower.contains("accounts.google.com")
        {
            2
        } else {
            1
        };
        if best.as_ref().is_none_or(|(r, _)| rank > *r) {
            best = Some((rank, safe));
        }
    }
    best.map(|(_, u)| u)
}

/// Extract an explicit loopback OAuth callback port from `auth_url`'s `redirect_uri` query param
/// or from CLI output lines mentioning `http://localhost:<port>` / `http://127.0.0.1:<port>`.
pub fn extract_callback_port_from_url_or_text(auth_url: Option<&str>, raw: &str) -> Option<u16> {
    if let Some(u) = auth_url.and_then(|s| reqwest::Url::parse(s.trim()).ok()) {
        for (k, v) in u.query_pairs() {
            if k.eq_ignore_ascii_case("redirect_uri")
                && let Ok(redir) = reqwest::Url::parse(&v)
                && let Some(host) = redir.host_str()
                && matches!(
                    host.to_ascii_lowercase().as_str(),
                    "localhost" | "127.0.0.1" | "[::1]" | "::1"
                )
                && let Some(port) = redir.port()
            {
                return Some(port);
            }
        }
    }
    let clean = strip_ansi_escapes(raw);
    for needle in ["http://localhost:", "http://127.0.0.1:", "http://[::1]:"] {
        let mut start = 0;
        while let Some(rel) = clean[start..].find(needle) {
            let after = start + rel + needle.len();
            let digits: String = clean[after..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(port) = digits.parse::<u16>()
                && port > 0
            {
                return Some(port);
            }
            start = after;
        }
    }
    None
}

/// Extract a one-time user verification code (e.g. `ABCD-12345`) from device-auth CLI output.
pub fn extract_device_code_from_text(raw: &str) -> Option<String> {
    let clean = strip_ansi_escapes(raw);
    let lower = clean.to_ascii_lowercase();
    let has_hint = lower.contains("code")
        || lower.contains("enter this")
        || lower.contains("one-time")
        || lower.contains("device");
    if !has_hint {
        return None;
    }
    for token in clean.split_whitespace() {
        let candidate =
            token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        let Some((a, b)) = candidate.split_once('-') else {
            continue;
        };
        if (3..=6).contains(&a.len())
            && (3..=6).contains(&b.len())
            && !b.contains('-')
            && a.bytes()
                .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit())
            && b.bytes()
                .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit())
            && a.bytes().chain(b.bytes()).any(|ch| ch.is_ascii_digit())
        {
            return Some(candidate.to_string());
        }
    }
    None
}

fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\"'\"'"))
}

/// Create a private `0700` shim directory containing `browser-open`, `xdg-open`, and `open`
/// scripts that append invoked URLs into `url.txt` (mode `0600`) without launching a GUI browser.
fn create_browser_capture_shim(base_dir: &Path, login_id: &str) -> std::io::Result<(PathBuf, PathBuf, PathBuf)> {
    let safe_id: String = login_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let dir_name = if safe_id.is_empty() {
        format!("login-{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
    } else {
        safe_id
    };
    let shim_dir = base_dir.join("harness-auth").join(dir_name);
    let _ = std::fs::remove_dir_all(&shim_dir);
    std::fs::create_dir_all(&shim_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&shim_dir, std::fs::Permissions::from_mode(0o700));
    }
    let url_file = shim_dir.join("url.txt");
    std::fs::write(&url_file, "")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&url_file, std::fs::Permissions::from_mode(0o600));
    }

    let script = format!(
        "#!/usr/bin/env sh\nif [ -n \"$1\" ]; then\n  umask 077\n  printf '%s\\n' \"$1\" >> {}\nfi\nexit 0\n",
        shell_single_quote(&url_file.to_string_lossy())
    );
    let browser_bin = shim_dir.join("browser-open");
    for name in ["browser-open", "xdg-open", "open"] {
        let p = shim_dir.join(name);
        std::fs::write(&p, &script)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700));
        }
    }
    Ok((shim_dir, browser_bin, url_file))
}

#[derive(Default)]
struct CapturedLoginState {
    auth_url: Option<String>,
    callback_port: Option<u16>,
    device_code: Option<String>,
    last_error: Option<String>,
}

struct ActiveHarnessLogin {
    harness: &'static str,
    provider: Option<String>,
    started_at: Instant,
    baseline_stamp: Option<String>,
    child: Option<Child>,
    pg_guard: Option<anvil_cli_runtime::ProcessGroupKillGuard>,
    stdin: Option<ChildStdin>,
    shim_dir: PathBuf,
    url_file: PathBuf,
    captured: Arc<StdMutex<CapturedLoginState>>,
    exit_code: Option<i32>,
}

impl ActiveHarnessLogin {
    fn refresh_exit_and_url_file(&mut self) {
        if self.exit_code.is_none()
            && let Some(ref mut child) = self.child
            && let Ok(Some(status)) = child.try_wait()
        {
            self.exit_code = Some(status.code().unwrap_or(-1));
            self.stdin = None;
            if let Some(ref mut g) = self.pg_guard {
                g.disarm();
            }
            self.pg_guard = None;
        }
        if let Ok(raw) = std::fs::read_to_string(&self.url_file)
            && !raw.trim().is_empty()
        {
            let mut st = self.captured.lock().unwrap_or_else(|e| e.into_inner());
            if st.auth_url.is_none() {
                st.auth_url = extract_oauth_url_from_text(&raw);
            }
            if st.callback_port.is_none() {
                st.callback_port =
                    extract_callback_port_from_url_or_text(st.auth_url.as_deref(), &raw);
            }
        }
    }

    fn is_active(&mut self) -> bool {
        self.refresh_exit_and_url_file();
        self.exit_code.is_none()
    }

    async fn stop(&mut self) {
        self.stdin = None;
        if let Some(ref mut child) = self.child {
            if let Some(pid) = child.id() {
                anvil_cli_runtime::kill_process_group(pid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        if let Some(ref mut g) = self.pg_guard {
            g.disarm();
        }
        self.pg_guard = None;
        self.child = None;
        if self.exit_code.is_none() {
            self.exit_code = Some(-1);
        }
        let _ = std::fs::remove_dir_all(&self.shim_dir);
    }
}

impl Drop for ActiveHarnessLogin {
    fn drop(&mut self) {
        if let Some(ref mut g) = self.pg_guard {
            g.disarm();
        }
        let _ = std::fs::remove_dir_all(&self.shim_dir);
    }
}

fn feed_output_line(captured: &Arc<StdMutex<CapturedLoginState>>, line: &str, is_stderr: bool) {
    let mut st = captured.lock().unwrap_or_else(|e| e.into_inner());
    if st.auth_url.is_none() {
        st.auth_url = extract_oauth_url_from_text(line);
    }
    if st.callback_port.is_none() {
        st.callback_port = extract_callback_port_from_url_or_text(st.auth_url.as_deref(), line);
    }
    if st.device_code.is_none() {
        st.device_code = extract_device_code_from_text(line);
    }
    if is_stderr {
        let cleaned = strip_ansi_escapes(line);
        let trimmed = cleaned.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !trimmed.is_empty()
            && (lower.contains("error")
                || lower.contains("failed")
                || lower.contains("not found")
                || lower.contains("denied")
                || lower.contains("invalid"))
        {
            st.last_error = Some(redact_auth_secrets(trimmed).chars().take(240).collect());
        }
    }
}

/// Manages active per-node CLI login flows cleanly inside `BrowserRuntimeManager`.
#[derive(Clone)]
pub struct HarnessLoginManager {
    node_id: NodeId,
    node_label: String,
    data_dir: PathBuf,
    logins: Arc<Mutex<HashMap<String, ActiveHarnessLogin>>>,
}

impl HarnessLoginManager {
    pub fn new(node_id: NodeId, node_label: String, data_dir: PathBuf) -> Self {
        Self {
            node_id,
            node_label,
            data_dir,
            logins: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn shutdown_all(&self) {
        let entries: Vec<ActiveHarnessLogin> = {
            let mut guard = self.logins.lock().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for mut entry in entries {
            entry.stop().await;
        }
    }

    async fn reap_expired(&self) {
        let expired_ids: Vec<String> = {
            let mut guard = self.logins.lock().await;
            let mut ids = Vec::new();
            for (id, entry) in guard.iter_mut() {
                if entry.started_at.elapsed() > LOGIN_TTL {
                    ids.push(id.clone());
                } else {
                    entry.refresh_exit_and_url_file();
                }
            }
            ids
        };
        for id in expired_ids {
            if let Some(mut entry) = self.logins.lock().await.remove(&id) {
                entry.stop().await;
            }
        }
    }

    pub async fn start_login(
        &self,
        login_id: &str,
        harness: &str,
        provider: Option<&str>,
        device_auth: bool,
    ) -> std::result::Result<HarnessLoginVerifyResult, String> {
        let spec = build_harness_login_command(harness, provider, device_auth)?;
        self.start_login_with_spec(login_id, spec).await
    }

    async fn start_login_with_spec(
        &self,
        login_id: &str,
        spec: HarnessLoginCommandSpec,
    ) -> std::result::Result<HarnessLoginVerifyResult, String> {
        self.reap_expired().await;
        let baseline_stamp = credential_stamp_for_harness(spec.harness);

        // Cancel any prior login for the exact same (harness, provider) or login_id.
        let to_stop: Vec<ActiveHarnessLogin> = {
            let mut guard = self.logins.lock().await;
            let stale_keys: Vec<String> = guard
                .iter()
                .filter(|(k, v)| {
                    *k == login_id
                        || (v.harness == spec.harness && v.provider == spec.provider)
                })
                .map(|(k, _)| k.clone())
                .collect();
            let mut out = Vec::new();
            for k in stale_keys {
                if let Some(v) = guard.remove(&k) {
                    out.push(v);
                }
            }
            if guard.len() >= MAX_ACTIVE_LOGINS
                && let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, v)| v.started_at)
                    .map(|(k, _)| k.clone())
                && let Some(old) = guard.remove(&oldest_key)
            {
                out.push(old);
            }
            out
        };
        for mut old in to_stop {
            old.stop().await;
        }

        let (shim_dir, browser_bin, url_file) =
            create_browser_capture_shim(&self.data_dir, login_id)
                .map_err(|e| format!("failed creating private browser capture shim: {e}"))?;

        let current_path = std::env::var("PATH").unwrap_or_default();
        let augmented_path = format!("{}:{current_path}", shim_dir.display());
        let mut cmd = Command::new(&spec.binary);
        cmd.args(&spec.args)
            .env("BROWSER", &browser_bin)
            .env("PATH", augmented_path)
            .env("NO_COLOR", "1")
            .env("TERM", "dumb")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        anvil_cli_runtime::configure_process_group(&mut cmd);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&shim_dir);
                return Err(format!(
                    "failed spawning `{}` login command: {}",
                    spec.harness,
                    redact_auth_secrets(&e.to_string())
                ));
            }
        };
        let pg_guard = anvil_cli_runtime::ProcessGroupKillGuard::new(child.id());
        let stdin = child.stdin.take();
        let captured = Arc::new(StdMutex::new(CapturedLoginState::default()));

        if let Some(stdout) = child.stdout.take() {
            let cap = Arc::clone(&captured);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    feed_output_line(&cap, &line, false);
                }
            });
        }
        if let Some(stderr) = child.stderr.take() {
            let cap = Arc::clone(&captured);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    feed_output_line(&cap, &line, true);
                }
            });
        }

        let entry = ActiveHarnessLogin {
            harness: spec.harness,
            provider: spec.provider.clone(),
            started_at: Instant::now(),
            baseline_stamp,
            child: Some(child),
            pg_guard: Some(pg_guard),
            stdin,
            shim_dir,
            url_file,
            captured,
            exit_code: None,
        };
        self.logins.lock().await.insert(login_id.to_string(), entry);

        // Wait briefly for the CLI to emit its auth URL, loopback callback port, device code, or exit.
        let deadline = Instant::now() + INITIAL_CAPTURE_TIMEOUT;
        loop {
            let (has_signal, exited) = {
                let mut guard = self.logins.lock().await;
                if let Some(entry) = guard.get_mut(login_id) {
                    let active = entry.is_active();
                    let st = entry.captured.lock().unwrap_or_else(|e| e.into_inner());
                    let signal =
                        st.auth_url.is_some() || st.device_code.is_some() || st.callback_port.is_some();
                    (signal, !active)
                } else {
                    (false, true)
                }
            };
            if has_signal || exited || Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        self.check_login(
            Some(login_id),
            spec.harness,
            spec.provider.as_deref(),
            false,
        )
        .await
    }

    pub async fn deliver_input(
        &self,
        login_id: &str,
        text: &str,
    ) -> std::result::Result<(), String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("login input cannot be empty".to_string());
        }
        let mut guard = self.logins.lock().await;
        let entry = guard
            .get_mut(login_id)
            .ok_or_else(|| format!("no active login session '{login_id}' on this node"))?;
        if !entry.is_active() {
            return Err("login process has already exited".to_string());
        }
        let stdin = entry
            .stdin
            .as_mut()
            .ok_or_else(|| "login process stdin is not available".to_string())?;
        stdin
            .write_all(format!("{trimmed}\n").as_bytes())
            .await
            .map_err(|e| format!("failed delivering input to login process: {e}"))?;
        let _ = stdin.flush().await;
        Ok(())
    }

    pub async fn cancel_login(&self, login_id: &str) -> bool {
        let removed = self.logins.lock().await.remove(login_id);
        if let Some(mut entry) = removed {
            entry.stop().await;
            true
        } else {
            false
        }
    }

    pub async fn check_login(
        &self,
        login_id: Option<&str>,
        harness: &str,
        provider: Option<&str>,
        verify_and_clear: bool,
    ) -> std::result::Result<HarnessLoginVerifyResult, String> {
        self.reap_expired().await;
        let norm_harness = normalize_auth_harness(harness)
            .ok_or_else(|| format!("unsupported harness '{harness}'"))?;

        let (login_active, login_exit_code, baseline_stamp, auth_url, callback_port, device_code, last_error, tracked_provider) = {
            let mut guard = self.logins.lock().await;
            let matched_key = login_id
                .filter(|id| guard.contains_key(*id))
                .map(ToString::to_string)
                .or_else(|| {
                    guard
                        .iter()
                        .find(|(_, v)| v.harness == norm_harness)
                        .map(|(k, _)| k.clone())
                });
            if let Some(key) = matched_key
                && let Some(entry) = guard.get_mut(&key)
            {
                let active = entry.is_active();
                let st = entry.captured.lock().unwrap_or_else(|e| e.into_inner());
                (
                    active,
                    entry.exit_code,
                    entry.baseline_stamp.clone(),
                    st.auth_url.clone(),
                    st.callback_port,
                    st.device_code.clone(),
                    st.last_error.clone(),
                    entry.provider.clone(),
                )
            } else {
                (false, None, None, None, None, None, None, provider.map(ToString::to_string))
            }
        };

        let effective_provider = provider
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or(tracked_provider);

        let credentials_present = has_local_credentials_for_harness(norm_harness);
        let current_stamp = credential_stamp_for_harness(norm_harness);
        let stamp_changed = match (baseline_stamp.as_deref(), current_stamp.as_deref()) {
            (Some(old), Some(cur)) => old != cur,
            (None, Some(_)) => true,
            _ => false,
        };

        let pi_check_ok = if norm_harness == "pi" && verify_and_clear && credentials_present {
            run_pi_auth_check(effective_provider.as_deref()).await
        } else {
            None
        };

        let verified = match pi_check_ok {
            Some(true) => true,
            Some(false) => false,
            None => {
                if !credentials_present {
                    false
                } else if login_exit_code == Some(0) {
                    true
                } else if login_exit_code.is_some_and(|c| c != 0) {
                    false
                } else {
                    stamp_changed || (!login_active && verify_and_clear)
                }
            }
        };

        let mut cleared_pools = Vec::new();
        if verified && (verify_and_clear || login_exit_code == Some(0)) {
            for pool in auth_pools_for_harness(norm_harness, effective_provider.as_deref()) {
                if anvil_cli_runtime::clear_provider_auth_error_only(pool) {
                    cleared_pools.push(pool.to_string());
                }
            }
            if let Some(id) = login_id
                && !login_active
                && let Some(mut finished) = self.logins.lock().await.remove(id)
            {
                let _ = std::fs::remove_dir_all(&finished.shim_dir);
                finished.stdin = None;
            }
        }

        let ready_harnesses = probe_local_ready_harnesses();
        let error = if verified {
            None
        } else if let Some(err) = last_error {
            Some(err)
        } else if let Some(code) = login_exit_code.filter(|c| *c != 0) {
            Some(format!("{norm_harness} login exited with code {code}"))
        } else if pi_check_ok == Some(false) {
            Some("pi auth check reported credentials are not ready or invalid".to_string())
        } else {
            None
        };

        Ok(HarnessLoginVerifyResult {
            node_id: self.node_id.clone(),
            node_label: self.node_label.clone(),
            harness: norm_harness.to_string(),
            credentials_present,
            verified,
            login_active,
            login_exit_code,
            ready_harnesses,
            cleared_pools,
            auth_url: if verified { None } else { auth_url },
            callback_port,
            device_code: if verified { None } else { device_code },
            error,
        })
    }
}

async fn run_pi_auth_check(provider: Option<&str>) -> Option<bool> {
    let bin = anvil_cli_runtime::resolve_cli_binary("ANVIL_PI_BIN", "pi")?;
    let prov = normalize_pi_auth_provider(provider);
    let out = tokio::time::timeout(
        Duration::from_secs(6),
        Command::new(bin)
            .args(["auth", "check", "--provider", &prov, "--no-refresh"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    Some(out.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_oauth_url_loopback_port_and_device_code_safely() {
        let sample = "\u{1b}[32mOpen this URL:\u{1b}[0m https://auth.openai.com/oauth/authorize?client_id=app_1&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback&state=st1\nOr enter this one-time code: ABCD-12345\n";
        let url = extract_oauth_url_from_text(sample).expect("extract oauth url");
        assert!(url.starts_with("https://auth.openai.com/oauth/authorize?"));
        assert_eq!(
            extract_callback_port_from_url_or_text(Some(&url), sample),
            Some(1455)
        );
        assert_eq!(
            extract_device_code_from_text(sample).as_deref(),
            Some("ABCD-12345")
        );

        // Must never treat a URL containing an authorization code as an initiation URL.
        assert!(
            extract_oauth_url_from_text("https://auth.example.com/cb?code=secret123").is_none()
        );
    }

    #[test]
    fn extracts_loopback_port_from_plain_text_when_url_has_none() {
        let text = "Listening for OAuth callback on http://127.0.0.1:44532/auth/callback";
        assert_eq!(
            extract_callback_port_from_url_or_text(None, text),
            Some(44532)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn browser_capture_shim_captures_url_and_cleans_up() {
        let base = std::env::temp_dir().join(format!(
            "anvil-harness-auth-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let (shim_dir, browser_bin, url_file) =
            create_browser_capture_shim(&base, "test-login-1").unwrap();
        let target = "https://claude.ai/oauth/authorize?client_id=abc&redirect_uri=http%3A%2F%2Flocalhost%3A45678%2Fcallback";
        let status = Command::new(&browser_bin)
            .arg(target)
            .status()
            .await
            .unwrap();
        assert!(status.success());
        let recorded = std::fs::read_to_string(&url_file).unwrap();
        let parsed = extract_oauth_url_from_text(&recorded).expect("url captured by shim");
        assert_eq!(parsed, target);
        assert_eq!(
            extract_callback_port_from_url_or_text(Some(&parsed), &recorded),
            Some(45678)
        );
        let _ = std::fs::remove_dir_all(&shim_dir);
        assert!(!shim_dir.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_cli_oauth_login_captures_url_and_delivers_stdin_input() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!(
            "anvil-harness-e2e-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let script = base.join("fake-login.sh");
        std::fs::write(
            &script,
            concat!(
                "#!/usr/bin/env sh\n",
                "\"$BROWSER\" 'https://claude.ai/oauth/authorize?client_id=test&redirect_uri=http%3A%2F%2Flocalhost%3A49152%2Fcallback&state=st1'\n",
                "IFS= read -r line\n",
                "if [ \"$line\" = \"code123456789#state12345\" ]; then\n",
                "  exit 0\n",
                "fi\n",
                "exit 2\n",
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();

        let mgr = HarnessLoginManager::new(
            NodeId::new("node-test"),
            "test-node".into(),
            base.clone(),
        );
        let spec = HarnessLoginCommandSpec {
            harness: "claude",
            provider: None,
            binary: script,
            args: Vec::new(),
        };
        let started = mgr
            .start_login_with_spec("login-e2e-1", spec)
            .await
            .expect("start fake login");
        assert!(started.login_active);
        assert_eq!(started.callback_port, Some(49152));
        assert!(
            started
                .auth_url
                .as_deref()
                .is_some_and(|u| u.starts_with("https://claude.ai/oauth/authorize?"))
        );
        mgr.deliver_input("login-e2e-1", "code123456789#state12345")
            .await
            .expect("deliver code#state to stdin");
        let mut exited_ok = false;
        for _ in 0..30 {
            let st = mgr
                .check_login(Some("login-e2e-1"), "claude", None, false)
                .await
                .unwrap();
            if !st.login_active && st.login_exit_code == Some(0) {
                exited_ok = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(exited_ok, "fake login CLI should exit 0 after stdin code#state");
        assert!(!base.join("harness-auth/login-e2e-1").exists() || mgr.cancel_login("login-e2e-1").await);
        mgr.shutdown_all().await;
        let _ = std::fs::remove_dir_all(&base);
    }
}
