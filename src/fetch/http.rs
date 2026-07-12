//! HTTP fetch with browser-like headers, gzip, and timeout.
//!
//! Direct port of `fetch_page` in `webify.py`. The reqwest client is built
//! once and reused across calls via `OnceLock` to amortise TLS handshakes.
//!
//! ## Why a shared client?
//!
//! `reqwest::Client` is expensive to build: it allocates a TLS connector,
//! configures DNS resolution, and sets up the connection pool. Building one
//! per call would add 5-10ms of overhead per fetch, which dominates the
//! warm-cache lookup budget of ~5ms.
//!
//! ## Why browser-like headers?
//!
//! Many sites (Cloudflare-fronted, anti-bot WAFs) reject requests with
//! default Go/Python user agents. Sending a real Chrome UA + Accept + Accept-
//! Language gets us a 200 in cases where the default would 403.
//!
//! Mirrors `fetch_page` in `webify.py`.

use crate::error::WebifyError;
use reqwest::header::{HeaderMap, ACCEPT, ACCEPT_LANGUAGE, USER_AGENT};
use std::time::Duration;

/// Public alias kept distinct from `FetchedBody` so the network layer can evolve
/// independently if we ever need streaming.
///
/// Right now it's a pure type alias, but keeping the indirection means a future
/// change to `FetchedPage` (e.g. adding a `final_url` after redirects) doesn't
/// have to ripple through every caller.
pub type FetchedPage = crate::fetch::FetchedBody;

/// Chrome 125 user agent string. Recent enough that CDNs treat us as a real
/// browser; old enough that the string is stable and well-known.
const BROWSER_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Safari/537.36";

/// Returns the process-wide shared `reqwest::Client`, building it on first use.
///
/// # Why this exists
///
/// `reqwest::Client::builder` allocates a TLS connector, configures DNS, and
/// sets up a connection pool. Doing that on every fetch would add 5-10ms of
/// overhead per call, which dominates the warm-cache lookup budget of ~5ms.
/// Sharing one client across the process amortises all of that.
///
/// # Why `OnceLock` over `lazy_static!` / `OnceCell`
///
/// `OnceLock` is in `std::sync` (no extra dep), lock-free on the fast path,
/// and gives a `&'static` reference back, so callers don't need to clone the
/// client. The first call to `shared_client()` pays the build cost; every
/// subsequent call is a single atomic load.
///
/// # Safety of `.expect`
///
/// `Client::builder().build()` only panics on truly malformed configuration
/// (e.g. invalid redirect policy). UA / timeout / gzip are all infallible
/// in current `reqwest`. If a future `reqwest` version changes that, the
/// panic will surface immediately on first fetch, not in a worker thread.
///
/// # Returns
///
/// A `&'static reqwest::Client`. The same instance for the lifetime of the
/// process.
fn shared_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(BROWSER_UA)
            .gzip(true)
            // Total request budget: 20s. Generous because some sites (docs
            // search pages, PDFs) are slow on first byte.
            .timeout(Duration::from_secs(20))
            // Connect-only budget: 10s. Tunnels that hang at the TCP layer
            // fail faster this way.
            .connect_timeout(Duration::from_secs(10))
            .build()
            .expect("reqwest client builder is infallible with these settings")
    })
}

/// Fetches `url` with browser-like headers, capping the response at
/// `MAX_PAGE_BYTES` (defined in `config.rs`).
///
/// # Arguments
///
/// * `url`, the absolute URL to GET. Must include scheme (`https://` or
///   `http://`). Relative paths are not resolved.
///
/// # Returns
///
/// `Ok(FetchedPage)` on success, with the decoded body capped at
/// `MAX_PAGE_BYTES` and the `Content-Type` header value. `Err(WebifyError)`
/// on any failure: connection refused, TLS handshake, timeout, non-2xx
/// status, etc.
///
/// # Errors
///
/// * `WebifyError::HttpStatus`, returned for any non-2xx response (3xx, 4xx,
///   5xx). The status code and URL are attached for debugging.
/// * `WebifyError::Fetch`, returned for any transport-level failure (DNS,
///   TCP, TLS, request build, body read). The `reqwest::Error` source is
///   attached.
///
/// # Edge cases
///
/// * **Redirects**: `reqwest` follows up to 10 redirects by default. The
///   `final_url` is not currently captured on `FetchedPage`; if you need it,
///   use `response.url()` and extend `FetchedPage`.
/// * **Large responses**: truncated to `MAX_PAGE_BYTES` before UTF-8 decode.
///   Truncation can land mid-multi-byte char; the lossy decode in
///   `decode_capped` substitutes U+FFFD rather than failing, so downstream
///   extraction sees valid UTF-8.
/// * **Missing `Content-Type`**: defaults to `text/html`. Most servers send
///   it but a few don't, and the readability extractor is HTML-only.
/// * **gzip**: enabled on the client, so the server may send a gzipped body
///   that `reqwest` decompresses transparently.
///
/// Mirrors Python `fetch_page`.
pub async fn fetch_page(url: &str) -> Result<FetchedPage, WebifyError> {
    let mut headers = HeaderMap::new();
    headers.insert(
        USER_AGENT,
        BROWSER_UA.parse().expect("static UA parses"),
    );
    headers.insert(
        ACCEPT,
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
            .parse()
            .unwrap(),
    );
    headers.insert(ACCEPT_LANGUAGE, "en-US,en;q=0.9".parse().unwrap());

    let response = shared_client()
        .get(url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| super::map_fetch_error(url, e))?;

    let status = response.status();
    if !status.is_success() {
        return Err(WebifyError::HttpStatus {
            status: status.as_u16(),
            url: url.to_string(),
        });
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/html")
        .to_string();

    // Cap bytes before decoding to mirror Python's `response.read(MAX_PAGE_BYTES)`.
    // Truncation can land mid-multi-byte char; the lossy decode in `decode_capped`
    // substitutes U+FFFD rather than failing, so downstream extraction sees valid UTF-8.
    let raw = response
        .bytes()
        .await
        .map_err(|e| super::map_fetch_error(url, e))?;
    let body = super::decode_capped(&raw);

    Ok(FetchedPage { body, content_type })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MAX_PAGE_BYTES;

    #[test]
    fn decode_capped_truncates_at_limit() {
        let big = vec![b'a'; MAX_PAGE_BYTES + 100];
        let s = super::super::decode_capped(&big);
        assert_eq!(s.len(), MAX_PAGE_BYTES);
    }

    #[test]
    fn decode_capped_passes_through_small_input() {
        let s = super::super::decode_capped(b"<html></html>");
        assert_eq!(s, "<html></html>");
    }

    #[test]
    fn decode_capped_handles_invalid_utf8() {
        // 0xFF is invalid UTF-8 start byte; should be replaced not panic.
        let s = super::super::decode_capped(&[0xFF, b'a', 0xFF]);
        assert!(s.contains('a'));
    }

    #[test]
    fn fetched_body_html_detection() {
        let html = FetchedPage {
            body: "<html>".into(),
            content_type: "text/html; charset=utf-8".into(),
        };
        assert!(html.is_html());
        assert!(!html.is_json());

        let xhtml = FetchedPage {
            body: "<html/>".into(),
            content_type: "application/xhtml+xml".into(),
        };
        assert!(xhtml.is_html());

        let json = FetchedPage {
            body: "{}".into(),
            content_type: "application/json".into(),
        };
        assert!(json.is_json());
        assert!(!json.is_html());
    }

    #[test]
    fn fetched_body_markdown_heuristic() {
        let md = FetchedPage {
            body: "# Heading\n\nPara".into(),
            content_type: "text/markdown".into(),
        };
        assert!(md.looks_like_markdown());

        let html = FetchedPage {
            body: "<h1>Heading</h1>".into(),
            content_type: "text/html".into(),
        };
        assert!(!html.looks_like_markdown());
    }
}