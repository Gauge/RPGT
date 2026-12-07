//! Centralised HTTP client constructors with explicit network policies.
//!
//! Every production `ureq::Agent` in RPGT is created here so proxy, redirect,
//! TLS, and timeout rules stay in one place:
//!
//! - [`is_loopback_url`]: classifies HTTP/HTTPS URLs whose parsed host is
//!   loopback (`127.0.0.0/8`, `localhost`, or `[::1]`) so proxy and redirect
//!   policies never rely on string prefixes.
//! - [`loopback`]: for local/loopback traffic (managed `llama-server`, health
//!   checks, local service discovery). Loopback traffic must never go through a
//!   system proxy or follow a redirect. Managed translation traffic sets a
//!   short connect timeout only (no global or per-read timeout).
//! - [`external`]: for remote LLM endpoints, pinned downloads, and release
//!   checks. External traffic honours the system proxy by default (bypassing it
//!   for loopback URLs), disables automatic redirects (pinned downloads follow
//!   redirects manually only to origin-approved file hosts; release checks and
//!   LLM calls follow zero redirects), enforces HTTPS-only where required, and
//!   sets explicit connect and request timeouts.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

/// Returns `true` if `url` is an HTTP or HTTPS URL whose parsed host is
/// loopback (`127.0.0.0/8`, `localhost`, or `[::1]`).
pub fn is_loopback_url(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    let Some(scheme) = uri.scheme_str() else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let Some(host) = uri.host() else {
        return false;
    };
    if host.trim_end_matches('.').eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Some(v6) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return v6.parse::<Ipv6Addr>().is_ok_and(|ip| {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        });
    }
    host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

/// Options for [`loopback`] HTTP clients (never proxied, never follows redirects).
#[derive(Clone, Copy, Debug)]
pub struct LoopbackOpts {
    pub timeout_global: Option<Duration>,
    pub timeout_connect: Option<Duration>,
    pub http_status_as_error: bool,
    pub max_idle_connections: Option<usize>,
    pub max_idle_connections_per_host: Option<usize>,
}

impl Default for LoopbackOpts {
    fn default() -> Self {
        Self {
            timeout_global: None,
            timeout_connect: None,
            http_status_as_error: true,
            max_idle_connections: None,
            max_idle_connections_per_host: None,
        }
    }
}

/// Proxy policy for [`external`] HTTP clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyPolicy {
    /// Honour the system/environment proxy (`HTTP_PROXY`, `HTTPS_PROXY`, `NO_PROXY`).
    System,
    /// Bypass any configured proxy (for example, when talking to a loopback test origin).
    None,
}

/// Options for [`external`] HTTP clients.
#[derive(Clone, Copy, Debug)]
pub struct ExternalOpts {
    pub proxy: ProxyPolicy,
    /// `None` keeps `ureq`'s default redirect limit (10); `Some(0)` disables redirects.
    pub max_redirects: Option<u32>,
    pub https_only: bool,
    pub http_status_as_error: bool,
    pub timeout_global: Option<Duration>,
    pub timeout_connect: Option<Duration>,
    pub timeout_recv_response: Option<Duration>,
    pub timeout_per_read: Option<Duration>,
}

impl Default for ExternalOpts {
    fn default() -> Self {
        Self {
            proxy: ProxyPolicy::System,
            max_redirects: Some(0),
            https_only: true,
            http_status_as_error: true,
            timeout_global: None,
            timeout_connect: None,
            timeout_recv_response: None,
            timeout_per_read: None,
        }
    }
}

/// Build an HTTP client for loopback traffic: proxy disabled, redirects disabled.
pub fn loopback(opts: LoopbackOpts) -> ureq::Agent {
    let mut cfg = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(opts.http_status_as_error);
    if let Some(timeout) = opts.timeout_global {
        cfg = cfg.timeout_global(Some(timeout));
    }
    if let Some(timeout) = opts.timeout_connect {
        cfg = cfg.timeout_connect(Some(timeout));
    }
    if let Some(max_idle) = opts.max_idle_connections {
        cfg = cfg.max_idle_connections(max_idle);
    }
    if let Some(max_idle_per_host) = opts.max_idle_connections_per_host {
        cfg = cfg.max_idle_connections_per_host(max_idle_per_host);
    }
    cfg.build().new_agent()
}

/// Build an HTTP client for external traffic with explicit proxy, redirect,
/// HTTPS-only, and timeout policies.
pub fn external(opts: ExternalOpts) -> ureq::Agent {
    let mut cfg = ureq::Agent::config_builder()
        .https_only(opts.https_only)
        .http_status_as_error(opts.http_status_as_error);
    if opts.proxy == ProxyPolicy::None {
        cfg = cfg.proxy(None);
    }
    if let Some(max_redirects) = opts.max_redirects {
        cfg = cfg.max_redirects(max_redirects);
    }
    if let Some(timeout) = opts.timeout_global {
        cfg = cfg.timeout_global(Some(timeout));
    }
    if let Some(timeout) = opts.timeout_connect {
        cfg = cfg.timeout_connect(Some(timeout));
    }
    if let Some(timeout) = opts.timeout_recv_response {
        cfg = cfg.timeout_recv_response(Some(timeout));
    }
    if let Some(timeout) = opts.timeout_per_read {
        cfg = cfg.timeout_per_read(Some(timeout));
    }
    cfg.build().new_agent()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_policy_disables_proxy_and_redirects_and_applies_options() {
        let default_agent = loopback(LoopbackOpts::default());
        let cfg = default_agent.config();
        assert!(cfg.proxy().is_none());
        assert_eq!(cfg.max_redirects(), 0);
        assert!(!cfg.https_only());
        assert!(cfg.http_status_as_error());
        assert_eq!(cfg.timeouts().global, None);
        assert_eq!(cfg.timeouts().connect, None);
        assert_eq!(cfg.max_idle_connections(), 10);
        assert_eq!(cfg.max_idle_connections_per_host(), 3);

        let custom = loopback(LoopbackOpts {
            timeout_global: Some(Duration::from_secs(7)),
            timeout_connect: Some(Duration::from_secs(5)),
            http_status_as_error: false,
            max_idle_connections: Some(64),
            max_idle_connections_per_host: Some(32),
        });
        let cfg = custom.config();
        assert!(cfg.proxy().is_none());
        assert_eq!(cfg.max_redirects(), 0);
        assert!(!cfg.http_status_as_error());
        assert_eq!(cfg.timeouts().global, Some(Duration::from_secs(7)));
        assert_eq!(cfg.timeouts().connect, Some(Duration::from_secs(5)));
        assert_eq!(cfg.max_idle_connections(), 64);
        assert_eq!(cfg.max_idle_connections_per_host(), 32);
    }

    #[test]
    fn is_loopback_url_recognises_ipv4_localhost_and_ipv6_only() {
        for local in [
            "http://127.0.0.1",
            "http://127.0.0.1:8080/v1/chat/completions",
            "https://127.0.0.1:8443/v1",
            "http://127.0.0.2:1234",
            "http://127.255.255.254/a",
            "http://localhost",
            "http://localhost:11434/v1",
            "http://LOCALHOST:8080/v1",
            "http://localhost./v1",
            "https://localhost/api",
            "http://[::1]",
            "http://[::1]:8080/v1",
            "https://[::1]:443/x",
            "http://[::ffff:127.0.0.1]:8080/v1",
        ] {
            assert!(is_loopback_url(local), "expected loopback: {local}");
        }

        for remote in [
            "http://127.0.0.1.example.com",
            "http://127.0.0.1.example.com:8080/v1",
            "http://localhost.evil",
            "http://localhost.evil:8080/v1",
            "http://evil-localhost:8080",
            "http://128.0.0.1:8080",
            "http://192.168.1.1:8080",
            "http://[::2]:8080",
            "https://api.example.com/v1",
            "ftp://127.0.0.1/file",
            "127.0.0.1:8080",
            "not a url",
            "",
        ] {
            assert!(!is_loopback_url(remote), "expected non-loopback: {remote}");
        }
    }

    #[test]
    fn external_policy_applies_proxy_redirects_https_and_timeouts() {
        let strict = external(ExternalOpts {
            proxy: ProxyPolicy::System,
            max_redirects: Some(0),
            https_only: true,
            http_status_as_error: false,
            timeout_global: Some(Duration::from_secs(30)),
            timeout_connect: Some(Duration::from_secs(10)),
            timeout_recv_response: Some(Duration::from_secs(15)),
            timeout_per_read: Some(Duration::from_secs(5)),
        });
        let cfg = strict.config();
        assert_eq!(cfg.proxy(), ureq::Proxy::try_from_env().as_ref());
        assert_eq!(cfg.max_redirects(), 0);
        assert!(cfg.https_only());
        assert!(!cfg.http_status_as_error());
        assert_eq!(cfg.timeouts().global, Some(Duration::from_secs(30)));
        assert_eq!(cfg.timeouts().connect, Some(Duration::from_secs(10)));
        assert_eq!(cfg.timeouts().recv_response, Some(Duration::from_secs(15)));
        assert_eq!(cfg.timeout_per_read(), Some(Duration::from_secs(5)));

        let unproxied_default_redirects = external(ExternalOpts {
            proxy: ProxyPolicy::None,
            max_redirects: None,
            https_only: false,
            ..Default::default()
        });
        let cfg = unproxied_default_redirects.config();
        assert!(cfg.proxy().is_none());
        assert_eq!(cfg.max_redirects(), 10);
        assert!(!cfg.https_only());
        assert!(cfg.http_status_as_error());
        assert_eq!(cfg.timeouts().global, None);
    }
}
