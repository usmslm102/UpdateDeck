//! HTTPS requests for online checks.
//!
//! Rules every online adapter follows:
//! * metadata only (update feeds, store listings, registry versions): never an
//!   installer or other executable;
//! * HTTPS only, including every redirect;
//! * no cookies, no account, no machine identifiers: a generic User-Agent and
//!   only what the URL itself says;
//! * bounded: per-request timeout, response size limit, a few requests in
//!   flight, and cancellation between requests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use updatedeck_core::engine::ScanContext;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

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
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Status(404) => write!(f, "not found (HTTP 404)"),
            NetError::Status(429) => write!(f, "rate limited by the server (HTTP 429)"),
            NetError::Status(s) => write!(f, "server answered HTTP {s}"),
            NetError::Transport(e) => write!(f, "{e}"),
            NetError::NotHttps => write!(f, "the feed isn't served over HTTPS, so it isn't trusted"),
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
        let agent: Agent = Agent::config_builder()
            .tls_config(tls)
            .https_only(true)
            .max_redirects(6)
            .timeout_global(Some(timeout))
            .user_agent(USER_AGENT)
            .http_status_as_error(false)
            .build()
            .into();
        Self { agent }
    }

    /// GET a text document (UTF-8, gzip accepted) of at most `max_bytes`.
    pub fn get_text(&self, url: &str, max_bytes: u64) -> Result<Fetched, NetError> {
        if !url.trim_start().to_ascii_lowercase().starts_with("https://") {
            return Err(NetError::NotHttps);
        }
        let mut resp = self
            .agent
            .get(url)
            .header(
                "Accept",
                "application/json, application/xml, text/xml, text/yaml, text/plain, */*;q=0.5",
            )
            .call()
            .map_err(|e| NetError::Transport(describe(&e)))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(NetError::Status(status));
        }
        let final_url = {
            use ureq::ResponseExt;
            resp.get_uri().to_string()
        };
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
        if !url.trim_start().to_ascii_lowercase().starts_with("https://") {
            return Err(NetError::NotHttps);
        }
        let resp = self.agent.get(url).call().map_err(|e| NetError::Transport(describe(&e)))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(NetError::Status(status));
        }
        use ureq::ResponseExt;
        Ok(resp.get_uri().to_string())
    }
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
        if !url.trim_start().to_ascii_lowercase().starts_with("https://") {
            return Err(NetError::NotHttps);
        }
        let mut req = self.agent.get(url).header("Accept", "application/json");
        if let Some(e) = etag {
            req = req.header("If-None-Match", e);
        }
        if let Some(m) = last_modified {
            req = req.header("If-Modified-Since", m);
        }
        let mut resp = req.call().map_err(|e| NetError::Transport(describe(&e)))?;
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
    fn parallel_map_keeps_order() {
        let (ctx, _rx) = ScanContext::standalone(SourceId::VendorFeeds, Duration::from_secs(5));
        let items: Vec<u32> = (0..50).collect();
        let out = map_parallel(&items, 6, &ctx, |x| x * 2);
        assert_eq!(out, items.iter().map(|x| Some(x * 2)).collect::<Vec<_>>());
    }
}
