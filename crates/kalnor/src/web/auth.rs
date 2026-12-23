//! Canonical HTTP and WebSocket host, origin, CSRF-header, and session-cookie
//! guards for the local web workspace.

use axum::http::{HeaderMap, header};

/// Verifies that the HTTP `Host` header matches `kalnor.localhost:{port}`
/// exactly (DNS-rebinding protection).
#[must_use]
pub(super) fn host_ok(port: u16, headers: &HeaderMap) -> bool {
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|host| host == format!("kalnor.localhost:{port}"))
}

/// Verifies that the `Origin` header matches `http://kalnor.localhost:{port}`
/// exactly (CSRF and Cross-Site WebSocket Hijacking protection).
#[must_use]
pub(super) fn origin_ok(port: u16, headers: &HeaderMap) -> bool {
    headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|origin| origin == format!("http://kalnor.localhost:{port}"))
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
}
