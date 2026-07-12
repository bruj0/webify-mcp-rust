//! DuckDuckGo Lite search client.
//!
//! Mirrors `_search_ddg` in `webify.py`. No API key needed; rate-limited by
/// DDG to ~1 QPS per IP. Used as the automatic fallback when
/// `BRAVE_SEARCH_API_KEY` is not set.
///
/// ## Why DuckDuckGo Lite (not the main site)
///
/// `lite.duckduckgo.com` returns server-rendered HTML with a stable form
/// that we can scrape via regex. The main site (`duckduckgo.com`) is a
/// JavaScript SPA and would need a headless browser, which we explicitly
/// avoid (see `PORT_PLAN.md` for the deferred-features list).
///
/// ## Filters
///
/// DDG hits include internal navigation links (`duckduckgo.com/html?q=...`,
/// `duck.com/...`). We filter those out, plus hits with empty or very
/// short titles, because they add noise to the result list.

use crate::entities::decode_entities;
use crate::search::SearchHit;
use once_cell::sync::Lazy;
use regex::Regex;
use std::time::Duration;

static DDG_HIT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<a[^>]+href="(https?://[^"]+)"[^>]*>([^<]+)</a>"#).unwrap()
});

/// Searches DuckDuckGo Lite for `query`. Returns up to `max_results` hits.
///
/// Filters out DDG-internal links (`duckduckgo.com`, `duck.com`) and hits
/// with empty / very short titles.
pub async fn search_ddg(query: &str, max_results: usize) -> Vec<SearchHit> {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .gzip(true)
        .build()
    {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };

    let resp = client
        .post("https://lite.duckduckgo.com/lite/")
        .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(reqwest::header::REFERER, "https://lite.duckduckgo.com/")
        .header(reqwest::header::ORIGIN, "https://lite.duckduckgo.com")
        .body(format!("q={}&kl=us-en", urlencoded(query)))
        .send()
        .await;
    let resp = match resp {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let html = match resp.text().await {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    parse_ddg_html(&html, max_results)
}

fn parse_ddg_html(html: &str, max_results: usize) -> Vec<SearchHit> {
    let mut out = Vec::new();
    for caps in DDG_HIT_RE.captures_iter(html) {
        let raw_url = decode_entities(caps.get(1).map(|m| m.as_str()).unwrap_or(""));
        let title = decode_entities(caps.get(2).map(|m| m.as_str()).unwrap_or("")).trim().to_string();
        if title.len() < 5 {
            continue;
        }
        // Filter DDG-internal links.
        if raw_url.contains("duckduckgo.com") || raw_url.contains("duck.com") {
            continue;
        }
        out.push(SearchHit {
            url: raw_url,
            title,
            snippet: String::new(),
            _affinity: None,
        });
        if out.len() >= max_results {
            break;
        }
    }
    out
}

fn urlencoded(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_ddg_html() {
        let html = r##"
            <html><body>
                <a href="https://example.com/p1">Example page one</a>
                <a href="https://example.com/p2">Another page title here</a>
                <a href="https://duckduckgo.com/?q=foo">DDG internal</a>
            </body></html>
        "##;
        let r = parse_ddg_html(html, 10);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].url, "https://example.com/p1");
        assert_eq!(r[0].title, "Example page one");
    }

    #[test]
    fn skips_short_titles() {
        let html = r##"<a href="https://example.com/x">abc</a>"##;
        let r = parse_ddg_html(html, 10);
        assert!(r.is_empty());
    }

    #[test]
    fn caps_at_max_results() {
        let html = r##"
            <a href="https://example.com/1">First page here</a>
            <a href="https://example.com/2">Second page here</a>
            <a href="https://example.com/3">Third page here</a>
        "##;
        let r = parse_ddg_html(html, 2);
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn urlencoded_for_ddg() {
        assert_eq!(urlencoded("foo bar baz"), "foo%20bar%20baz");
    }
}