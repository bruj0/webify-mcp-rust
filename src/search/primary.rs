//! Primary-source citation URL mining.
//!
//! Mirrors `_PRIMARY_SOURCE_PATTERNS` from `webify.py`. The function is exposed
//! for callers that want to scan arbitrary URLs (vs the HTML-mining version
//! that lives in `graph::meta`).
//!
//! ## What's a primary source?
//!
//! For a research query, a primary source is the paper / journal article /
/// institutional research page being cited. Secondary sources (news
/// articles, blog posts, Wikipedia) reference the primary source; we want
/// to chase those citations and surface them in our synthesis.
///
/// ## Pattern list
///
/// The `PRIMARY_SOURCE_PATTERNS` regex covers:
/// * `doi.org/10.*`, any DOI.
/// * `pubmed.ncbi.nlm.nih.gov/<digits>`, PubMed articles.
/// * `arxiv.org/abs/<digits>`, arXiv preprints.
/// * `biorxiv.org/content/*`, bioRxiv preprints.
/// * `*.edu/research/*` and `*.edu/<topic>/<page>` for major research
///   universities (Harvard, Stanford, MIT, Oxford, Cambridge).
///
/// False positives are rare because all of these patterns are specific to
/// citation-shaped URLs. The cost of a false positive is low: we just
/// return a slightly irrelevant URL in the citation list.

use once_cell::sync::Lazy;
use regex::Regex;

static PRIMARY_SOURCE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:doi\.org/10\.|pubmed\.ncbi\.nlm\.nih\.gov/\d|ncbi\.nlm\.nih\.gov/pmc/articles/|nejm\.org/doi/|bmj\.com/content/|thelancet\.com/journals/|nature\.com/articles/|science\.org/doi/|cell\.com/[a-z-]+/fulltext/|pnas\.org/doi/|jamanetwork\.com/journals/|frontiersin\.org/articles/|journals\.plos\.org/plosone/article|nih\.gov/news-events/|who\.int/news-room/|cdc\.gov/[a-z].+/[a-z]|arxiv\.org/abs/\d|biorxiv\.org/content/|(?:harvard|stanford|mit|oxford|cambridge)\.edu/research/|(?:harvard|stanford|mit|oxford|cambridge)\.edu/[a-z].+/[a-z].+/)",
    )
    .unwrap()
});

/// Returns true if `url` matches one of the primary-source patterns (DOI,
/// PubMed, .edu research pages, etc.).
pub fn is_primary_source(url: &str) -> bool {
    PRIMARY_SOURCE_RE.is_match(url)
}

/// Filters a list of search-hit URLs to the ones that match primary-source
/// patterns. Preserves order, caps at `limit` results (default 4, matching
/// the Python `web_find` wave-2 budget).
pub fn extract_citation_urls_from_search_results(urls: &[String], limit: usize) -> Vec<String> {
    urls.iter()
        .filter(|u| is_primary_source(u))
        .take(limit)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doi_matches() {
        assert!(is_primary_source("https://doi.org/10.1234/abc"));
    }

    #[test]
    fn pubmed_matches() {
        assert!(is_primary_source("https://pubmed.ncbi.nlm.nih.gov/12345"));
    }

    #[test]
    fn arxiv_matches() {
        assert!(is_primary_source("https://arxiv.org/abs/2401.12345"));
    }

    #[test]
    fn edu_research_matches() {
        assert!(is_primary_source("https://harvard.edu/research/cs"));
    }

    #[test]
    fn random_site_does_not_match() {
        assert!(!is_primary_source("https://example.com/article"));
    }

    #[test]
    fn filter_preserves_order_and_caps() {
        let urls = vec![
            "https://example.com/page".to_string(),
            "https://doi.org/10.1/a".to_string(),
            "https://arxiv.org/abs/1".to_string(),
            "https://pubmed.ncbi.nlm.nih.gov/2".to_string(),
            "https://nih.gov/news-events/x".to_string(),
        ];
        let r = extract_citation_urls_from_search_results(&urls, 2);
        assert_eq!(r.len(), 2);
        assert!(r[0].contains("doi.org"));
        assert!(r[1].contains("arxiv.org"));
    }
}