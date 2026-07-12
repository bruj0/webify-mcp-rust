//! Typed graph node and edge data classes.
//!
//! The JSON shape produced by `GraphNode::as_dict` / `GraphEdge::as_dict` is
//! loadable by the Python `build_graph` output, so caches are interchangeable.

use serde::{Deserialize, Serialize};

/// One graph node. Types: `"heading"`, `"code"`, `"parameter"`, `"table"`,
/// `"list"`, `"text"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNode {
    /// Stable ID (`{url_hash}_n{counter:04}`).
    pub id: String,
    /// Node type — see struct doc.
    #[serde(rename = "type")]
    pub kind: String,
    /// Text content (truncated to 800 chars for non-heading nodes).
    pub content: String,
    /// Owning section's ID.
    pub section_id: String,
    /// Heading text for convenience (so BM25 can weight headings without
    /// resolving back to the section).
    pub heading: String,
    /// Section breadcrumb at the time the node was created.
    pub breadcrumb: Vec<String>,
    /// Section depth at the time the node was created.
    pub depth: u8,
    /// Pre-extracted keywords for fast filtering / BM25 warm-start.
    pub keywords: Vec<String>,
    /// Estimated token cost of the content.
    pub tokens: usize,
}

/// One graph edge. Types: `"contains"`, `"has_example"`, `"has_parameter"`,
/// `"has_table"`, `"has_list"`, `"describes"`, `"sibling"`, `"see_also"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEdge {
    /// Source node ID.
    pub source: String,
    /// Target node ID.
    pub target: String,
    /// Edge type — see struct doc.
    #[serde(rename = "type")]
    pub kind: String,
    /// Default weight: 1.0 for contains, 0.8 for code/parameter, 0.5 otherwise,
    /// 0.6 for see_also, 0.3 for sibling.
    pub weight: f64,
}