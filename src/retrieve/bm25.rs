//! BM25 scoring and nav-node filter.
//!
//! Mirrors `_is_nav_node`, `_build_idf`, and `_bm25_score` in `webify.py`.
//!
//! ## Why BM25 (not embeddings)
//!
//! BM25 is the right scoring function here because:
//!
//! 1. It runs in microseconds on a small in-memory corpus (a graph has
//!    ~100-600 nodes, not millions of docs).
//! 2. It handles "exact term in heading" as the strongest signal, which is
//!    what doc retrieval wants ("how to configure X" → the heading "Config"
///    wins, regardless of vector similarity).
/// 3. No model download, no GPU, no API key. The whole `web_lookup` call
///    completes in <5ms warm.
///
/// ## Hyperparameters
///
/// `k1=1.5` and `b=0.75` are the standard Okapi BM25 values. They give a
/// good balance between term-frequency saturation (k1) and document-length
/// normalization (b). Tuning these isn't worth the complexity for the
/// corpus sizes we see.

use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::{HashMap, HashSet};

static NAV_HEADING_PATTERNS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(overview|quickstart|get started|introduction|welcome|contents|\
table of contents|navigation|menu|sidebar|home|back|next|previous|\
on this page|in this section|see also|related|more|resources|\
documentation|docs|guide|tutorial|reference|api|changelog|\
community|support|contact|about|faq|search|login|sign in|sign up)$",
    )
    .unwrap()
});

static WORD_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\w{3,}").unwrap());

/// True if `node` looks like navigation chrome rather than real content.
///
/// Operates on a `serde_json::Value` so callers don't need to construct the
/// full `GraphNode` type.
pub fn is_nav_node(node: &serde_json::Value) -> bool {
    let content = node
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let heading = node
        .get("heading")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let breadcrumb_len = node
        .get("breadcrumb")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let ntype = node
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    // Short heading-only node with shallow breadcrumb.
    if ntype == "heading" && content.len() < 60 && breadcrumb_len <= 1 {
        return true;
    }
    // Heading matches known nav labels.
    if ntype == "heading" && NAV_HEADING_PATTERNS.is_match(content.trim()) {
        return true;
    }
    // List node that's mostly short link items.
    if ntype == "list" {
        let items: Vec<&str> = content
            .split('\n')
            .filter_map(|l| l.strip_prefix("- "))
            .collect();
        if !items.is_empty() {
            let avg: f64 = items.iter().map(|s| s.len()).sum::<usize>() as f64 / items.len() as f64;
            if avg < 25.0 {
                return true;
            }
        }
    }
    // Short text node with shallow breadcrumb.
    if ntype == "text" && content.len() < 80 && breadcrumb_len <= 1 {
        return true;
    }
    let _ = heading;
    false
}

/// Builds the IDF table over substantive (non-nav) nodes only.
pub fn build_idf(nodes: &[crate::graph::GraphNode]) -> HashMap<String, f64> {
    let content_nodes: Vec<serde_json::Value> = nodes
        .iter()
        .map(|n| serde_json::to_value(n).unwrap_or(serde_json::Value::Null))
        .filter(|v| !is_nav_node(v))
        .collect();
    let n = content_nodes.len().max(1) as f64;
    let mut df: HashMap<String, usize> = HashMap::new();
    for v in content_nodes.iter() {
        let field = format!(
            "{} {} {}",
            v.get("content").and_then(|x| x.as_str()).unwrap_or(""),
            v.get("heading").and_then(|x| x.as_str()).unwrap_or(""),
            v.get("breadcrumb")
                .and_then(|x| x.as_array())
                .map(|a| a
                    .iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join(" "))
                .unwrap_or_default()
        );
        let mut seen_terms: HashSet<String> = HashSet::new();
        for term in WORD_RE.find_iter(&field.to_lowercase()) {
            let t = term.as_str().to_string();
            if seen_terms.insert(t.clone()) {
                *df.entry(t).or_insert(0) += 1;
            }
        }
    }
    let mut idf: HashMap<String, f64> = HashMap::with_capacity(df.len());
    for (term, freq) in df {
        let f = freq as f64;
        idf.insert(term, ((n - f + 0.5) / (f + 0.5) + 1.0).ln());
    }
    idf
}

/// BM25 score for a node against a query.
///
/// Field weights: content (1×), heading (3×), breadcrumb (2×). Type bonus:
/// code/parameter +3, table +2, list +1.5, heading +0.5.
pub fn bm25_score(
    node: &serde_json::Value,
    query_terms: &[String],
    idf: &HashMap<String, f64>,
    avg_len: f64,
    query_lower: &str,
) -> f64 {
    let (k1, b) = (1.5_f64, 0.75_f64);

    let content = node
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();
    let heading = node
        .get("heading")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();
    let breadcrumb = node
        .get("breadcrumb")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
        .to_lowercase();

    let doc_len = content.split_whitespace().count() as f64;
    let mut score = 0.0;

    for term in query_terms {
        let term_idf = match idf.get(term) {
            Some(v) if *v > 0.0 => *v,
            _ => continue,
        };
        // Content BM25.
        let tf_c = content.matches(term).count() as f64;
        if tf_c > 0.0 {
            let norm = tf_c * (k1 + 1.0) / (tf_c + k1 * (1.0 - b + b * doc_len / avg_len.max(1.0)));
            score += term_idf * norm;
        }
        // Heading bonus.
        if heading.contains(term) {
            score += term_idf * 3.0;
        }
        // Breadcrumb bonus.
        if breadcrumb.contains(term) {
            score += term_idf * 2.0;
        }
    }

    if query_lower.contains(&content) || query_lower.contains(&heading) {
        score += 10.0;
    }

    let type_bonus: &[(&str, f64)] = &[
        ("code", 3.0),
        ("parameter", 3.0),
        ("table", 2.0),
        ("list", 1.5),
        ("heading", 0.5),
    ];
    let ntype = node.get("type").and_then(|v| v.as_str()).unwrap_or("");
    for (k, v) in type_bonus {
        if *k == ntype {
            score += v;
        }
    }

    score
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nav_node_short_heading() {
        let n = json!({"type": "heading", "content": "Overview", "breadcrumb": ["docs"]});
        assert!(is_nav_node(&n));
    }

    #[test]
    fn nav_node_dense_list() {
        let n = json!({
            "type": "list",
            "content": "- a\n- bb\n- ccc\n- dddd"
        });
        // avg length ~2.5 < 25 → nav
        assert!(is_nav_node(&n));
    }

    #[test]
    fn not_nav_node_substantive_content() {
        let n = json!({
            "type": "text",
            "content": "this is a real paragraph of substantive prose content here, with enough length to clear the short text threshold easily and confidently.",
            "breadcrumb": ["docs", "guide"]
        });
        assert!(!is_nav_node(&n));
    }

    #[test]
    fn bm25_higher_for_substantive_match() {
        let nodes = vec![
            crate::graph::GraphNode {
                id: "a".into(),
                kind: "text".into(),
                content: "OAuth tokens are used for authentication. The token endpoint requires client credentials.".into(),
                section_id: "s".into(),
                heading: "Authentication".into(),
                breadcrumb: vec!["Auth".into()],
                depth: 1,
                keywords: vec![],
                tokens: 10,
            },
            crate::graph::GraphNode {
                id: "b".into(),
                kind: "text".into(),
                content: "Some unrelated discussion about pricing and licensing.".into(),
                section_id: "s".into(),
                heading: "Pricing".into(),
                breadcrumb: vec!["Pricing".into()],
                depth: 1,
                keywords: vec![],
                tokens: 5,
            },
        ];
        let idf = build_idf(&nodes);
        let q = "oauth authentication tokens";
        let q_terms: Vec<String> = WORD_RE
            .find_iter(q)
            .map(|m| m.as_str().to_string())
            .collect();
        let avg_len: f64 = nodes
            .iter()
            .map(|n| n.content.split_whitespace().count() as f64)
            .sum::<f64>()
            / nodes.len() as f64;
        let s_a = bm25_score(&serde_json::to_value(&nodes[0]).unwrap(), &q_terms, &idf, avg_len, q);
        let s_b = bm25_score(&serde_json::to_value(&nodes[1]).unwrap(), &q_terms, &idf, avg_len, q);
        assert!(s_a > s_b);
    }

    #[test]
    fn bm25_type_bonus_for_code() {
        let n = json!({
            "type": "code",
            "content": "let x = 1;",
            "heading": "Setup",
            "breadcrumb": ["Setup"]
        });
        let idf = HashMap::new();
        let score = bm25_score(&n, &[], &idf, 1.0, "");
        assert_eq!(score, 3.0); // code type bonus only, no terms
    }
}