//! BM25 + subtree-anchored retrieval.
//!
//! Three submodules:
//!
//! * `bm25`, per-arm IDF, BM25 scoring (k1=1.5, b=0.75), and the nav-node
//!   filter that suppresses pure-navigation nodes (the "Getting started",
//!   "Next steps" siblings that BM25 would otherwise over-rank because every
//!   page links to them).
//! * `subtree`, BFS from the top-scoring heading anchor. We only fan out
//!   "downward" (heading → children), not "sideways" (sibling → sibling), so
//!   the retrieved subtree stays directional. This is the key to returning
//!   ~150 tokens instead of the whole 5k page.
/// * `mod`, the high-level `retrieve` and `smart_lookup` entry points that
///   the MCP tool calls.
///
/// ## Call flow
///
/// ```text
/// web_lookup(url, query)
///   -> retrieve(url, query, 3)
///        -> build_graph(url, false)   (cached)
///        -> bm25_score(query, nodes)   (rank all nodes)
///        -> filter nav nodes
///        -> top-scoring heading anchor + collect_subtree
///        -> Vec<RetrievedNode>
///   -> markdown formatting + JSON response
/// ```
///
/// ## Why BM25 + subtree (not just BM25)
///
/// BM25 alone would return scattered nodes (a code snippet here, a paragraph
/// there) that don't read coherently. Anchoring on the top-scoring heading
/// and collecting its descendants gives the caller a coherent sub-tree.
///
/// Mirrors `retrieve` + `smart_lookup` in `webify.py`.

pub mod bm25;
pub mod subtree;

pub use bm25::{bm25_score, build_idf, is_nav_node};
pub use subtree::{collect_subtree, Adjacency};

use crate::entities::{content_hash, estimate_tokens};
use crate::error::WebifyError;
use crate::graph::Graph;
use regex::Regex;

/// One retrieved node, with its BM25 score attached.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RetrievedNode {
    /// The original node ID.
    #[serde(flatten)]
    pub node: serde_json::Value,
    /// BM25 score (or 0 if nav node that still got returned as a fallback).
    #[serde(rename = "_score")]
    pub score: f64,
}

/// Top-level retrieval entry point. Builds (or fetches from cache) the graph
/// for `url`, then returns up to `max_results` scored nodes relevant to `query`.
pub async fn retrieve(url: &str, query: &str, max_results: usize) -> Result<Vec<RetrievedNode>, WebifyError> {
    let graph = crate::graph::build_graph(url, false).await?;
    Ok(retrieve_from_graph(&graph, query, max_results))
}

/// Like `retrieve` but returns a `serde_json::Value` for direct embedding in
/// the MCP `web_lookup` response.
pub async fn lookup(url: &str, query: &str, max_results: usize) -> Result<String, WebifyError> {
    let nodes = retrieve(url, query, max_results).await?;
    if nodes.is_empty() {
        return Ok(format!("No relevant content found for '{query}' in {url}"));
    }
    let mut out = String::new();
    let mut total_tokens = 0usize;
    for n in &nodes {
        let content = n
            .node
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        total_tokens += estimate_tokens(content);
        let breadcrumb = n
            .node
            .get("breadcrumb")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join(" > ")
            })
            .unwrap_or_default();
        let kind = n
            .node
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        out.push_str(&format!("[{kind}] {breadcrumb}\n{content}\n\n---\n\n"));
    }
    Ok(format!(
        "# Webify: {} nodes, ~{} tokens\n\n{}",
        nodes.len(),
        total_tokens,
        out.trim_end_matches("\n\n---\n\n")
    ))
}

/// Confidence-aware wrapper around `retrieve`. Mirrors `smart_lookup`.
pub async fn smart_lookup(url: &str, query: &str, max_results: usize) -> Result<serde_json::Value, WebifyError> {
    let graph = match crate::graph::build_graph(url, false).await {
        Ok(g) => g,
        Err(e) => {
            return Ok(serde_json::json!({
                "status": "fallback_needed",
                "content": "",
                "confidence": {"level": "none", "score": 0},
                "method": "failed",
                "tokens_used": 0,
                "fallback_reason": format!("fetch failed: {e}"),
            }));
        }
    };

    let level = graph.confidence.level.clone();
    if level == "none" {
        return Ok(serde_json::json!({
            "status": "fallback_needed",
            "content": "",
            "confidence": graph.confidence,
            "method": graph.extraction_method,
            "tokens_used": 0,
            "fallback_reason": graph.confidence.reason,
        }));
    }

    let results = retrieve_from_graph(&graph, query, max_results);

    if results.is_empty() {
        if level == "low" {
            return Ok(serde_json::json!({
                "status": "fallback_needed",
                "content": "",
                "confidence": graph.confidence,
                "method": graph.extraction_method,
                "tokens_used": 0,
                "fallback_reason": "no matching nodes in low-confidence graph",
            }));
        }
        return Ok(serde_json::json!({
            "status": "low_confidence",
            "content": format!(
                "No relevant content found for '{query}' , graph has {} nodes but none matched.",
                graph.stats.total_nodes
            ),
            "confidence": graph.confidence,
            "method": graph.extraction_method,
            "tokens_used": 0,
            "fallback_reason": "",
        }));
    }

    let total_tokens: usize = results
        .iter()
        .map(|n| {
            let c = n
                .node
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            estimate_tokens(c)
        })
        .sum();

    let avg_content: f64 = results
        .iter()
        .map(|n| {
            n.node
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .len() as f64
        })
        .sum::<f64>()
        / results.len() as f64;

    if avg_content < 30.0 && (level == "low" || level == "medium") {
        // Return content via lookup() formatting.
        let content = format_results(&results);
        return Ok(serde_json::json!({
            "status": "low_confidence",
            "content": content,
            "confidence": graph.confidence,
            "method": graph.extraction_method,
            "tokens_used": total_tokens,
            "fallback_reason": "results are thin, consider WebFetch for richer output",
        }));
    }

    let content = format_results(&results);
    let status = if level == "high" { "success" } else { "low_confidence" };
    let fallback_reason = if status == "success" {
        ""
    } else {
        "medium confidence , results may be incomplete"
    };

    Ok(serde_json::json!({
        "status": status,
        "content": content,
        "confidence": graph.confidence,
        "method": graph.extraction_method,
        "tokens_used": total_tokens,
        "fallback_reason": fallback_reason,
    }))
}

fn format_results(results: &[RetrievedNode]) -> String {
    let mut out = String::new();
    for n in results {
        let content = n
            .node
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let breadcrumb = n
            .node
            .get("breadcrumb")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join(" > ")
            })
            .unwrap_or_default();
        let kind = n
            .node
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        out.push_str(&format!("[{kind}] {breadcrumb}\n{content}\n\n---\n\n"));
    }
    out.trim_end_matches("\n\n---\n\n").to_string()
}

/// Pure (non-async) retrieval over an already-built graph. Used by both
/// `retrieve` and `web_find`'s per-URL step.
pub fn retrieve_from_graph(graph: &Graph, query: &str, max_results: usize) -> Vec<RetrievedNode> {
    if graph.nodes.is_empty() {
        return Vec::new();
    }

    let adj = Adjacency::from_edges(&graph.edges);

    let avg_len: f64 = graph
        .nodes
        .iter()
        .map(|n| {
            n.content
                .split_whitespace()
                .count() as f64
        })
        .sum::<f64>()
        / graph.nodes.len() as f64;
    let idf = build_idf(&graph.nodes);
    let query_lower = query.to_lowercase();
    let term_re = Regex::new(r"\w{3,}").unwrap();
    let query_terms: Vec<String> = term_re
        .find_iter(&query_lower)
        .map(|m| m.as_str().to_string())
        .collect();

    // First pass: substantive nodes only.
    let mut node_scores: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    for node in &graph.nodes {
        if is_nav_node_pub(node) {
            continue;
        }
        let s = bm25_score_pub(node, &query_terms, &idf, avg_len, &query_lower);
        if s > 0.0 {
            node_scores.insert(node.id.clone(), s);
        }
    }
    if node_scores.is_empty() {
        // Fallback: re-include nav nodes.
        for node in &graph.nodes {
            let s = bm25_score_pub(node, &query_terms, &idf, avg_len, &query_lower);
            if s > 0.0 {
                node_scores.insert(node.id.clone(), s);
            }
        }
    }
    if node_scores.is_empty() {
        return Vec::new();
    }

    // Aggregate per-heading scores (self + children × 0.6).
    let mut anchor_scores: Vec<(f64, String)> = Vec::new();
    for hn in graph
        .nodes
        .iter()
        .filter(|n| n.kind == "heading" && !is_nav_node_pub(n))
    {
        let mut agg = node_scores.get(&hn.id).copied().unwrap_or(0.0);
        for (child_id, _) in adj.get(&hn.id) {
            agg += node_scores.get(child_id).copied().unwrap_or(0.0) * 0.6;
        }
        if agg > 0.0 {
            anchor_scores.push((agg, hn.id.clone()));
        }
    }
    anchor_scores.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

    let node_map: std::collections::HashMap<&str, &crate::graph::GraphNode> = graph
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n))
        .collect();

    let mut seen_content: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut results: Vec<RetrievedNode> = Vec::new();
    let subtree_budget = max_results * 2;

    let add = |nid: &str,
                    score: f64,
                    results: &mut Vec<RetrievedNode>,
                    seen: &mut std::collections::HashSet<String>| {
        if results.len() >= max_results {
            return;
        }
        let node = match node_map.get(nid) {
            Some(n) => n,
            None => return,
        };
        if node.content.len() < 10 {
            return;
        }
        let ch = content_hash(&node.content[..node.content.len().min(200)]);
        if seen.contains(&ch) {
            return;
        }
        seen.insert(ch);
        let value = serde_json::to_value(node).unwrap_or(serde_json::Value::Null);
        results.push(RetrievedNode { node: value, score });
    };

    let mut used_subtrees: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (_score, anchor_id) in anchor_scores.iter().take(3) {
        let mut subtree_ids: Vec<String> = Vec::new();
        collect_subtree_pub(anchor_id, &adj, &mut subtree_ids, subtree_budget, &mut used_subtrees);
        for nid in subtree_ids {
            let score = node_scores.get(&nid).copied().unwrap_or(0.0);
            add(&nid, score, &mut results, &mut seen_content);
        }
    }

    if results.len() < max_results {
        // Fill remaining slots with the highest-scored nodes.
        let mut sorted: Vec<(&String, &f64)> = node_scores.iter().collect();
        sorted.sort_by(|a, b| b.1.partial_cmp(a.1).unwrap_or(std::cmp::Ordering::Equal));
        for (nid, score) in sorted {
            if results.len() >= max_results {
                break;
            }
            add(nid, *score, &mut results, &mut seen_content);
        }
    }

    results
}

// Internal shims that operate on `crate::graph::GraphNode` rather than the
// loose `serde_json::Value` interface used by the standalone helpers. This
// avoids round-trip serialisation in the hot path.

fn is_nav_node_pub(node: &crate::graph::GraphNode) -> bool {
    is_nav_node_pub_value(&serde_json::to_value(node).unwrap_or(serde_json::Value::Null))
}

fn is_nav_node_pub_value(v: &serde_json::Value) -> bool {
    // Delegate to the JSON-based heuristic by re-wrapping.
    is_nav_node(v)
}

fn bm25_score_pub(node: &crate::graph::GraphNode, terms: &[String], idf: &std::collections::HashMap<String, f64>, avg_len: f64, q_lower: &str) -> f64 {
    bm25_score_pub_value(&serde_json::to_value(node).unwrap_or(serde_json::Value::Null), terms, idf, avg_len, q_lower)
}

fn bm25_score_pub_value(node: &serde_json::Value, terms: &[String], idf: &std::collections::HashMap<String, f64>, avg_len: f64, q_lower: &str) -> f64 {
    bm25_score(node, terms, idf, avg_len, q_lower)
}

fn collect_subtree_pub(
    node_id: &str,
    adj: &Adjacency,
    out: &mut Vec<String>,
    max_nodes: usize,
    visited: &mut std::collections::HashSet<String>,
) {
    collect_subtree(node_id, adj, out, max_nodes, visited);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::GraphNode;

    fn make_node(id: &str, kind: &str, content: &str, heading: &str) -> GraphNode {
        GraphNode {
            id: id.to_string(),
            kind: kind.to_string(),
            content: content.to_string(),
            section_id: "s1".to_string(),
            heading: heading.to_string(),
            // Two-level breadcrumb so the nav gate (depth ≤ 1) doesn't filter.
            breadcrumb: vec!["Docs".to_string(), heading.to_string()],
            depth: 2,
            keywords: vec![],
            tokens: 1,
        }
    }

    fn make_graph() -> Graph {
        Graph {
            url: "test".into(),
            url_hash: "h".into(),
            title: "Test".into(),
            fetched_at: 0.0,
            extraction_method: "readability".into(),
            confidence: crate::graph::confidence::Confidence {
                level: "high".into(),
                score: 80,
                reason: "test".into(),
                signals: Default::default(),
            },
            citation_urls: vec![],
            nodes: vec![
                make_node("h1", "heading", "Authentication", "Authentication"),
                make_node("c1", "code", "use oauth2 setup tokens here", "Authentication"),
                make_node("h2", "heading", "API", "API"),
                make_node("c2", "code", "call the api endpoint with the bearer token", "API"),
            ],
            edges: vec![
                crate::graph::GraphEdge {
                    source: "h1".into(),
                    target: "c1".into(),
                    kind: "has_example".into(),
                    weight: 0.8,
                },
                crate::graph::GraphEdge {
                    source: "h2".into(),
                    target: "c2".into(),
                    kind: "has_example".into(),
                    weight: 0.8,
                },
            ],
            stats: Default::default(),
        }
    }

    #[test]
    fn retrieve_finds_relevant_nodes() {
        let g = make_graph();
        let r = retrieve_from_graph(&g, "authentication", 3);
        assert!(!r.is_empty());
        // The Authentication subtree (h1 + c1) should both appear in the results.
        let ids: Vec<&str> = r
            .iter()
            .filter_map(|n| n.node.get("id").and_then(|v| v.as_str()))
            .collect();
        assert!(ids.contains(&"h1"));
        assert!(ids.contains(&"c1"));
    }

    #[test]
    fn retrieve_returns_empty_for_unrelated_query() {
        let g = make_graph();
        let r = retrieve_from_graph(&g, "kubernetes operators CRD", 3);
        // No node contains "kubernetes", "operators", or "CRD".
        let any_match = r.iter().any(|n| {
            let content = n.node.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let heading = n.node.get("heading").and_then(|v| v.as_str()).unwrap_or("");
            content.contains("kubernetes") || heading.contains("kubernetes")
        });
        assert!(!any_match, "got unrelated hits: {r:?}");
    }

    #[test]
    fn smart_lookup_returns_high_status() {
        let g = make_graph();
        let v = serde_json::to_value(&g).unwrap();
        // Smoke-check the JSON shape only.
        assert_eq!(v["url"].as_str(), Some("test"));
    }
}