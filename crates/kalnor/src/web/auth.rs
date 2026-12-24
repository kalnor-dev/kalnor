//! Canonical HTTP and WebSocket host, origin, CSRF-header, and session-cookie
//! guards for the local web workspace.

use std::collections::VecDeque;
use std::fs;
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use axum::http::{HeaderMap, header};

/// Default sliding window for failed login throttling (seconds).
pub(super) const LOGIN_THROTTLE_WINDOW_SECS: u64 = 60;
/// Maximum failed login attempts permitted within [`LOGIN_THROTTLE_WINDOW_SECS`].
pub(super) const LOGIN_THROTTLE_MAX_FAILURES: usize = 10;
/// Maximum size of `audit.jsonl` before rotation (10 MiB).
pub(super) const MAX_AUDIT_BYTES: u64 = 10 * 1024 * 1024;
/// Maximum number of rotated audit archives retained (`.1` .. `.5`).
pub(super) const MAX_AUDIT_ARCHIVES: usize = 5;

/// Sliding-window rate limiter for failed `/login` attempts.
#[derive(Debug, Clone)]
pub(super) struct LoginThrottle {
    window_secs: u64,
    max_failures: usize,
    failures: VecDeque<u64>,
}

impl Default for LoginThrottle {
    fn default() -> Self {
        Self::new(LOGIN_THROTTLE_WINDOW_SECS, LOGIN_THROTTLE_MAX_FAILURES)
    }
}

impl LoginThrottle {
    /// Creates a throttle allowing at most `max_failures` within `window_secs`.
    #[must_use]
    pub(super) fn new(window_secs: u64, max_failures: usize) -> Self {
        Self {
            window_secs,
            max_failures,
            failures: VecDeque::new(),
        }
    }

    fn prune(&mut self, now: u64) {
        let cutoff = now.saturating_sub(self.window_secs);
        while self.failures.front().is_some_and(|&ts| ts <= cutoff) {
            self.failures.pop_front();
        }
    }

    /// Checks whether a login attempt is allowed at `now` (Unix seconds).
    ///
    /// # Errors
    /// Returns the minimum number of seconds until the next attempt may proceed.
    pub(super) fn check_allowed(&mut self, now: u64) -> Result<(), u64> {
        self.prune(now);
        if self.failures.len() < self.max_failures {
            return Ok(());
        }
        let oldest = self.failures.front().copied().unwrap_or(now);
        let retry_after = oldest
            .saturating_add(self.window_secs)
            .saturating_sub(now)
            .max(1);
        Err(retry_after)
    }

    /// Records a failed login attempt at `now` (Unix seconds).
    pub(super) fn record_failure(&mut self, now: u64) {
        self.prune(now);
        self.failures.push_back(now);
    }

    /// Clears all recorded failures after a successful login.
    pub(super) fn reset(&mut self) {
        self.failures.clear();
    }
}

/// Parses optional `KALNOR_WEB_IDLE_TIMEOUT_SECS` (`0` or unset disables idle expiration).
#[must_use]
pub(super) fn parse_idle_timeout_secs(raw: Option<&str>) -> u64 {
    raw.and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn archive_path(base: &Path, index: usize) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

/// Rotates `path` to `.1` .. `.{max_archives}` when it is a regular file reaching `max_bytes`.
/// Refuses symlinks so rotation can never overwrite an external target.
///
/// # Errors
/// Returns an I/O error if metadata inspection, symlink rejection, or renaming fails.
pub(super) fn rotate_audit_if_needed(
    path: &Path,
    max_bytes: u64,
    max_archives: usize,
) -> std::io::Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "audit log path must not be a symlink",
        ));
    }
    if !meta.file_type().is_file() || meta.len() < max_bytes || max_archives == 0 {
        return Ok(false);
    }
    for index in (1..=max_archives).rev() {
        let target = archive_path(path, index);
        if index == max_archives {
            match fs::remove_file(&target) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        } else {
            let prev = archive_path(path, index);
            let next = archive_path(path, index + 1);
            if prev.exists() {
                fs::rename(&prev, &next)?;
            }
        }
    }
    let first = archive_path(path, 1);
    fs::rename(path, &first)?;
    let _ = fs::set_permissions(&first, fs::Permissions::from_mode(0o600));
    Ok(true)
}

/// Validates an explicit `--bind` IP address.
/// Allows loopback, RFC1918 private LAN IPv4, Tailscale CGNAT (`100.64.0.0/10`),
/// IPv6 ULA (`fc00::/7`), or unspecified (`0.0.0.0`/`::`) only when explicit
/// `--allow-host` entries are provided. Public internet IPs are rejected.
///
/// # Errors
/// Returns a static error reason if the address is malformed or not a private/LAN/Tailscale IP.
pub(super) fn validate_bind_ip(raw: &str, has_allow_hosts: bool) -> Result<IpAddr, &'static str> {
    let ip: IpAddr = raw.trim().parse().map_err(|_| "Invalid bind IP address")?;
    if ip.is_loopback() {
        return Ok(ip);
    }
    if ip.is_unspecified() {
        if has_allow_hosts {
            return Ok(ip);
        }
        return Err("Wildcard bind requires at least one explicit --allow-host");
    }
    let allowed_private = match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_private() || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
    };
    if allowed_private {
        Ok(ip)
    } else {
        Err("Bind IP must be loopback, private LAN (RFC1918), or Tailscale (100.64.0.0/10)")
    }
}

/// Validates a single `--allow-host` hostname or IP literal (without scheme, port, or path).
///
/// # Errors
/// Returns a static error reason when the host contains invalid characters.
pub(super) fn validate_allow_host(raw: &str) -> Result<String, &'static str> {
    let host = raw.trim().to_ascii_lowercase();
    if host.is_empty()
        || host.len() > 253
        || host.contains(['/', '\\', '@', '?', '#', ' ', '\t', '\r', '\n', '\0'])
    {
        return Err("Invalid --allow-host value");
    }
    if host.parse::<IpAddr>().is_ok() {
        return Ok(host);
    }
    if host.contains(':') {
        return Err("Specify --allow-host without a port number");
    }
    let valid_labels = host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    if valid_labels {
        Ok(host)
    } else {
        Err("Invalid --allow-host hostname")
    }
}

/// Verifies that the HTTP `Host` header matches `kalnor.localhost:{port}`
/// exactly (DNS-rebinding protection).
#[must_use]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn host_ok(port: u16, headers: &HeaderMap) -> bool {
    host_ok_allowed(port, &[], headers)
}

/// Verifies that `Host` matches either `kalnor.localhost:{port}` or one of the
/// explicitly configured LAN/Tailscale hosts (`{host}:{port}`, or `{host}` on default ports).
#[must_use]
pub(super) fn host_ok_allowed(port: u16, allowed_hosts: &[String], headers: &HeaderMap) -> bool {
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    if host == format!("kalnor.localhost:{port}") {
        return true;
    }
    let host_lower = host.to_ascii_lowercase();
    allowed_hosts.iter().any(|allowed| {
        if allowed.contains(':') {
            host_lower == format!("[{allowed}]:{port}") || host_lower == format!("[{allowed}]")
        } else {
            host_lower == format!("{allowed}:{port}") || host_lower == *allowed
        }
    })
}

/// Verifies that the `Origin` header matches `http://kalnor.localhost:{port}`
/// exactly (CSRF and Cross-Site WebSocket Hijacking protection).
#[must_use]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn origin_ok(port: u16, headers: &HeaderMap) -> bool {
    origin_ok_allowed(port, &[], headers)
}

/// Verifies that `Origin` matches `http://kalnor.localhost:{port}` or an explicitly
/// configured LAN/Tailscale host (`http://` or `https://`).
#[must_use]
pub(super) fn origin_ok_allowed(port: u16, allowed_hosts: &[String], headers: &HeaderMap) -> bool {
    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    if origin == format!("http://kalnor.localhost:{port}") {
        return true;
    }
    let origin_lower = origin.to_ascii_lowercase();
    allowed_hosts.iter().any(|allowed| {
        let authority = if allowed.contains(':') {
            format!("[{allowed}]")
        } else {
            allowed.clone()
        };
        origin_lower == format!("http://{authority}:{port}")
            || origin_lower == format!("https://{authority}:{port}")
            || origin_lower == format!("https://{authority}")
            || origin_lower == format!("http://{authority}")
    })
}

/// Verifies that the custom CSRF header `x-kalnor: 1` is present.
#[must_use]
pub(super) fn x_kalnor_ok(headers: &HeaderMap) -> bool {
    headers
        .get("x-kalnor")
        .and_then(|value| value.to_str().ok())
        == Some("1")
}

/// Extracts the session token from `kalnor_session_{port}=...` in a `Cookie` header.
#[must_use]
pub(super) fn session_from_cookie(cookie: &str, port: u16) -> Option<&str> {
    let prefix = format!("kalnor_session_{port}=");
    cookie
        .split(';')
        .map(str::trim)
        .find_map(|part| part.strip_prefix(prefix.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn host_and_origin_match_exact_port() {
        let mut h = HeaderMap::new();
        assert!(!host_ok(8080, &h));
        assert!(!origin_ok(8080, &h));

        // LAN/Tailscale allowlist validation and host/origin matching.
        assert!(validate_bind_ip("127.0.0.1", false).is_ok());
        assert!(validate_bind_ip("192.168.1.50", false).is_ok());
        assert!(validate_bind_ip("100.88.12.34", false).is_ok());
        assert!(validate_bind_ip("0.0.0.0", false).is_err());
        assert!(validate_bind_ip("0.0.0.0", true).is_ok());
        assert!(validate_bind_ip("8.8.8.8", true).is_err());
        assert_eq!(
            validate_allow_host("Tower.Tail123.ts.net"),
            Ok("tower.tail123.ts.net".to_owned())
        );
        assert!(validate_allow_host("https://evil.test").is_err());
        let allowed = vec!["100.88.12.34".to_owned(), "tower.tail123.ts.net".to_owned()];
        let mut rh = HeaderMap::new();
        rh.insert(header::HOST, HeaderValue::from_static("100.88.12.34:8741"));
        rh.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://100.88.12.34:8741"),
        );
        assert!(host_ok_allowed(8741, &allowed, &rh));
        assert!(origin_ok_allowed(8741, &allowed, &rh));
        rh.insert(
            header::HOST,
            HeaderValue::from_static("tower.tail123.ts.net"),
        );
        rh.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://tower.tail123.ts.net"),
        );
        assert!(host_ok_allowed(8741, &allowed, &rh));
        assert!(origin_ok_allowed(8741, &allowed, &rh));
        rh.insert(header::HOST, HeaderValue::from_static("evil.example:8741"));
        assert!(!host_ok_allowed(8741, &allowed, &rh));

        h.insert(
            header::HOST,
            HeaderValue::from_static("kalnor.localhost:8080"),
        );
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://kalnor.localhost:8080"),
        );
        assert!(host_ok(8080, &h));
        assert!(origin_ok(8080, &h));
        assert!(!host_ok(8081, &h));
        assert!(!origin_ok(8081, &h));

        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://evil.localhost:8080"),
        );
        assert!(!origin_ok(8080, &h));
    }

    #[test]
    fn x_kalnor_and_cookie_extraction() {
        let mut h = HeaderMap::new();
        assert!(!x_kalnor_ok(&h));
        h.insert("x-kalnor", HeaderValue::from_static("1"));
        assert!(x_kalnor_ok(&h));
        h.insert("x-kalnor", HeaderValue::from_static("0"));
        assert!(!x_kalnor_ok(&h));

        assert_eq!(
            session_from_cookie("other=1; kalnor_session_8080=abc123; x=y", 8080),
            Some("abc123")
        );
        assert_eq!(session_from_cookie("kalnor_session_9090=abc", 8080), None);
        assert_eq!(session_from_cookie("", 8080), None);
    }

    #[test]
    fn login_throttle_enforces_window_and_resets() {
        let mut throttle = LoginThrottle::new(60, 3);
        assert_eq!(throttle.check_allowed(100), Ok(()));
        throttle.record_failure(100);
        throttle.record_failure(110);
        assert_eq!(throttle.check_allowed(115), Ok(()));
        throttle.record_failure(120);
        assert_eq!(throttle.check_allowed(125), Err(35));
        assert_eq!(throttle.check_allowed(160), Ok(()));
        throttle.record_failure(160);
        throttle.reset();
        assert_eq!(throttle.check_allowed(161), Ok(()));
    }

    #[test]
    fn idle_timeout_parser_defaults_to_disabled() {
        assert_eq!(parse_idle_timeout_secs(None), 0);
        assert_eq!(parse_idle_timeout_secs(Some("")), 0);
        assert_eq!(parse_idle_timeout_secs(Some("invalid")), 0);
        assert_eq!(parse_idle_timeout_secs(Some("0")), 0);
        assert_eq!(parse_idle_timeout_secs(Some("900")), 900);
    }

    #[test]
    fn audit_rotation_caps_archives_and_rejects_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let audit = dir.path().join("audit.jsonl");

        assert!(!rotate_audit_if_needed(&audit, 10, 2).unwrap());
        fs::write(&audit, b"12345").unwrap();
        assert!(!rotate_audit_if_needed(&audit, 10, 2).unwrap());

        fs::write(&audit, b"1234567890").unwrap();
        assert!(rotate_audit_if_needed(&audit, 10, 2).unwrap());
        assert!(!audit.exists());
        assert_eq!(
            fs::read(dir.path().join("audit.jsonl.1")).unwrap(),
            b"1234567890"
        );

        fs::write(&audit, b"abcdefghij").unwrap();
        assert!(rotate_audit_if_needed(&audit, 10, 2).unwrap());
        assert_eq!(
            fs::read(dir.path().join("audit.jsonl.1")).unwrap(),
            b"abcdefghij"
        );
        assert_eq!(
            fs::read(dir.path().join("audit.jsonl.2")).unwrap(),
            b"1234567890"
        );

        fs::write(&audit, b"ABCDEFGHIJ").unwrap();
        assert!(rotate_audit_if_needed(&audit, 10, 2).unwrap());
        assert!(!dir.path().join("audit.jsonl.3").exists());
        assert_eq!(
            fs::read(dir.path().join("audit.jsonl.1")).unwrap(),
            b"ABCDEFGHIJ"
        );
        assert_eq!(
            fs::read(dir.path().join("audit.jsonl.2")).unwrap(),
            b"abcdefghij"
        );

        let target = dir.path().join("outside.txt");
        fs::write(&target, b"0123456789abcdef").unwrap();
        std::os::unix::fs::symlink(&target, &audit).unwrap();
        assert!(rotate_audit_if_needed(&audit, 10, 2).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"0123456789abcdef");
    }
}
