//! Web search (Brave → DDG fallback) + citation chasing patterns.
//!
//! Mirrors `search_web` / `_search_brave` / `_search_ddg` and the
//! `_PRIMARY_SOURCE_PATTERNS` block from `webify.py`.

pub mod brave;
pub mod ddg;
pub mod primary;

pub use brave::search_brave;
pub use ddg::search_ddg;
pub use primary::extract_citation_urls_from_search_results;

/// One search hit.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SearchHit {
    /// Page URL.
    pub url: String,
    /// Page title (DDG hits sometimes have empty titles; the caller can dedupe).
    pub title: String,
    /// Snippet/description when available (Brave only).
    pub snippet: String,
    /// Internal: domain-affinity score used to re-rank. Optional.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub _affinity: Option<f64>,
}

/// Searches the web using the best available engine.
///
/// Returns `Brave` results if `BRAVE_SEARCH_API_KEY` is set, otherwise falls
/// back to DuckDuckGo Lite. Mirrors `search_web` in `webify.py`.
pub async fn search_web(query: &str, max_results: usize) -> Vec<SearchHit> {
    let brave = search_brave(query, max_results).await;
    if !brave.is_empty() {
        return brave;
    }
    search_ddg(query, max_results).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_hit_serializes() {
        let h = SearchHit {
            url: "https://example.com".into(),
            title: "Example".into(),
            snippet: "An example".into(),
            _affinity: None,
        };
        let s = serde_json::to_string(&h).unwrap();
        assert!(s.contains("example.com"));
        assert!(!s.contains("_affinity"));
    }
}