//! Brave Search API client.
//!
//! Mirrors `_search_brave` in `webify.py`. Requires `BRAVE_SEARCH_API_KEY`.
/// Returns empty `Vec` when the key is missing or the call fails, and the
/// caller (`search_web`) falls back to DDG in that case.
///
/// ## Why Brave (with DDG fallback)
///
/// Brave has the cleanest JSON API among search providers and gives good
/// results for technical queries. DDG is the fallback because it works
/// without an API key, which matters for solo / hobbyist users who don't
/// want to wire up credentials.
///
/// Brave's free tier rate-limits ~1 QPS; we don't batch. If you need
/// higher throughput, batch at the orchestration layer (multiple distinct
/// queries per second).

use crate::config::brave_api_key;
use crate::search::SearchHit;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, HeaderMap, HeaderValue};
use std::time::Duration;

/// Searches Brave Search API. Returns empty Vec if no key, request fails,
/// or the response is malformed.
pub async fn search_brave(query: &str, max_results: usize) -> Vec<SearchHit> {
    let api_key = match brave_api_key() {
        Some(k) => k,
        None => return Vec::new(),
    };

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .gzip(true)
        .build()
    {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };

    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    if let Ok(v) = HeaderValue::from_str(&api_key) {
        headers.insert("X-Subscription-Token", v);
    }

    let url = format!(
        "https://api.search.brave.com/res/v1/web/search?q={}&count={}",
        urlencoded(query),
        max_results
    );

    let resp = match client.get(&url).headers(headers).send().await {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let raw = match resp.bytes().await {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    let data: serde_json::Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    if let Some(items) = data.get("web").and_then(|w| w.get("results")).and_then(|r| r.as_array()) {
        for item in items.iter().take(max_results) {
            let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let snippet = item.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
            out.push(SearchHit {
                url,
                title,
                snippet,
                _affinity: None,
            });
        }
    }
    out
}

fn urlencoded(s: &str) -> String {
    // Tiny encoder (Brave accepts form-encoded query values).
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
    fn urlencoded_encodes_spaces() {
        assert_eq!(urlencoded("hello world"), "hello%20world");
    }

    #[test]
    fn urlencoded_passes_safe_chars() {
        assert_eq!(urlencoded("a-b_c.d~e"), "a-b_c.d~e");
    }

    #[tokio::test]
    async fn no_key_returns_empty() {
        std::env::remove_var("BRAVE_SEARCH_API_KEY");
        let r = search_brave("anything", 5).await;
        assert!(r.is_empty());
    }
}