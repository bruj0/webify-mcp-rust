//! HTTP fetch and fallback strategies.
//!
//! `http` — primary `fetch_page` with browser-like headers + gzip.
//! `fallback` — Wayback, Google cache, raw-source rewrites, OpenAPI spec shims.
//!
//! Mirrors `_fallback_fetch` / `fetch_page` / `_try_*` in `webify.py`.

pub mod fallback;
pub mod http;

pub use fallback::{fallback_fetch, openapi_to_html, terraform_raw_url};
pub use http::{fetch_page, FetchedPage};

use crate::config::MAX_PAGE_BYTES;
use crate::error::WebifyError;

/// Result of a successful fetch: the HTML body (capped) and the Content-Type header.
///
/// Mirrors the `(html, content_type)` tuple returned by Python `fetch_page`.
#[derive(Debug, Clone)]
pub struct FetchedBody {
    /// Decoded HTML / markdown / JSON text, truncated to `MAX_PAGE_BYTES`.
    pub body: String,
    /// `Content-Type` header value (defaults to `text/html` if missing).
    pub content_type: String,
}

impl FetchedBody {
    /// True if the body is HTML-ish (HTML or XHTML).
    pub fn is_html(&self) -> bool {
        let ct = self.content_type.to_ascii_lowercase();
        ct.contains("text/html") || ct.contains("application/xhtml")
    }

    /// True if the body is JSON.
    pub fn is_json(&self) -> bool {
        self.content_type.to_ascii_lowercase().contains("json")
    }

    /// True if the body looks like Markdown (heuristic: no HTML tags, has `#` headings).
    pub fn looks_like_markdown(&self) -> bool {
        !self.body.contains('<') && self.body.contains('\n') && self.body.contains('#')
    }
}

/// Reads at most `MAX_PAGE_BYTES` from a byte slice, then UTF-8 decodes (lossy).
///
/// Matches Python: `response.read(MAX_PAGE_BYTES).decode('utf-8', errors='ignore')`.
pub fn decode_capped(raw: &[u8]) -> String {
    let capped = if raw.len() > MAX_PAGE_BYTES {
        &raw[..MAX_PAGE_BYTES]
    } else {
        raw
    };
    String::from_utf8_lossy(capped).into_owned()
}

/// Convenience: wrap an upstream error with the URL for context.
pub fn map_fetch_error(url: &str, e: reqwest::Error) -> WebifyError {
    WebifyError::Fetch {
        url: url.to_string(),
        source: e,
    }
}