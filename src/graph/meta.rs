//! `<meta>` + `<title>` extraction and citation URL mining.
//!
//! Mirrors `_extract_meta` and `_extract_citation_urls` in `webify.py`.
//!
//! Two functions:
//!
//! * `extract_meta`, returns a `HashMap<String, String>` of recognised
//!   metadata keys. Only stores keys that are actually useful for retrieval
//!   (description, og:title, og:description, twitter:description, title). The
//!   full set of `<meta>` tags would just bloat the cached graph JSON.
//! * `extract_citation_urls`, mines the page for primary-source citations
//!   (DOIs, PubMed links, arXiv, .edu/research/...) and returns up to 5 unique
//!   same-host-excluded URLs. Used to enrich the graph with citations that
//! the BM25 retriever can surface via the `see_also` edge type.

use crate::entities::decode_entities;
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::HashSet;
use url::Url;

static META_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?si)<meta[^>]*(?:name|property)="([^"]*)"[^>]*content="([^"]*)""#).unwrap()
});
static TITLE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?si)<title[^>]*>(.*?)</title>").unwrap());
static HREF_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r##"(?si)<a[^>]+href="([^"#][^"]*)""##).unwrap());
static STRIP_TAGS: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]+>").unwrap());
static PRIMARY_SOURCE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:doi\.org/10\.|\
pubmed\.ncbi\.nlm\.nih\.gov/\d|\
ncbi\.nlm\.nih\.gov/pmc/articles/|\
nejm\.org/doi/|bmj\.com/content/|thelancet\.com/journals/|\
nature\.com/articles/|science\.org/doi/|cell\.com/[a-z-]+/fulltext/|\
pnas\.org/doi/|jamanetwork\.com/journals/|\
frontiersin\.org/articles/|journals\.plos\.org/plosone/article|\
nih\.gov/news-events/|who\.int/news-room/|cdc\.gov/[a-z].+/[a-z]|\
arxiv\.org/abs/\d|biorxiv\.org/content/|\
(?:harvard|stanford|mit|oxford|cambridge)\.edu/research/|\
(?:harvard|stanford|mit|oxford|cambridge)\.edu/[a-z].+/[a-z].+/)",
    )
    .unwrap()
});

/// Returns metadata extracted from `<meta name|property="…">` and `<title>`.
///
/// Keeps only recognised keys: `description`, `og:description`, `og:title`,
/// `twitter:description`, `title` (from `<title>`).
pub fn extract_meta(html: &str) -> std::collections::HashMap<String, String> {
    let mut meta = std::collections::HashMap::new();

    for caps in META_RE.captures_iter(html) {
        let key = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_lowercase();
        let val = decode_entities(caps.get(2).map(|m| m.as_str()).unwrap_or(""));
        if matches!(
            key.as_str(),
            "description" | "og:description" | "og:title" | "twitter:description" | "title"
        ) {
            meta.insert(key, val);
        }
    }

    if let Some(caps) = TITLE_RE.captures(html) {
        let raw = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let stripped = STRIP_TAGS.replace_all(raw, "").into_owned();
        let title = decode_entities(stripped.trim());
        meta.insert("title".to_string(), title);
    }

    meta
}

/// Mines the page for primary-source citation URLs (DOI, PubMed, .edu, etc.).
///
/// Returns up to 5 URLs that match the `_PRIMARY_SOURCE_PATTERNS` set,
/// excluding same-origin links. Mirrors `_extract_citation_urls`.
pub fn extract_citation_urls(html: &str, base_url: &str) -> Vec<String> {
    let base_host = Url::parse(base_url).ok().and_then(|u| u.host_str().map(|s| s.to_string())).unwrap_or_default();

    let mut found: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for caps in HREF_RE.captures_iter(html) {
        let href = caps.get(1).map(|m| m.as_str()).unwrap_or("").trim();
        if href.is_empty() {
            continue;
        }

        let url = if href.starts_with("http") {
            href.to_string()
        } else if href.starts_with("//") {
            format!("https:{href}")
        } else {
            match Url::parse(base_url).ok() {
                Some(base) => match base.join(href) {
                    Ok(u) => u.to_string(),
                    Err(_) => continue,
                },
                None => continue,
            }
        };

        let parsed = match Url::parse(&url) {
            Ok(u) => u,
            Err(_) => continue,
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            continue;
        }
        if parsed.host_str() == Some(base_host.as_str()) {
            continue;
        }
        if !PRIMARY_SOURCE_RE.is_match(&url) {
            continue;
        }
        if seen.insert(url.clone()) {
            found.push(url);
        }
        if found.len() >= 5 {
            break;
        }
    }

    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_description_meta() {
        let html = r#"<html><head><meta name="description" content="A page about Rust"></head></html>"#;
        let m = extract_meta(html);
        assert_eq!(m.get("description").map(|s| s.as_str()), Some("A page about Rust"));
    }

    #[test]
    fn extracts_og_title() {
        let html = r#"<html><head><meta property="og:title" content="OG Title"></head></html>"#;
        let m = extract_meta(html);
        assert_eq!(m.get("og:title").map(|s| s.as_str()), Some("OG Title"));
    }

    #[test]
    fn extracts_title_tag() {
        let html = "<html><head><title>Page Title</title></head></html>";
        let m = extract_meta(html);
        assert_eq!(m.get("title").map(|s| s.as_str()), Some("Page Title"));
    }

    #[test]
    fn ignores_unknown_meta_keys() {
        let html = r#"<html><head><meta name="keywords" content="rust,lang"></head></html>"#;
        let m = extract_meta(html);
        assert!(!m.contains_key("keywords"));
    }

    #[test]
    fn decodes_entities_in_meta() {
        let html = r#"<html><head><meta name="description" content="Tom &amp; Jerry"></head></html>"#;
        let m = extract_meta(html);
        assert_eq!(m.get("description").map(|s| s.as_str()), Some("Tom & Jerry"));
    }

    #[test]
    fn citation_finds_doi_links() {
        let html = r#"<a href="https://doi.org/10.1234/abc">link</a>"#;
        let urls = extract_citation_urls(html, "https://example.com");
        assert_eq!(urls.len(), 1);
        assert!(urls[0].starts_with("https://doi.org/"));
    }

    #[test]
    fn citation_skips_same_origin() {
        let html = r#"<a href="https://example.com/paper">self</a><a href="https://doi.org/10.1/x">doi</a>"#;
        let urls = extract_citation_urls(html, "https://example.com");
        assert_eq!(urls.len(), 1);
        assert!(urls[0].contains("doi.org"));
    }

    #[test]
    fn citation_caps_at_five() {
        let mut html = String::new();
        for i in 0..10 {
            html.push_str(&format!(r#"<a href="https://doi.org/10.1/{i}">x</a>"#));
        }
        let urls = extract_citation_urls(&html, "https://example.com");
        assert!(urls.len() <= 5);
    }
}