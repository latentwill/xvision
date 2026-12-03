//! Host allowlist and same-origin guard (M-11).
//!
//! ## Threat model
//!
//! The auth layers trust loopback peers. Two things break that trust:
//!
//! - **DNS rebinding.** A hostile web page re-points its own DNS name to
//!   `127.0.0.1`. The browser then sends the page's requests to the local
//!   dashboard, which sees a loopback peer. The `Host` header still carries
//!   the attacker's name, so an allowlist on `Host` stops it.
//! - **Cross-site writes.** A page on another origin can send a
//!   state-changing request (a form post, or a no-cors fetch) without
//!   reading the response. Browsers label those with `Sec-Fetch-Site` and
//!   `Origin`, so state-changing methods require a same-origin request.
//!
//! A same-host reverse proxy also makes every internet request look like
//! loopback. [`is_trusted_loopback`] withdraws the loopback trust when the
//! request carries a forwarding header.
//!
//! ## Allowed hosts
//!
//! - `localhost`, `127.0.0.1` and `[::1]`, on any port. The port is not
//!   checked because the Vite dev proxy forwards the browser's `Host`
//!   (`localhost:5173`), and a rebinding page cannot send a loopback name.
//! - The bind IP itself, when the dashboard binds one specific address.
//! - Every entry in `XVN_DASHBOARD_ALLOWED_HOSTS` (comma-separated). An entry
//!   with a port (`box.tailnet.ts.net:8788`) must match exactly; an entry
//!   without a port (`xvision.example.com`) matches any port.
//!
//! Anything else gets `421 Misdirected Request`. Behind a reverse proxy, the
//! proxy must forward the original `Host` (Traefik, Caddy and cloudflared do
//! by default; nginx needs `proxy_set_header Host $host;`), and that name
//! must be in `XVN_DASHBOARD_ALLOWED_HOSTS`.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};

/// Env var with extra host names the dashboard answers to.
pub const ALLOWED_HOSTS_ENV: &str = "XVN_DASHBOARD_ALLOWED_HOSTS";

/// Headers a reverse proxy adds. When any is present the socket peer is the
/// proxy, not the client, so loopback trust does not apply.
const FORWARDING_HEADERS: [&str; 3] = ["x-forwarded-for", "forwarded", "x-real-ip"];

const LOOPBACK_NAMES: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

/// True when the request comes from this machine and did not pass through a
/// proxy. Only then may the auth layers skip their credential checks.
pub fn is_trusted_loopback(peer: IpAddr, headers: &HeaderMap) -> bool {
    peer.is_loopback() && !FORWARDING_HEADERS.iter().any(|name| headers.contains_key(*name))
}

/// The hosts this dashboard answers to. Cheap to clone.
#[derive(Clone, Debug)]
pub struct HostGuard {
    allowed: Arc<Vec<AllowedHost>>,
}

#[derive(Debug, PartialEq, Eq)]
struct AllowedHost {
    /// Lowercase host name, IPv6 literals in brackets.
    name: String,
    /// `None` matches any port.
    port: Option<u16>,
}

impl HostGuard {
    /// Allow the loopback names, the bind IP (if it is one specific address)
    /// and each comma-separated entry of `extra`.
    pub fn new(bind: &SocketAddr, extra: &str) -> Self {
        let mut allowed: Vec<AllowedHost> = LOOPBACK_NAMES
            .iter()
            .map(|name| AllowedHost {
                name: (*name).to_string(),
                port: None,
            })
            .collect();
        if !bind.ip().is_unspecified() && !bind.ip().is_loopback() {
            allowed.push(AllowedHost {
                name: host_name_for_ip(bind.ip()),
                port: None,
            });
        }
        for entry in extra.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            match split_host(entry) {
                Some((name, port)) => allowed.push(AllowedHost { name, port }),
                None => tracing::warn!(entry, "{ALLOWED_HOSTS_ENV}: ignoring malformed entry"),
            }
        }
        Self {
            allowed: Arc::new(allowed),
        }
    }

    /// Read the extra names from `XVN_DASHBOARD_ALLOWED_HOSTS`.
    pub fn from_env(bind: &SocketAddr) -> Self {
        Self::new(bind, &std::env::var(ALLOWED_HOSTS_ENV).unwrap_or_default())
    }

    /// True when the dashboard answers to more than the loopback names.
    pub fn has_extra_hosts(&self) -> bool {
        self.allowed.len() > LOOPBACK_NAMES.len()
    }

    fn allows(&self, host: &str) -> bool {
        let Some((name, port)) = split_host(host) else {
            return false;
        };
        self.allowed
            .iter()
            .any(|a| a.name == name && (a.port.is_none() || a.port == port))
    }

    fn check(&self, method: &Method, headers: &HeaderMap) -> Result<(), Rejection> {
        let host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .ok_or(Rejection::UnknownHost)?;
        if !self.allows(host) {
            return Err(Rejection::UnknownHost);
        }
        if is_safe_method(method) {
            return Ok(());
        }
        if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
            if site != "same-origin" && site != "none" {
                return Err(Rejection::CrossOrigin);
            }
        }
        if let Some(origin) = headers.get(header::ORIGIN) {
            let same = origin
                .to_str()
                .ok()
                .and_then(origin_authority)
                .is_some_and(|authority| authority.eq_ignore_ascii_case(host));
            if !same {
                return Err(Rejection::CrossOrigin);
            }
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Rejection {
    UnknownHost,
    CrossOrigin,
}

/// Axum middleware. Attach with `from_fn_with_state(guard, host_guard_middleware)`
/// as the outermost layer so it runs before the auth layers.
pub async fn host_guard_middleware(State(guard): State<HostGuard>, request: Request, next: Next) -> Response {
    match guard.check(request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(Rejection::UnknownHost) => {
            tracing::warn!(
                host = ?request.headers().get(header::HOST),
                "host_guard: rejected unknown Host (add it to {ALLOWED_HOSTS_ENV} if it is yours)",
            );
            (StatusCode::MISDIRECTED_REQUEST, "unknown Host header").into_response()
        }
        Err(Rejection::CrossOrigin) => {
            tracing::warn!(
                method = %request.method(),
                path = %request.uri().path(),
                origin = ?request.headers().get(header::ORIGIN),
                "host_guard: rejected cross-origin state-changing request",
            );
            (StatusCode::FORBIDDEN, "cross-origin request rejected").into_response()
        }
    }
}

fn is_safe_method(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

fn host_name_for_ip(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    }
}

/// Split `name[:port]` into a lowercase name and an optional port. IPv6
/// literals must be in brackets. Returns `None` for a malformed value.
fn split_host(host: &str) -> Option<(String, Option<u16>)> {
    let host = host.trim().to_ascii_lowercase();
    let (name, port) = if host.starts_with('[') {
        let end = host.find(']')?;
        let (name, rest) = host.split_at(end + 1);
        match rest {
            "" => (name, None),
            _ => (name, Some(rest.strip_prefix(':')?)),
        }
    } else {
        match host.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (host.as_str(), None),
        }
    };
    if name.is_empty() || name == "[]" {
        return None;
    }
    let port = match port {
        Some(p) => Some(p.parse::<u16>().ok()?),
        None => None,
    };
    Some((name.to_string(), port))
}

/// `https://Example.com:8443` -> `Example.com:8443`. `None` for `null` or a
/// value without a scheme.
fn origin_authority(origin: &str) -> Option<&str> {
    let (_, rest) = origin.split_once("://")?;
    let authority = rest.split('/').next()?;
    (!authority.is_empty()).then_some(authority)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn guard(extra: &str) -> HostGuard {
        HostGuard::new(&"127.0.0.1:8788".parse().unwrap(), extra)
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (name, value) in pairs {
            h.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        h
    }

    #[test]
    fn loopback_names_are_allowed() {
        let g = guard("");
        for host in [
            "localhost:8788",
            "127.0.0.1:8788",
            "[::1]:8788",
            "LOCALHOST:5173",
            "localhost",
        ] {
            assert_eq!(
                g.check(&Method::GET, &headers(&[("host", host)])),
                Ok(()),
                "{host}"
            );
        }
    }

    #[test]
    fn rebound_and_missing_hosts_are_rejected() {
        let g = guard("");
        for host in [
            "evil.example:8788",
            "evil.example",
            "127.0.0.1.evil.example:8788",
            "localhost:notaport",
            "[::1",
        ] {
            assert_eq!(
                g.check(&Method::GET, &headers(&[("host", host)])),
                Err(Rejection::UnknownHost),
                "{host}"
            );
        }
        assert_eq!(
            g.check(&Method::GET, &HeaderMap::new()),
            Err(Rejection::UnknownHost)
        );
    }

    #[test]
    fn configured_hosts_are_allowed() {
        let g = guard(" xvision.example.com , box.tailnet.ts.net:8788,");
        assert!(g.has_extra_hosts());
        assert!(g.allows("xvision.example.com"));
        assert!(g.allows("Xvision.Example.com:443"));
        assert!(g.allows("box.tailnet.ts.net:8788"));
        assert!(!g.allows("box.tailnet.ts.net:9999"));
        assert!(!g.allows("other.example.com"));
        assert!(!guard("").has_extra_hosts());
    }

    #[test]
    fn specific_bind_ip_is_allowed_but_unspecified_is_not() {
        let tailnet = HostGuard::new(&"100.64.0.7:8788".parse().unwrap(), "");
        assert!(tailnet.allows("100.64.0.7:8788"));
        let any = HostGuard::new(&"0.0.0.0:8788".parse().unwrap(), "");
        assert!(!any.allows("0.0.0.0:8788"));
        assert!(!any.has_extra_hosts());
    }

    #[test]
    fn same_origin_writes_are_allowed() {
        let g = guard("");
        let h = headers(&[
            ("host", "localhost:5173"),
            ("origin", "http://localhost:5173"),
            ("sec-fetch-site", "same-origin"),
        ]);
        assert_eq!(g.check(&Method::POST, &h), Ok(()));
    }

    #[test]
    fn non_browser_writes_without_origin_headers_are_allowed() {
        let g = guard("");
        assert_eq!(
            g.check(&Method::DELETE, &headers(&[("host", "127.0.0.1:8788")])),
            Ok(())
        );
    }

    #[test]
    fn cross_origin_writes_are_rejected() {
        let g = guard("");
        let cases: [&[(&'static str, &str)]; 4] = [
            &[("host", "localhost:8788"), ("sec-fetch-site", "cross-site")],
            &[("host", "localhost:8788"), ("sec-fetch-site", "same-site")],
            &[("host", "localhost:8788"), ("origin", "http://localhost:3000")],
            &[("host", "localhost:8788"), ("origin", "null")],
        ];
        for case in cases {
            assert_eq!(
                g.check(&Method::POST, &headers(case)),
                Err(Rejection::CrossOrigin),
                "{case:?}"
            );
        }
    }

    #[test]
    fn cross_origin_reads_are_not_blocked_here() {
        // The browser's same-origin policy keeps the response from the page.
        let g = guard("");
        let h = headers(&[("host", "localhost:8788"), ("sec-fetch-site", "cross-site")]);
        assert_eq!(g.check(&Method::GET, &h), Ok(()));
    }

    #[test]
    fn forwarding_headers_withdraw_loopback_trust() {
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        assert!(is_trusted_loopback(lo, &HeaderMap::new()));
        assert!(is_trusted_loopback("::1".parse().unwrap(), &HeaderMap::new()));
        for name in ["x-forwarded-for", "forwarded", "x-real-ip"] {
            assert!(
                !is_trusted_loopback(lo, &headers(&[(name, "203.0.113.5")])),
                "{name}"
            );
        }
        assert!(!is_trusted_loopback(
            "203.0.113.5".parse().unwrap(),
            &HeaderMap::new()
        ));
    }

    #[test]
    fn split_host_handles_ipv6_and_ports() {
        assert_eq!(split_host("[::1]:8788"), Some(("[::1]".into(), Some(8788))));
        assert_eq!(split_host("[::1]"), Some(("[::1]".into(), None)));
        assert_eq!(split_host("[::1]x"), None);
        assert_eq!(split_host(":8788"), None);
        assert_eq!(split_host("host:"), None);
    }
}
