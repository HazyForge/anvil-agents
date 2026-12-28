//! Canonical security primitives shared across `anvil-agentd`, `anvil-viz-server`, and `anvil-runtime`:
//! - Length-blind constant-time secret comparison
//! - IPv4-mapped IPv6 aware loopback detection
//! - Strict exact-scheme/host/port HTTP `Origin` parser & allowlist validator (CORS & CSWSH defense)
//! - Exact origin + path URL matcher for peer update artifact verification

use std::net::{IpAddr, Ipv6Addr};

/// Length-blind constant-time byte slice equality check for bearer/cluster tokens.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= (x ^ y) as usize;
    }
    diff == 0
}

/// Length-blind constant-time string equality check.
#[must_use]
pub fn constant_time_eq_str(a: &str, b: &str) -> bool {
    constant_time_eq(a.as_bytes(), b.as_bytes())
}

/// Returns `true` for IPv4 loopback (`127.0.0.0/8`), IPv6 loopback (`::1`), and IPv4-mapped IPv6
/// loopback addresses (`::ffff:127.0.0.0/104`).
#[must_use]
pub fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Returns `true` when `raw` parses as an HTTP(S) URL targeting a loopback host
/// (`localhost`, `127.0.0.0/8`, `::1`, or IPv4-mapped IPv6 loopback).
#[must_use]
pub fn is_loopback_http_url(raw: &str) -> bool {
    let Some(origin) = parse_origin_from_url(raw) else {
        return false;
    };
    let host = origin
        .host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&origin.host);
    host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(is_loopback_ip)
}

/// Strictly parsed HTTP `Origin` (`scheme://host[:port]`) with normalized lowercase scheme and host.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParsedOrigin {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
}

impl ParsedOrigin {
    /// Effective TCP port, applying standard defaults for `http` (80) and `https` (443).
    #[must_use]
    pub fn effective_port(&self) -> Option<u16> {
        self.port.or_else(|| match self.scheme.as_str() {
            "http" => Some(80),
            "https" => Some(443),
            _ => None,
        })
    }

    /// Exact origin equality (scheme, canonical host, and effective port).
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        self.scheme == other.scheme
            && self.host == other.host
            && self.effective_port() == other.effective_port()
    }
}

fn parse_strict_port(raw: &str) -> Option<u16> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port = raw.parse::<u16>().ok()?;
    if port == 0 {
        return None;
    }
    Some(port)
}

fn validate_hostname(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 253 {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with('.') || lower.ends_with('.') || lower.contains("..") {
        return None;
    }
    for label in lower.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
    }
    Some(lower)
}

/// Strictly parse an HTTP `Origin` header value (`scheme://host[:port]`).
///
/// Rejects paths, query strings, fragments, userinfo (`@`), backslashes, control/whitespace bytes,
/// invalid ports (`0`, `>65535`, empty `:`), and malformed hosts.
#[must_use]
pub fn parse_origin(raw: &str) -> Option<ParsedOrigin> {
    let s = raw.trim();
    if s.is_empty() || s.bytes().any(|b| b <= 0x20 || b >= 0x7f) {
        return None;
    }
    let (scheme_raw, authority) = s.split_once("://")?;
    if scheme_raw.is_empty() || authority.is_empty() {
        return None;
    }
    let scheme = scheme_raw.to_ascii_lowercase();
    let mut scheme_bytes = scheme.bytes();
    if !scheme_bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        || !scheme_bytes
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    if authority
        .bytes()
        .any(|b| matches!(b, b'/' | b'?' | b'#' | b'@' | b'\\'))
    {
        return None;
    }

    let (host, port) = if authority.starts_with('[') {
        let close = authority.find(']')?;
        let inner = &authority[1..close];
        let v6: Ipv6Addr = inner.parse().ok()?;
        let rest = &authority[close + 1..];
        let port = if rest.is_empty() {
            None
        } else if let Some(p_raw) = rest.strip_prefix(':') {
            Some(parse_strict_port(p_raw)?)
        } else {
            return None;
        };
        (format!("[{v6}]"), port)
    } else if let Some((h_raw, p_raw)) = authority.split_once(':') {
        let host = validate_hostname(h_raw)?;
        let port = parse_strict_port(p_raw)?;
        (host, Some(port))
    } else {
        (validate_hostname(authority)?, None)
    };

    Some(ParsedOrigin { scheme, host, port })
}

/// Extract the strict origin from a configured URL or origin string (allowing trailing path/slash).
#[must_use]
pub fn parse_origin_from_url(raw: &str) -> Option<ParsedOrigin> {
    let s = raw.trim();
    let (scheme, rest) = s.split_once("://")?;
    let authority_end = rest
        .find(|c| matches!(c, '/' | '?' | '#'))
        .unwrap_or(rest.len());
    let origin_only = format!("{scheme}://{}", &rest[..authority_end]);
    parse_origin(&origin_only)
}

/// Validate an HTTP `Origin` header against the canonical Anvil allowlist:
/// - Exact loopback hosts (`localhost`, `127.0.0.1`, `[::1]`) over `http`/`https` on any valid port
/// - Exact Tauri desktop webview origins (`tauri://localhost`, `http://tauri.localhost`,
///   `https://tauri.localhost`)
/// - Any explicitly configured origins in `extra_allowed` (matched by exact scheme, host, and port)
#[must_use]
pub fn is_allowed_origin(raw: &str, extra_allowed: &[&str]) -> bool {
    let Some(origin) = parse_origin(raw) else {
        return false;
    };

    if matches!(origin.scheme.as_str(), "http" | "https")
        && matches!(origin.host.as_str(), "localhost" | "127.0.0.1" | "[::1]")
    {
        return true;
    }

    if origin.port.is_none()
        && ((origin.scheme == "tauri" && origin.host == "localhost")
            || (matches!(origin.scheme.as_str(), "http" | "https")
                && origin.host == "tauri.localhost"))
    {
        return true;
    }

    for entry in extra_allowed {
        if let Some(allowed) = parse_origin_from_url(entry)
            && origin.matches(&allowed)
        {
            return true;
        }
    }

    false
}

/// Strictly verify that `candidate_url` shares the exact scheme, host, and port of `expected_base_url`
/// and has exact path `expected_path` (with no query string, fragment, userinfo, or traversal).
#[must_use]
pub fn url_matches_origin_and_path(
    candidate_url: &str,
    expected_base_url: &str,
    expected_path: &str,
) -> bool {
    let raw = candidate_url.trim();
    if raw.is_empty()
        || raw.bytes().any(|b| b <= 0x20 || b >= 0x7f)
        || raw.contains('?')
        || raw.contains('#')
        || raw.contains('\\')
    {
        return false;
    }
    let Some(expected_origin) = parse_origin_from_url(expected_base_url) else {
        return false;
    };
    let Some((scheme, rest)) = raw.split_once("://") else {
        return false;
    };
    let Some(slash_idx) = rest.find('/') else {
        return false;
    };
    let origin_part = format!("{scheme}://{}", &rest[..slash_idx]);
    let path_part = &rest[slash_idx..];
    let Some(candidate_origin) = parse_origin(&origin_part) else {
        return false;
    };
    candidate_origin.matches(&expected_origin) && path_part == expected_path
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn constant_time_eq_checks_exact_bytes_and_different_lengths() {
        assert!(constant_time_eq(b"secret-123", b"secret-123"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"secret-123", b"secret-124"));
        assert!(!constant_time_eq(b"secret", b"secret-123"));
        assert!(!constant_time_eq(b"secret-123", b"secret"));
    }

    #[test]
    fn is_loopback_ip_handles_v4_v6_and_ipv4_mapped() {
        assert!(is_loopback_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(is_loopback_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 1, 1))));
        assert!(is_loopback_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(is_loopback_ip(IpAddr::V6(
            "::ffff:127.0.0.1".parse().unwrap()
        )));
        assert!(!is_loopback_ip(IpAddr::V6(
            "::ffff:192.168.1.10".parse().unwrap()
        )));
        assert!(!is_loopback_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))));
    }

    #[test]
    fn is_loopback_http_url_classifies_loopback_and_routable_urls() {
        assert!(is_loopback_http_url("http://127.0.0.1:4180"));
        assert!(is_loopback_http_url("http://localhost:4180/"));
        assert!(is_loopback_http_url("http://[::1]:4180"));
        assert!(is_loopback_http_url("https://[::ffff:127.0.0.1]:8443"));
        assert!(!is_loopback_http_url("http://198.51.100.2:4180"));
        assert!(!is_loopback_http_url("http://100.64.0.1:4180"));
        assert!(!is_loopback_http_url("not-a-url"));
    }

    #[test]
    fn strict_origin_allowlist_allows_loopback_tauri_and_configured_and_blocks_prefix_spoofs() {
        assert!(is_allowed_origin("http://localhost", &[]));
        assert!(is_allowed_origin("http://localhost:4177", &[]));
        assert!(is_allowed_origin("http://localhost:14177", &[]));
        assert!(is_allowed_origin("http://127.0.0.1:4180", &[]));
        assert!(is_allowed_origin("http://127.0.0.1:14177", &[]));
        assert!(is_allowed_origin("https://127.0.0.1:8443", &[]));
        assert!(is_allowed_origin("http://[::1]:4180", &[]));
        assert!(is_allowed_origin("https://[::1]", &[]));
        assert!(is_allowed_origin("https://localhost:8443", &[]));
        assert!(is_allowed_origin("tauri://localhost", &[]));
        assert!(is_allowed_origin("http://tauri.localhost", &[]));
        assert!(is_allowed_origin("https://tauri.localhost", &[]));

        // Prefix spoofs & malformed origins MUST be rejected!
        assert!(!is_allowed_origin("http://localhost.evil.com", &[]));
        assert!(!is_allowed_origin("http://localhost.attacker.example", &[]));
        assert!(!is_allowed_origin("http://localhost:80.evil.com", &[]));
        assert!(!is_allowed_origin("http://127.0.0.1.evil.com", &[]));
        assert!(!is_allowed_origin("http://127.0.0.1:4180.attacker.test", &[]));
        assert!(!is_allowed_origin("http://[::1]:80/path", &[]));
        assert!(!is_allowed_origin("http://[::1].evil.com", &[]));
        assert!(!is_allowed_origin("http://tauri.localhost.evil.com", &[]));
        assert!(!is_allowed_origin("http://tauri.localhost:8080", &[]));
        assert!(!is_allowed_origin("http://localhost:", &[]));
        assert!(!is_allowed_origin("http://localhost:0", &[]));
        assert!(!is_allowed_origin("http://localhost:99999", &[]));
        assert!(!is_allowed_origin("http://user@localhost:4177", &[]));
        assert!(!is_allowed_origin("http://localhost:4177/", &[]));
        assert!(!is_allowed_origin("null", &[]));
        assert!(!is_allowed_origin("https://evil.example", &[]));

        // Configured explicit origins match strictly by scheme+host+port.
        assert!(is_allowed_origin(
            "https://studio.example.net:8443",
            &["https://studio.example.net:8443/"]
        ));
        assert!(!is_allowed_origin(
            "https://studio.example.net:8443.evil.com",
            &["https://studio.example.net:8443"]
        ));
        assert!(!is_allowed_origin(
            "http://studio.example.net:8443",
            &["https://studio.example.net:8443"]
        ));
    }

    #[test]
    fn url_matches_origin_and_path_rejects_spoofs_and_queries() {
        assert!(url_matches_origin_and_path(
            "http://100.64.0.1:4180/v1/peer/update/artifact/x86_64-unknown-linux-gnu",
            "http://100.64.0.1:4180/",
            "/v1/peer/update/artifact/x86_64-unknown-linux-gnu"
        ));
        assert!(!url_matches_origin_and_path(
            "http://100.64.0.1:4180.evil.com/v1/peer/update/artifact/x86_64-unknown-linux-gnu",
            "http://100.64.0.1:4180",
            "/v1/peer/update/artifact/x86_64-unknown-linux-gnu"
        ));
        assert!(!url_matches_origin_and_path(
            "http://100.64.0.1:4180/v1/peer/update/artifact/x86_64-unknown-linux-gnu?x=1",
            "http://100.64.0.1:4180",
            "/v1/peer/update/artifact/x86_64-unknown-linux-gnu"
        ));
        assert!(!url_matches_origin_and_path(
            "http://100.64.0.1:4180@evil.com/v1/peer/update/artifact/x86_64-unknown-linux-gnu",
            "http://100.64.0.1:4180",
            "/v1/peer/update/artifact/x86_64-unknown-linux-gnu"
        ));
    }
}
