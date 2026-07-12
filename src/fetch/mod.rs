//! HTTP fetch and fallback strategies.
//!
//! This module is the entry point for everything network-related. Callers
//! (typically `graph::build_graph`) start at `http::fetch_page` and only fall
//! back to `fallback::fallback_fetch` if the primary fetch returned an empty
//! or low-confidence body.
//!
//! ## Module layout
//!
/// * `http`, the primary fetch path. One browser-like GET, with gzip,
///   reasonable timeouts, and a 3MB body cap. Used for ~90% of pages.
/// * `fallback`, the cascade. OpenAPI spec shim, raw-source rewrite (Terraform),
///   Wayback Machine, Google cache. Tries each in order, returns the first hit.
///
/// ## Call flow
///
/// ```text
/// graph::build_graph(url)
///   -> http::fetch_page(url)
///        Ok(html) -> extract_main_content(html)
///        Err(_)  -> fallback::fallback_fetch(url)
///                     None                          -> fallback_needed
///                     Some(FetchedBody)             -> extract_main_content(html)
/// ```
///
/// ## Why a shared `FetchedBody`?
///
/// Both `http::fetch_page` and `fallback::fallback_fetch` return the same
/// shape: a body string + content type. `FetchedBody` is the unified return
/// type so callers don't have to branch on which path produced the page.
/// Convenience methods (`is_html`, `is_json`, `looks_like_markdown`) let
/// downstream code make extraction decisions without re-parsing the
/// Content-Type header.
///
/// Mirrors `_fallback_fetch` / `fetch_page` / `_try_*` in `webify.py`.

pub mod fallback;
pub mod http;

pub use fallback::{fallback_fetch, openapi_to_html, terraform_raw_url};
pub use http::{fetch_page, FetchedPage};

use crate::config::MAX_PAGE_BYTES;
use crate::error::WebifyError;

/// Result of a successful fetch: the decoded body (capped) and the
/// `Content-Type` header value.
///
/// Both `http::fetch_page` and `fallback::fallback_fetch` return this. The
/// `content_type` is always populated (defaulted to `"text/html"` if the
/// server didn't send one) so downstream code can branch without
/// re-parsing the body.
///
/// Mirrors the `(html, content_type)` tuple returned by Python `fetch_page`.
#[derive(Debug, Clone)]
pub struct FetchedBody {
    /// Decoded HTML / markdown / JSON text. Always capped at `MAX_PAGE_BYTES`
    /// by the fetching layer; downstream code can assume the body fits in
    /// memory without streaming.
    pub body: String,
    /// Raw `Content-Type` header value. Defaults to `"text/html"` when the
    /// server doesn't send one (because the readability extractor is
    /// HTML-only and would otherwise reject the body).
    pub content_type: String,
}

impl FetchedBody {
    /// True if the body is HTML-ish (HTML or XHTML).
    ///
    /// Used by `graph::build_graph` to decide whether to pass the body to the
    /// readability extractor (`extract_main_content`) or to take a different
    /// path (e.g. parse JSON directly).
    ///
    /// # Edge cases
    ///
    /// * **Charset suffix** (`text/html; charset=utf-8`): substring match
    ///   catches it.
    /// * **Vendor MIME types** (`application/xhtml+xml`): explicit match for
    ///   XHTML, even though most servers send `text/html` for XHTML pages
    ///   for compatibility.
    /// * **Case**: `Content-Type` is case-insensitive per RFC 7231, so we
    ///   lowercase before matching.
    pub fn is_html(&self) -> bool {
        let ct = self.content_type.to_ascii_lowercase();
        ct.contains("text/html") || ct.contains("application/xhtml")
    }

    /// True if the body is JSON (`application/json` or anything containing "json").
    ///
    /// Used to decide whether to run `serde_json::from_str` on the body
    /// directly (e.g. for `__NEXT_DATA__` extraction) without first
    /// extracting HTML.
    ///
    /// # Edge cases
    ///
    /// * **`application/ld+json`**: matches because of the substring "json".
    ///   Intentional, since JSON-LD is JSON.
    /// * **`application/json+something`**: doesn't match. Unusual content
    ///   types like this are rare; in practice either `is_json` or `is_html`
    ///   will be true, never both.
    pub fn is_json(&self) -> bool {
        self.content_type.to_ascii_lowercase().contains("json")
    }

    /// True if the body looks like Markdown (no `<` tags + has `#`).
    ///
    /// Used by `fallback::try_raw_source` to decide whether to feed a body
    /// through `markdown::text_to_html` before sending it to the readability
    /// extractor. The heuristic is rough (a body with no `<` and at least
    /// one `#` line is almost certainly Markdown or plain text) but reliable
    /// enough for the Terraform registry use case.
    ///
    /// # Edge cases
    ///
    /// * **Markdown with code blocks**: `<script>` inside a fenced block is
    ///   literal text, not a tag, so the heuristic still triggers.
    /// * **Markdown with HTML embeds** (e.g. `<div align="center">`): the
    ///   `<` makes this return false. The body would then go through the
    ///   readability path, which handles mixed Markdown/HTML reasonably.
    /// * **Plain text without headings**: returns false (needs both
    ///   newline and `#`). Fine, since plain text doesn't need Markdown
    ///   conversion.
    pub fn looks_like_markdown(&self) -> bool {
        !self.body.contains('<') && self.body.contains('\n') && self.body.contains('#')
    }
}

/// Reads at most `MAX_PAGE_BYTES` from `raw`, then UTF-8 decodes (lossy).
///
/// Used by `fetch_page` to bound the body size before handing it to the
/// extractors. The cap protects the graph builder from OOM on hostile or
/// large responses.
///
/// # Arguments
///
/// * `raw`, raw response bytes. May be larger than `MAX_PAGE_BYTES`; only
///   the first `MAX_PAGE_BYTES` bytes are read.
///
/// # Returns
///
/// A `String` of at most `MAX_PAGE_BYTES` bytes of UTF-8 text. Invalid UTF-8
/// sequences are replaced with U+FFFD rather than causing an error.
///
/// # Edge cases
///
/// * **Truncation mid-multi-byte char**: `String::from_utf8_lossy` walks
///   the codepoints and substitutes U+FFFD for any truncated sequence.
/// * **`raw` smaller than `MAX_PAGE_BYTES`**: passed through unchanged.
/// * **Empty `raw`**: returns `""`. Downstream code handles empty bodies
///   and surfaces `low_confidence` rather than crashing.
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

/// Wraps a `reqwest::Error` in our `WebifyError::Fetch` variant with the URL
/// for downstream context.
///
/// Centralised here (rather than duplicated at each call site in `http.rs`)
/// because the same wrapping pattern is used three times: connect, status,
/// body read. Keeping it in one place makes the error context consistent.
///
/// # Arguments
///
/// * `url`, the URL being fetched when the error occurred.
/// * `e`, the `reqwest::Error` to wrap.
///
/// # Returns
///
/// A `WebifyError::Fetch { url, source }` variant.
pub fn map_fetch_error(url: &str, e: reqwest::Error) -> WebifyError {
    WebifyError::Fetch {
        url: url.to_string(),
        source: e,
    }
}