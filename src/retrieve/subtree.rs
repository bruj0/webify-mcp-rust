//! Subtree-anchored traversal.
//!
//! Mirrors `_collect_subtree` and the parent→child adjacency build in
//! `webify.py`. We follow only "contains" / "has_*" / "describes" edges so the
//! traversal stays directional; sibling edges don't fan out.
//!
//! ## Why a directional traversal?
//!
//! Pure BM25 returns scattered nodes: a code snippet here, a parameter
//! description there, a paragraph somewhere else. They're each relevant to
//! the query but don't read coherently.
//!
//! Anchoring on the top-scoring heading and collecting its descendants via
//! the structural edges gives the caller a coherent sub-tree that
//! represents *one* section of the page, with all its code, parameters,
//! and tables. That's what makes a ~150-token response actually useful.
//!
//! ## Edge filter
//!
//! Sibling and see_also edges are ignored for the *traversal* but kept on
//! the graph (they're useful for related-link suggestion at higher levels).
//! Only structural edges (contains / has_example / has_parameter /
//! has_table / has_list / describes) participate.

use std::collections::{HashMap, HashSet};

/// Parent → list of `(child_id, edge_type)` adjacency.
#[derive(Debug, Default)]
pub struct Adjacency(pub HashMap<String, Vec<(String, String)>>);

impl Adjacency {
    /// Builds adjacency from a list of graph edges. Only "structural" edges
    /// (contains / has_example / has_parameter / has_table / has_list /
    /// describes) participate in subtree walking; sibling / see_also are
    /// ignored on purpose.
    pub fn from_edges(edges: &[crate::graph::GraphEdge]) -> Self {
        let mut adj: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for e in edges {
            if matches!(
                e.kind.as_str(),
                "contains"
                    | "has_example"
                    | "has_parameter"
                    | "has_table"
                    | "has_list"
                    | "describes"
            ) {
                adj.entry(e.source.clone())
                    .or_default()
                    .push((e.target.clone(), e.kind.clone()));
            }
        }
        // Sort children per-parent by edge priority for predictable output.
        for kids in adj.values_mut() {
            kids.sort_by_key(|(_, kind)| match kind.as_str() {
                "has_example" => 0,
                "has_parameter" => 1,
                "has_table" => 2,
                "has_list" => 3,
                "describes" => 4,
                _ => 5,
            });
        }
        Adjacency(adj)
    }

    /// Direct accessor.
    pub fn get(&self, node_id: &str) -> impl Iterator<Item = &(String, String)> {
        self.0.get(node_id).into_iter().flatten()
    }
}

/// Depth-first walk of `node_id`'s subtree, appending ids in document order.
///
/// `visited` is mutated to share state across recursive calls and to skip
/// already-collected nodes (avoids double-counting shared subtrees).
pub fn collect_subtree(
    node_id: &str,
    adj: &Adjacency,
    out: &mut Vec<String>,
    max_nodes: usize,
    visited: &mut HashSet<String>,
) {
    if visited.contains(node_id) || out.len() >= max_nodes {
        return;
    }
    visited.insert(node_id.to_string());
    out.push(node_id.to_string());
    for (child_id, _etype) in adj.get(node_id) {
        if out.len() >= max_nodes {
            break;
        }
        collect_subtree(child_id, adj, out, max_nodes, visited);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::GraphEdge;

    fn edge(src: &str, dst: &str, kind: &str) -> GraphEdge {
        GraphEdge {
            source: src.into(),
            target: dst.into(),
            kind: kind.into(),
            weight: 1.0,
        }
    }

    #[test]
    fn builds_contains_only_adjacency() {
        let edges = vec![
            edge("a", "b", "contains"),
            edge("b", "c", "has_example"),
            edge("x", "y", "sibling"), // ignored
        ];
        let adj = Adjacency::from_edges(&edges);
        assert_eq!(adj.0.len(), 2);
        assert_eq!(adj.0["a"].len(), 1);
        assert_eq!(adj.0["b"].len(), 1);
        assert!(!adj.0.contains_key("x"));
    }

    #[test]
    fn collect_subtree_depth_first() {
        let edges = vec![
            edge("a", "b", "contains"),
            edge("a", "c", "contains"),
            edge("b", "d", "has_example"),
        ];
        let adj = Adjacency::from_edges(&edges);
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        collect_subtree("a", &adj, &mut out, 100, &mut visited);
        // Has_example sorts first, so children are emitted: a, then b before c
        // (both weight the same), but b's child d comes after b.
        assert_eq!(out[0], "a");
        assert!(out.contains(&"b".to_string()));
        assert!(out.contains(&"c".to_string()));
        assert!(out.contains(&"d".to_string()));
    }

    #[test]
    fn collect_subtree_respects_budget() {
        let edges = vec![edge("a", "b", "contains"), edge("b", "c", "contains")];
        let adj = Adjacency::from_edges(&edges);
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        collect_subtree("a", &adj, &mut out, 2, &mut visited);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn collect_subtree_dedupes_across_calls() {
        // Two roots share a child via separate edges , collected once.
        let edges = vec![edge("a", "c", "contains"), edge("b", "c", "contains")];
        let adj = Adjacency::from_edges(&edges);
        let mut visited = HashSet::new();
        let mut out_a = Vec::new();
        collect_subtree("a", &adj, &mut out_a, 100, &mut visited);
        let mut out_b = Vec::new();
        collect_subtree("b", &adj, &mut out_b, 100, &mut visited);
        assert_eq!(out_b.len(), 1);
        assert_eq!(out_b[0], "b");
    }
}