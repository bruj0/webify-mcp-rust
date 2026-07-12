//! HTTP fetch with browser-like headers, gzip, and timeout.
//!
//! Direct port of `fetch_page` in `webify.py`. The reqwest client is built
//! once and reused across calls via `OnceCell` to amortise TLS handshakes.

use crate::error::WebifyError;
use reqwest::header::{HeaderMap, ACCEPT, ACCEPT_LANGUAGE, USER_AGENT};
use std::time::Duration;

/// Public alias kept distinct from `FetchedBody` so the network layer can evolve
/// independently if we ever need streaming.
pub type FetchedPage = crate::fetch::FetchedBody;

const BROWSER_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Safari/537.36";

/// Single shared HTTP client. Lazy-initialised so tests don't pay for it
/// unless they actually fetch.
fn shared_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(BROWSER_UA)
            .gzip(true)
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .expect("reqwest client builder is infallible with these settings")
    })
}

/// Fetches `url` with browser-like headers, capping the response at `MAX_PAGE_BYTES`.
///
/// Returns `(body, content_type)`. Mirrors Python `fetch_page`.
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