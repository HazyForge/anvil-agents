use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use anvil_protocol::{DaemonEventEnvelope, NotificationHookDto, NotificationHookTarget};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tracing::warn;

const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(10);
const COMMAND_HOOK_TIMEOUT: Duration = Duration::from_secs(15);

/// Operator opt-in allowing notification webhooks to target loopback or private-network endpoints
/// (disabled by default for SSRF protection, `H9`).
pub fn allow_private_webhooks_from_env() -> bool {
    std::env::var("ANVIL_ALLOW_PRIVATE_WEBHOOKS")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes" | "on"))
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let oct = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        // Carrier-grade NAT / overlay networks (`100.64.0.0/10`)
        || (oct[0] == 100 && (oct[1] & 0b1100_0000) == 64)
        // Reserved / benchmarking / "this network"
        || oct[0] == 0
        || (oct[0] == 198 && (oct[1] == 18 || oct[1] == 19))
        || oct[0] >= 240
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    let segs = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // Unique Local Addresses (`fc00::/7`)
        || (segs[0] & 0xfe00) == 0xfc00
        // Link-Local (`fe80::/10`)
        || (segs[0] & 0xffc0) == 0xfe80
        // Site-Local deprecated (`fec0::/10`)
        || (segs[0] & 0xffc0) == 0xfec0
        // Documentation (`2001:db8::/32`)
        || (segs[0] == 0x2001 && segs[1] == 0x0db8)
}

pub(crate) fn is_blocked_webhook_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

/// Synchronously validate a notification webhook URL (`H9`):
/// - Enforces `http://` or `https://` scheme with a non-empty host.
/// - Blocks cloud metadata hostnames, localhost, and private/loopback/link-local literal IPs
///   unless `allow_private` is explicitly enabled by operator config (`ANVIL_ALLOW_PRIVATE_WEBHOOKS`).
pub fn validate_notification_webhook_url(
    raw_url: &str,
    allow_private: bool,
) -> std::result::Result<reqwest::Url, String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("webhook url must not be empty".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("invalid webhook url '{trimmed}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "unsupported webhook url scheme '{}' (only http and https are allowed)",
            parsed.scheme()
        ));
    }
    let Some(host_str) = parsed.host_str() else {
        return Err("webhook url must contain a host".to_string());
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("webhook url must not embed credentials in userinfo".to_string());
    }

    if !allow_private {
        let lower = host_str
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if lower == "localhost"
            || lower.ends_with(".localhost")
            || lower == "localhost.localdomain"
            || lower == "metadata"
            || lower == "metadata.google.internal"
            || lower == "metadata.goog"
            || lower == "instance-data"
        {
            return Err(format!(
                "webhook host '{host_str}' is blocked by SSRF policy (set ANVIL_ALLOW_PRIVATE_WEBHOOKS=1 to explicitly allow private targets)"
            ));
        }
        if let Ok(ip) = lower.parse::<IpAddr>()
            && is_blocked_webhook_ip(ip)
        {
            return Err(format!(
                "webhook IP '{ip}' is blocked by SSRF policy (set ANVIL_ALLOW_PRIVATE_WEBHOOKS=1 to explicitly allow private targets)"
            ));
        }
    }

    Ok(parsed)
}

/// Resolve and validate all DNS answers for a webhook URL, returning a verified pinned
/// [`SocketAddr`] to prevent DNS-rebinding TOCTOU (`H9`).
pub(crate) async fn resolve_and_validate_webhook_target(
    raw_url: &str,
    allow_private: bool,
) -> std::result::Result<(reqwest::Url, String, SocketAddr), String> {
    let parsed = validate_notification_webhook_url(raw_url, allow_private)?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "webhook url missing host".to_string())?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "webhook url missing port".to_string())?;

    if let Ok(ip) = host.parse::<IpAddr>() {
        if !allow_private && is_blocked_webhook_ip(ip) {
            return Err(format!("webhook IP '{ip}' is blocked by SSRF policy"));
        }
        return Ok((parsed, host, SocketAddr::new(ip, port)));
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|e| format!("failed resolving webhook host '{host}': {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("webhook host '{host}' resolved to no IP addresses"));
    }
    if !allow_private {
        for addr in &addrs {
            if is_blocked_webhook_ip(addr.ip()) {
                return Err(format!(
                    "webhook host '{host}' resolved to blocked private/metadata IP '{}'",
                    addr.ip()
                ));
            }
        }
    }
    Ok((parsed, host, addrs[0]))
}

/// Dispatch matching enabled notification hooks asynchronously (fire-and-forget; never blocks
/// the Outbound Chat Bus or daemon event loop).
pub fn dispatch_notification_hooks(
    hooks: Vec<NotificationHookDto>,
    envelope: DaemonEventEnvelope,
    kind: String,
    requires_reply: bool,
    project_id: Option<String>,
    content: String,
) {
    if hooks.is_empty() {
        return;
    }
    let payload = json!({
        "cursor": envelope.cursor,
        "origin_node": envelope.origin_node,
        "timestamp": envelope.timestamp,
        "kind": kind,
        "requires_reply": requires_reply,
        "project_id": project_id,
        "destination": envelope.destination,
        "content": content,
    });

    let allow_private = allow_private_webhooks_from_env();

    for hook in hooks {
        if !hook.enabled {
            continue;
        }
        if hook.requires_reply_only && !requires_reply {
            continue;
        }
        if !hook.kinds.is_empty() && !hook.kinds.iter().any(|k| k.eq_ignore_ascii_case(&kind)) {
            continue;
        }
        let body = payload.clone();
        tokio::spawn(async move {
            match hook.target {
                NotificationHookTarget::Webhook { url, bearer_token } => {
                    let (parsed_url, host, pinned_addr) =
                        match resolve_and_validate_webhook_target(&url, allow_private).await {
                            Ok(v) => v,
                            Err(err) => {
                                warn!(
                                    hook_id = %hook.hook_id,
                                    url = %url,
                                    "blocked notification webhook: {err}"
                                );
                                return;
                            }
                        };
                    let client = match reqwest::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .timeout(WEBHOOK_TIMEOUT)
                        .connect_timeout(Duration::from_secs(5))
                        .resolve(&host, pinned_addr)
                        .build()
                    {
                        Ok(c) => c,
                        Err(err) => {
                            warn!(
                                hook_id = %hook.hook_id,
                                url = %url,
                                "failed building notification webhook client: {err}"
                            );
                            return;
                        }
                    };
                    let mut req = client.post(parsed_url).json(&body);
                    if let Some(tok) = bearer_token {
                        req = req.bearer_auth(tok);
                    }
                    if let Err(err) = req.send().await {
                        warn!(hook_id = %hook.hook_id, url = %url, "notification webhook failed: {err}");
                    }
                }
                NotificationHookTarget::Command { program, args } => {
                    let mut cmd = Command::new(&program);
                    crate::ops_code::apply_scrubbed_process_env(&mut cmd);
                    anvil_cli_runtime::configure_process_group(&mut cmd);
                    cmd.args(&args)
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .kill_on_drop(true);
                    match cmd.spawn() {
                        Ok(mut child) => {
                            let child_pid = child.id();
                            let mut pg_guard =
                                anvil_cli_runtime::ProcessGroupKillGuard::new(child_pid);
                            let res = tokio::time::timeout(COMMAND_HOOK_TIMEOUT, async {
                                if let Some(mut stdin) = child.stdin.take()
                                    && let Ok(bytes) = serde_json::to_vec(&body)
                                {
                                    let _ = stdin.write_all(&bytes).await;
                                    let _ = stdin.shutdown().await;
                                }
                                child.wait().await
                            })
                            .await;
                            match res {
                                Ok(Ok(_)) => pg_guard.disarm(),
                                Ok(Err(err)) => {
                                    if let Some(pid) = child_pid {
                                        anvil_cli_runtime::kill_process_group(pid);
                                    }
                                    pg_guard.disarm();
                                    warn!(
                                        hook_id = %hook.hook_id,
                                        program = %program,
                                        "notification command wait failed: {err}"
                                    );
                                }
                                Err(_) => {
                                    if let Some(pid) = child_pid {
                                        anvil_cli_runtime::kill_process_group(pid);
                                    }
                                    pg_guard.disarm();
                                    let _ = tokio::time::timeout(
                                        Duration::from_secs(2),
                                        child.wait(),
                                    )
                                    .await;
                                    warn!(
                                        hook_id = %hook.hook_id,
                                        program = %program,
                                        timeout_secs = COMMAND_HOOK_TIMEOUT.as_secs(),
                                        "notification command timed out and process group was killed"
                                    );
                                }
                            }
                        }
                        Err(err) => {
                            warn!(hook_id = %hook.hook_id, program = %program, "notification command failed: {err}");
                        }
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h9_validate_notification_webhook_url_blocks_ssrf_and_bad_schemes() {
        for blocked in [
            "",
            "file:///etc/passwd",
            "ftp://example.com/hook",
            "http://user:pass@hooks.example.test/anvil",
            "http://127.0.0.1:4180/v1/rpc",
            "http://localhost:4180/v1/health",
            "http://foo.localhost/hook",
            "http://169.254.169.254/latest/meta-data/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://10.0.0.1/internal",
            "http://172.16.0.1/internal",
            "http://192.168.1.10/internal",
            "http://100.64.0.5/overlay",
            "http://[::1]:4180/v1/rpc",
            "http://[::ffff:127.0.0.1]:4180/",
            "http://[fe80::1]/",
            "http://[fd00::1]/",
        ] {
            assert!(
                validate_notification_webhook_url(blocked, false).is_err(),
                "H9: webhook URL `{blocked}` must be blocked by default SSRF policy"
            );
        }

        // Public HTTPS/HTTP endpoints pass synchronous validation.
        assert!(validate_notification_webhook_url("https://hooks.example.test/anvil", false).is_ok());

        // Explicit operator opt-in (`allow_private = true`) allows private/loopback targets
        // while still blocking non-http(s) schemes and embedded userinfo.
        assert!(validate_notification_webhook_url("http://127.0.0.1:8080/hook", true).is_ok());
        assert!(validate_notification_webhook_url("file:///etc/passwd", true).is_err());
    }
}
