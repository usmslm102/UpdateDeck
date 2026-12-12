//! HTTPS requests for online checks.
//!
//! Rules every online adapter follows:
//! * metadata only (update feeds, store listings, registry versions): never an
//!   installer or other executable;
//! * HTTPS only, including every redirect;
//! * public internet only: an address an app's Info.plist names must not
//!   reach this computer or its local network. Redirects are followed here,
//!   not by the HTTP library, so every address (the first and each
//!   redirect) is checked before it is requested, and every connection
//!   whose name resolves to a loopback, private, link-local or other
//!   non-public address is refused. With a proxy set in the environment the
//!   proxy resolves names, so only address literals and local names can be
//!   refused;
//! * no cookies, no account, no machine identifiers: a generic User-Agent and
//!   only what the URL itself says;
//! * bounded: per-request timeout, response size limit, a few requests in
//!   flight, and cancellation between requests.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use updatedeck_core::engine::ScanContext;
use ureq::Agent;
use ureq::config::Config;
use ureq::http::Uri;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

pub const USER_AGENT: &str = concat!("UpdateDeck/", env!("CARGO_PKG_VERSION"));

/// Default response size limit: feeds and registry documents are small.
pub const MAX_BODY: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// The server answered with an HTTP error status.
    Status(u16),
    /// Connection, TLS, timeout or size-limit failure.
    Transport(String),
    /// The URL isn't HTTPS, so it isn't trusted as an update feed.
    NotHttps,
    /// The URL points at this computer or a local network.
    NotPublic,
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Status(404) => write!(f, "not found (HTTP 404)"),
            NetError::Status(429) => write!(f, "rate limited by the server (HTTP 429)"),
            NetError::Status(s) => write!(f, "server answered HTTP {s}"),
            NetError::Transport(e) => write!(f, "{e}"),
            NetError::NotHttps => write!(f, "the feed isn't served over HTTPS, so it isn't trusted"),
            NetError::NotPublic => write!(
                f,
                "the address points at this computer or a local network, which UpdateDeck doesn't contact"
            ),
        }
    }
}

/// A fetched document.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub body: String,
    /// URL after redirects.
    pub final_url: String,
}

#[derive(Clone)]
pub struct Http {
    agent: Agent,
}

impl Http {
    // ring's provider is deprecated only because it lacks post-quantum key
    // exchange; the alternative (aws-lc) needs cmake/NASM to build on Windows.
    #[allow(deprecated)]
    pub fn new(timeout: Duration) -> Self {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        let config = Agent::config_builder()
            .tls_config(tls)
            .https_only(true)
            // Redirects are followed by `call`, which checks each address.
            .max_redirects(0)
            .timeout_global(Some(timeout))
            .user_agent(USER_AGENT)
            .http_status_as_error(false)
            .build();
        let agent = Agent::with_parts(config, DefaultConnector::default(), PublicOnly::default());
        Self { agent }
    }

    /// GET a text document (UTF-8, gzip accepted) of at most `max_bytes`.
    pub fn get_text(&self, url: &str, max_bytes: u64) -> Result<Fetched, NetError> {
        let (mut resp, final_url) = self.call(url, |u| {
            self.agent.get(u).header(
                "Accept",
                "application/json, application/xml, text/xml, text/yaml, text/plain, */*;q=0.5",
            )
        })?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(NetError::Status(status));
        }
        let body = resp
            .body_mut()
            .with_config()
            .limit(max_bytes)
            .read_to_string()
            .map_err(|e| NetError::Transport(describe(&e)))?;
        Ok(Fetched { body, final_url })
    }
}

impl Http {
    /// Where a URL ends up after redirects, without reading the page.
    pub fn final_url(&self, url: &str) -> Result<String, NetError> {
        let (resp, final_url) = self.call(url, |u| self.agent.get(u))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(NetError::Status(status));
        }
        Ok(final_url)
    }

    /// Send a GET built by `request`, following up to [`MAX_REDIRECTS`]
    /// redirects. Each address is checked with [`check_url`] before it is
    /// requested. Returns the final response and its address.
    fn call(
        &self,
        url: &str,
        request: impl Fn(&str) -> ureq::RequestBuilder<ureq::typestate::WithoutBody>,
    ) -> Result<(ureq::http::Response<ureq::Body>, String), NetError> {
        let mut current = url.trim().to_string();
        for _ in 0..=MAX_REDIRECTS {
            check_url(&current)?;
            let resp = request(&current).call().map_err(|e| NetError::Transport(describe(&e)))?;
            if !matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                return Ok((resp, current));
            }
            let location = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| NetError::Transport("redirected without an address".into()))?;
            current = resolve_location(&current, location)
                .ok_or_else(|| NetError::Transport("redirected to an address that couldn't be read".into()))?;
        }
        Err(NetError::Transport("too many redirects".into()))
    }
}

const MAX_REDIRECTS: usize = 6;

/// The absolute address a `Location` header points to, relative to `base`
/// (RFC 3986 section 5.2: query-only and fragment-only references, `.` and
/// `..` segments).
pub fn resolve_location(base: &str, location: &str) -> Option<String> {
    let location = location.trim();
    if location.is_empty() || location.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    // An absolute reference: `scheme:` before any `/ ? #`.
    if let Some(i) = location.find(':')
        && location[..i]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
        && location[..i].starts_with(|c: char| c.is_ascii_alphabetic())
    {
        let (scheme, rest) = location.split_at(i + 1);
        return Some(format!("{scheme}{}", with_clean_path(rest)?));
    }
    let scheme_end = base.find("://")? + 3;
    let after = &base[scheme_end..];
    let authority_end = scheme_end + after.find(['/', '?', '#']).unwrap_or(after.len());
    if let Some(rest) = location.strip_prefix("//") {
        return Some(format!(
            "{}{}",
            &base[..scheme_end - 2],
            with_clean_path(&format!("//{rest}"))?
        ));
    }
    let origin = &base[..authority_end];
    let base_rest = &base[authority_end..];
    let base_path = base_rest.split(['?', '#']).next().unwrap_or("");
    let base_path = if base_path.is_empty() { "/" } else { base_path };
    let (loc_path, loc_tail) = location.split_at(location.find(['?', '#']).unwrap_or(location.len()));
    let path = if loc_path.is_empty() {
        // `?query` or `#fragment`: the same resource.
        if loc_tail.starts_with('#') {
            let base_query = base_rest.split('#').next().unwrap_or("");
            return Some(format!("{origin}{base_query}{loc_tail}"));
        }
        base_path.to_string()
    } else if loc_path.starts_with('/') {
        remove_dot_segments(loc_path)
    } else {
        let dir = base_path.rfind('/').map_or("/", |i| &base_path[..=i]);
        remove_dot_segments(&format!("{dir}{loc_path}"))
    };
    Some(format!("{origin}{path}{loc_tail}"))
}

/// `//authority/path?q` with the path's dot segments removed.
fn with_clean_path(rest: &str) -> Option<String> {
    let Some(r) = rest.strip_prefix("//") else {
        return Some(rest.to_string());
    };
    let auth_end = r.find(['/', '?', '#']).unwrap_or(r.len());
    let (auth, tail) = r.split_at(auth_end);
    let (path, q) = tail.split_at(tail.find(['?', '#']).unwrap_or(tail.len()));
    Some(format!(
        "//{auth}{}{q}",
        if path.is_empty() {
            String::new()
        } else {
            remove_dot_segments(path)
        }
    ))
}

/// RFC 3986 section 5.2.4, for an absolute path. Empty segments (`//`) are
/// kept; a final `.` or `..` leaves a trailing slash.
fn remove_dot_segments(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    let last = segments.len().saturating_sub(1);
    for (i, seg) in segments.iter().enumerate() {
        match *seg {
            "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
        if matches!(*seg, "." | "..") && i == last {
            out.push("");
        }
    }
    format!("/{}", out.join("/"))
}

/// Result of a conditional GET.
#[derive(Debug, Clone)]
pub enum Conditional<T> {
    /// The server's copy hasn't changed since the given validators (HTTP 304).
    NotModified,
    Fetched {
        body: T,
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

impl Http {
    /// GET with `If-None-Match` / `If-Modified-Since`, so an unchanged
    /// document costs one small request. A changed one is handed to `read`
    /// as a stream (at most `max_bytes`), so a large document never has to
    /// sit in memory whole.
    pub fn get_conditional<T>(
        &self,
        url: &str,
        max_bytes: u64,
        etag: Option<&str>,
        last_modified: Option<&str>,
        read: impl FnOnce(&mut dyn std::io::Read) -> Result<T, String>,
    ) -> Result<Conditional<T>, NetError> {
        let (mut resp, _) = self.call(url, |u| {
            let mut req = self.agent.get(u).header("Accept", "application/json");
            if let Some(e) = etag {
                req = req.header("If-None-Match", e);
            }
            if let Some(m) = last_modified {
                req = req.header("If-Modified-Since", m);
            }
            req
        })?;
        let status = resp.status().as_u16();
        if status == 304 {
            return Ok(Conditional::NotModified);
        }
        if !(200..300).contains(&status) {
            return Err(NetError::Status(status));
        }
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        let (etag, last_modified) = (header("etag"), header("last-modified"));
        let mut reader = resp.body_mut().with_config().limit(max_bytes).reader();
        let body = read(&mut reader).map_err(NetError::Transport)?;
        Ok(Conditional::Fetched {
            body,
            etag,
            last_modified,
        })
    }
}

/// HTTPS, and not an address literal or name for this computer or a local
/// network. Names are checked again when they resolve ([`PublicOnly`]).
fn check_url(url: &str) -> Result<(), NetError> {
    let url = url.trim_start();
    let Some(rest) = url.get(..8).filter(|p| p.eq_ignore_ascii_case("https://")).map(|_| &url[8..]) else {
        return Err(NetError::NotHttps);
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = host_port.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    // Resolvers disagree on legacy integer, shortened, octal and hex IPv4
    // spellings. Accept numeric hosts only if Rust parsed a canonical IP.
    if let Ok(ip) = host.parse::<IpAddr>() {
        return if is_public(ip) { Ok(()) } else { Err(NetError::NotPublic) };
    }
    let numeric = host.split('.').all(|part| match part.strip_prefix("0x") {
        Some(hex) => hex.bytes().all(|b| b.is_ascii_hexdigit()),
        None => part.bytes().all(|b| b.is_ascii_digit()),
    });
    if numeric
        || host.contains(['%', ':'])
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return Err(NetError::NotPublic);
    }
    Ok(())
}

/// Whether an address is on the public internet.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_v4(v4);
            }
            let s = v6.segments();
            // NAT64 (64:ff9b::/96) carries an IPv4 address.
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return is_public_v4(Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8));
            }
            // 6to4 (2002::/16) carries an IPv4 address too.
            if s[0] == 0x2002 {
                return is_public_v4(Ipv4Addr::new((s[1] >> 8) as u8, s[1] as u8, (s[2] >> 8) as u8, s[2] as u8));
            }
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // unique local
                || (s[0] & 0xffc0) == 0xfe80 // link-local
                || (s[0] & 0xffc0) == 0xfec0 // site-local (deprecated)
                || (s[0] == 0x2001 && s[1] < 0x0200) // IETF special purpose: Teredo, benchmarking, ORCHID…
                || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
                || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001) // local-use NAT64
                || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0) // discard-only
                || (s[0] == 0x3fff && s[1] < 0x1000) // documentation (2024)
                || v6 == Ipv6Addr::from_bits(1))
        }
    }
}

fn is_public_v4(v4: Ipv4Addr) -> bool {
    let [a, b, ..] = v4.octets();
    !(v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || a == 0
        || (a == 100 && (64..128).contains(&b)) // shared address space (CGNAT)
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || a >= 240)
}

/// Resolves names as usual, then drops non-public addresses, so neither a
/// URL nor a redirect can reach this computer or the local network through
/// DNS. Proxy addresses (not HTTPS URLs) are left alone: a proxy on the
/// local network is the person's own setting.
#[derive(Debug, Default)]
struct PublicOnly {
    inner: DefaultResolver,
}

impl Resolver for PublicOnly {
    fn resolve(&self, uri: &Uri, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addrs = self.inner.resolve(uri, config, timeout)?;
        if uri.scheme_str() != Some("https") {
            return Ok(addrs);
        }
        let mut public = self.empty();
        for a in addrs.iter().filter(|a| is_public(a.ip())) {
            public.push(*a);
        }
        if public.is_empty() {
            return Err(ureq::Error::Io(std::io::Error::other(
                "the address points at this computer or a local network, which UpdateDeck doesn't contact",
            )));
        }
        Ok(public)
    }
}

fn describe(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Timeout(_) => "the request timed out".into(),
        ureq::Error::HostNotFound => "couldn't find the server (offline?)".into(),
        ureq::Error::ConnectionFailed => "couldn't connect (offline?)".into(),
        ureq::Error::RequireHttpsOnly(_) => "redirected to a non-HTTPS address".into(),
        ureq::Error::BodyExceedsLimit(_) => "the response was unexpectedly large".into(),
        ureq::Error::TooManyRedirects => "too many redirects".into(),
        other => other.to_string(),
    }
}

/// Run `f` over `items` with at most `workers` in flight. Items not started
/// because the scan was cancelled or ran out of time come back as `None`.
pub fn map_parallel<T, R, F>(items: &[T], workers: usize, ctx: &ScanContext, f: F) -> Vec<Option<R>>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    let results: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..workers.clamp(1, items.len().max(1)) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= items.len() || ctx.check_cancelled().is_err() {
                        break;
                    }
                    let r = f(&items[i]);
                    *results[i].lock().unwrap() = Some(r);
                }
            });
        }
    });
    results.into_iter().map(|m| m.into_inner().unwrap()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use updatedeck_core::model::SourceId;

    #[test]
    fn refuses_plain_http() {
        let http = Http::new(Duration::from_secs(1));
        assert_eq!(
            http.get_text("http://example.com/appcast.xml", 10).unwrap_err(),
            NetError::NotHttps
        );
    }

    #[test]
    fn refuses_local_addresses() {
        for url in [
            "https://localhost/feed.xml",
            "https://127.0.0.1/feed.xml",
            "https://10.0.0.8:8443/feed.xml",
            "https://192.168.1.1/",
            "https://169.254.169.254/latest/meta-data/",
            "https://[::1]/",
            "https://[fd00::1]/",
            "https://router.local/",
            "https://user@127.0.0.1/",
            "https://0x7f000001/",
            "https://127.1/",
            "https://0177.0.0.1/",
            "https://2130706433/",
            "https://0X7F.0.0.1./",
            "https://%31%32%37.0.0.1/",
        ] {
            assert_eq!(check_url(url), Err(NetError::NotPublic), "{url}");
        }
        for url in [
            "https://140.82.112.3/",
            "https://[2606:4700::1111]/",
            "https://0x123.example.org/",
        ] {
            assert_eq!(check_url(url), Ok(()), "{url}");
        }
        assert!(is_public("140.82.112.3".parse().unwrap()));
        assert!(!is_public("100.100.1.1".parse().unwrap()));
        assert!(!is_public("::ffff:10.1.2.3".parse().unwrap()));
        assert!(!is_public("64:ff9b::a00:1".parse().unwrap()));
        assert!(is_public("2606:4700::1111".parse().unwrap()));
        for ip in [
            "64:ff9b:1::1",
            "2001:2::1",
            "2001::1",
            "100::1",
            "2002:c0a8:101::1",
            "fec0::1",
            "3fff::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        assert!(is_public("2002:8c52:7003::1".parse().unwrap()), "6to4 of a public address");
    }

    #[test]
    fn redirect_locations() {
        let base = "https://github.com/o/r/releases/latest";
        assert_eq!(
            resolve_location(base, "https://github.com/o/r/releases/tag/v1").as_deref(),
            Some("https://github.com/o/r/releases/tag/v1")
        );
        assert_eq!(
            resolve_location(base, "/o/r/releases").as_deref(),
            Some("https://github.com/o/r/releases")
        );
        assert_eq!(
            resolve_location(base, "tag/v2").as_deref(),
            Some("https://github.com/o/r/releases/tag/v2")
        );
        assert_eq!(
            resolve_location(base, "//cdn.example.com/x").as_deref(),
            Some("https://cdn.example.com/x")
        );
        assert_eq!(resolve_location(base, "https://a b"), None);
        // Query-only stays on the same resource; dot segments resolve.
        let feed = "https://h.example/a/b/feed.xml?old=1";
        assert_eq!(
            resolve_location(feed, "?sig=2").as_deref(),
            Some("https://h.example/a/b/feed.xml?sig=2")
        );
        assert_eq!(
            resolve_location(feed, "../c/f.xml").as_deref(),
            Some("https://h.example/a/c/f.xml")
        );
        assert_eq!(
            resolve_location(feed, "./f.xml?x=1").as_deref(),
            Some("https://h.example/a/b/f.xml?x=1")
        );
        assert_eq!(resolve_location(feed, "/x/../../y").as_deref(), Some("https://h.example/y"));
        assert_eq!(resolve_location(feed, "..").as_deref(), Some("https://h.example/a/"));
        assert_eq!(resolve_location(feed, "/a//.").as_deref(), Some("https://h.example/a//"));
        assert_eq!(resolve_location(feed, "/a//b/..").as_deref(), Some("https://h.example/a//"));
        assert_eq!(resolve_location(feed, "/..").as_deref(), Some("https://h.example/"));
        assert_eq!(resolve_location(feed, "/a/./b").as_deref(), Some("https://h.example/a/b"));
        assert_eq!(
            resolve_location(feed, "#frag").as_deref(),
            Some("https://h.example/a/b/feed.xml?old=1#frag")
        );
        assert_eq!(
            resolve_location("https://h.example", "f.xml").as_deref(),
            Some("https://h.example/f.xml")
        );
        assert_eq!(
            resolve_location(feed, "https://cdn.example/p/../q?z").as_deref(),
            Some("https://cdn.example/q?z")
        );
        // Each hop is checked: a redirect to a local address is refused.
        assert_eq!(
            check_url(&resolve_location(base, "https://127.0.0.1/admin").unwrap()),
            Err(NetError::NotPublic)
        );
    }

    #[test]
    fn parallel_map_keeps_order() {
        let (ctx, _rx) = ScanContext::standalone(SourceId::VendorFeeds, Duration::from_secs(5));
        let items: Vec<u32> = (0..50).collect();
        let out = map_parallel(&items, 6, &ctx, |x| x * 2);
        assert_eq!(out, items.iter().map(|x| Some(x * 2)).collect::<Vec<_>>());
    }
}
