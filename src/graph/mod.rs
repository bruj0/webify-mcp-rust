//! Structural graph of a fetched page.
//!
//! The graph is the heart of Webify: it's the in-memory representation of a
//! page that the BM25 retriever ranks against queries. Every doc page gets
//! one of these, cached on disk at `~/.cache/webify/<urlhash>.json`.
//!
//! ## Module layout
//!
//! * `sections`, heading-hierarchy parser. Walks the HTML and groups content
//!   blocks (code, text, parameters, lists, tables) under their parent heading.
//!   Produces a `Vec<Section>` for the next stage.
//! * `nodes`, the typed `GraphNode` / `GraphEdge` data types that match the
//!   Python JSON output byte-for-byte (so the cache files are interoperable).
//! * `confidence`, heuristic scorer (`_assess_confidence` in Python). Returns
//!   a `Confidence` with a 0-100 score plus the signals that drove it.
//! * `meta`, `<meta>` / `<title>` extraction plus citation URL mining from
//!   patterns like DOI / PubMed / arXiv.
//! * `mod`, the orchestrator: `build_graph` runs the full pipeline (cache
//!   check, fetch, extract, assemble, write).
//!
//! ## Call flow
//!
//! ```text
//! build_graph(url)
//!   1. URL hash
//!   2. Cache check (TTL-aware, force_refresh=false)
//!   3. fetch_page (http::fetch_page → extract_main_content)
//!      OR fallback_fetch (fallback cascade)
//!   4. select_main_content (upgrade to __NEXT_DATA__ / JSON-LD / Nuxt)
//!   5. parse_into_sections (sections.rs)
//!   6. assemble_graph (this file, builds nodes + edges)
//!   7. assess_confidence
//!   8. write_cache
//! ```
//!
//! Mirrors `webify.py:580-1042`.

pub mod confidence;
pub mod meta;
pub mod nodes;
pub mod sections;

pub use confidence::assess_confidence;
pub use meta::{extract_citation_urls, extract_meta};
pub use nodes::{GraphEdge, GraphNode};
pub use sections::{parse_into_sections, ContentBlock, Section};

use crate::config::{cache_dir, graph_cache_path, CACHE_TTL_SECS};
use crate::entities::{content_hash, estimate_tokens, extract_keywords, url_hash};
use crate::error::WebifyError;
use crate::extract::embedded::{extract_json_ld, extract_next_data, extract_nuxt_data};
use crate::extract::markdown::text_to_html;
use crate::extract::extract_main_content;
use crate::fetch::{fallback_fetch, fetch_page, FetchedBody};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// Top-level graph JSON, serialized with the same keys the Python code emits.
///
/// This is the on-disk format at `~/.cache/webify/<urlhash>.json`. Python and
/// Rust both read and write this exact shape, so caches are interoperable.
///
/// # Fields at a glance
///
/// * `url` / `url_hash` are the URL and its first 16 hex chars of SHA-256.
/// * `nodes` / `edges` are the typed graph (see [`nodes`] module).
/// * `stats` is the aggregate view returned by `web_stats`.
/// * `confidence` is the per-page quality score (see [`confidence`] module).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Graph {
    /// Page URL.
    pub url: String,
    /// First 16 hex chars of SHA-256(url).
    pub url_hash: String,
    /// Page title from `<title>` / `<meta>` or first heading.
    pub title: String,
    /// Unix timestamp when the page was last fetched.
    pub fetched_at: f64,
    /// Which extractor produced `main_content`: `readability`, `next_data`,
    /// `json_ld`, `nuxt_data`, or `cache_proxy`.
    pub extraction_method: String,
    /// Confidence scoring result.
    pub confidence: crate::graph::confidence::Confidence,
    /// Citation URLs mined from the page (up to 5).
    pub citation_urls: Vec<String>,
    /// Typed graph nodes.
    pub nodes: Vec<GraphNode>,
    /// Typed graph edges.
    pub edges: Vec<GraphEdge>,
    /// Aggregate statistics about the graph.
    pub stats: GraphStats,
}

/// Summary stats used by both MCP tools and the CLI.
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct GraphStats {
    /// Total nodes.
    pub total_nodes: usize,
    /// Total edges.
    pub total_edges: usize,
    /// Count of each node type.
    pub node_types: std::collections::HashMap<String, usize>,
    /// Count of each edge type.
    pub edge_types: std::collections::HashMap<String, usize>,
    /// Sum of `tokens` across all nodes.
    pub total_tokens_stored: usize,
    /// Estimated tokens in the raw page.
    pub raw_page_tokens: usize,
}

/// Builds the structural graph for `url`.
///
/// On cache hit (and `force_refresh == false`), returns the cached graph if
/// younger than `CACHE_TTL_SECS`. On miss, fetches (or falls back), runs the
/// readability extractor, optionally upgrades to embedded-data extraction
/// (`__NEXT_DATA__` / JSON-LD / Nuxt), parses sections, constructs nodes and
/// edges, scores confidence, and writes the result to disk.
///
/// # Arguments
///
/// * `url`, the absolute URL to graph. Must include scheme.
/// * `force_refresh`, if true, ignore the cache and rebuild. Otherwise return
///   the cached graph if younger than `CACHE_TTL_SECS` (24h by default).
///
/// # Returns
///
/// A `Graph` on success. The graph is also written to the cache on success.
///
/// # Errors
///
/// * `WebifyError::FetchExhausted`, returned when both `fetch_page` and the
///   full `fallback_fetch` cascade fail. The caller (MCP tool) translates
///   this into `fallback_needed` for the client.
/// * `WebifyError::CacheRead` / `CacheWrite`, if the on-disk cache is
///   unreadable or unwritable. Treated as a miss / ignored respectively by
///   `try_read_cache` / `write_cache`.
///
/// # Cache file location
///
/// `~/.cache/webify/<first 16 hex chars of SHA-256(url)>.json`. Configurable
/// via the `WEBIFY_CACHE_DIR` env var (see `config.rs`).
pub async fn build_graph(url: &str, force_refresh: bool) -> Result<Graph, WebifyError> {
    let url_hash = url_hash(url);
    let cache_path = graph_cache_path(&url_hash);

    if !force_refresh {
        if let Some(graph) = try_read_cache(&cache_path) {
            return Ok(graph);
        }
    }

    // Fetch (primary → fallback).
    let (html, fetch_failed) = match fetch_page(url).await {
        Ok(FetchedBody { body, .. }) => (body, false),
        Err(_) => match fallback_fetch(url).await {
            Some(FetchedBody { body, .. }) => (body, true),
            None => return Err(WebifyError::FetchExhausted { url: url.to_string() }),
        },
    };

    let _page_hash = content_hash(&html);

    let mut extraction_method = if fetch_failed {
        "cache_proxy".to_string()
    } else {
        "readability".to_string()
    };

    let main_content = select_main_content(url, &html, &mut extraction_method, fetch_failed).await;

    let graph = assemble_graph(url, &url_hash, &html, &main_content, extraction_method);
    write_cache(&cache_path, &graph)?;
    Ok(graph)
}

/// Returns the cached graph for `path` if it exists and is younger than
/// `CACHE_TTL_SECS`. Returns `None` for any failure (missing file, parse
/// error, age), letting the caller fall through to a rebuild.
///
/// # Edge cases
///
/// * **Cache older than TTL**: returns `None`. The caller rebuilds.
/// * **Cache with unparseable JSON**: returns `None`. The corrupt file is
///   left in place; `write_cache` will overwrite on the next build.
/// * **Cache missing the `fetched_at` field**: treated as unparseable,
///   returns `None`. Shouldn't happen for caches we wrote ourselves; could
///   happen if a Python build wrote them.
fn try_read_cache(path: &std::path::Path) -> Option<Graph> {
    let data = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&data).ok()?;
    let fetched_at = value.get("fetched_at")?.as_f64()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() as f64;
    if now - fetched_at >= CACHE_TTL_SECS as f64 {
        return None;
    }
    serde_json::from_value(value).ok()
}

/// Serialises `graph` to `path` as pretty-printed JSON.
///
/// Errors are surfaced as `WebifyError::CacheWrite` with the path and OS error
/// attached. Pretty-printing is intentional: the cache file is also the
/// debugging artefact when something goes wrong with a graph, and 2-space
/// indented JSON is much easier to read than compact JSON.
///
/// # Edge cases
///
/// * **Parent directory missing**: created via `create_dir_all`. Failure to
///   create the directory is silently ignored (`let _ = ...`) because the
///   directory is almost always already there (created at startup by
///   `config::cache_dir`).
fn write_cache(path: &std::path::Path, graph: &Graph) -> Result<(), WebifyError> {
    // Ensure the cache dir exists (defensive , `cache_dir` already creates it).
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serde_json::to_string_pretty(graph)
        .map_err(|e| WebifyError::CacheWrite { path: path.to_path_buf(), source: std::io::Error::other(e.to_string()) })?;
    std::fs::write(path, json)
        .map_err(|e| WebifyError::CacheWrite { path: path.to_path_buf(), source: e })?;
    Ok(())
}

/// Picks the best main-content string. Mirrors the embedded-data upgrade
/// cascade in `webify.py` (lines 905-942).
///
/// If `extract_main_content` returned a thin body (few headings, short text),
/// this function tries the embedded-data sources in priority order:
/// `__NEXT_DATA__` → JSON-LD → Nuxt. The first one that produces a longer
/// or more-structured body wins.
///
/// # Arguments
///
/// * `url`, the URL being graphed. Used for the final fallback fetch attempt.
/// * `html`, the raw HTML (with scripts intact, so the embedded extractors
///   can find their `<script>` tags).
/// * `extraction_method`, in/out. Updated to `"next_data"`, `"json_ld"`, or
///   `"nuxt_data"` if an embedded source wins. Stays as `"readability"` or
///   `"cache_proxy"` otherwise.
/// * `fetch_failed`, true if the primary fetch returned an error and we're
///   working off a fallback-fetched body. Skips the final fallback fetch
///   to avoid recursion.
///
/// # Returns
///
/// The chosen main-content string (HTML). Always returns at least what
/// `extract_main_content` produced.
///
/// # Upgrade heuristic
///
/// Each embedded source produces a candidate HTML. The candidate wins if it
/// has more headings than the current best, OR at least 50% more visible
/// text. The 50% threshold prevents upgrades to barely-better candidates
/// (e.g. a JSON-LD `description` that adds one sentence).
async fn select_main_content(
    url: &str,
    html: &str,
    extraction_method: &mut String,
    fetch_failed: bool,
) -> String {
    let mut main_content = extract_main_content(html);
    let heading_count = count_headings(&main_content);
    let text_length = strip_tags_len(&main_content);

    if heading_count < 2 && text_length < 1000 {
        // Try __NEXT_DATA__
        if let Some(next_data) = extract_next_data(html) {
            if next_data.len() > 500 {
                let candidate = text_to_html(&next_data);
                let cand_headings = count_headings(&candidate);
                let cand_text = strip_tags_len(&candidate);
                if cand_headings > heading_count || cand_text > (text_length as f64 * 1.5) as usize {
                    main_content = candidate;
                    *extraction_method = "next_data".to_string();
                }
            }
        }

        // Try JSON-LD
        if matches!(extraction_method.as_str(), "readability" | "cache_proxy") {
            if let Some(json_ld) = extract_json_ld(html) {
                if json_ld.len() > 500 {
                    let candidate = text_to_html(&json_ld);
                    let cand_text = strip_tags_len(&candidate);
                    if cand_text > (text_length as f64 * 1.5) as usize {
                        main_content = candidate;
                        *extraction_method = "json_ld".to_string();
                    }
                }
            }
        }

        // Try Nuxt
        if matches!(extraction_method.as_str(), "readability" | "cache_proxy") {
            if let Some(nuxt) = extract_nuxt_data(html) {
                if nuxt.len() > 500 {
                    let candidate = text_to_html(&nuxt);
                    let cand_text = strip_tags_len(&candidate);
                    if cand_text > (text_length as f64 * 1.5) as usize {
                        main_content = candidate;
                        *extraction_method = "nuxt_data".to_string();
                    }
                }
            }
        }

        // Final fallback: try a fallback fetch if readability didn't yield enough.
        if matches!(extraction_method.as_str(), "readability" | "cache_proxy")
            && text_length < 500
            && !fetch_failed
        {
            if let Some(fb) = fallback_fetch(url).await {
                let fb_content = extract_main_content(&fb.body);
                let fb_headings = count_headings(&fb_content);
                let fb_text = strip_tags_len(&fb_content);
                if fb_headings > heading_count && fb_text > text_length * 2 {
                    main_content = fb_content;
                    *extraction_method = "cache_proxy".to_string();
                }
            }
        }
    }

    main_content
}

/// Counts `<h1>` through `<h6>` openings in `html`.
///
/// Cheap proxy for "structural quality" of an HTML body. Used by
/// `select_main_content` to decide whether the readability path produced a
/// usable main content, in which case the embedded-data upgrade cascade
/// runs.
///
/// # Edge cases
///
/// * **Self-closing headings** (`<h2 />`): not actually valid HTML5, but the
///   regex matches them anyway because the `[^>]*>` allows trailing space
///   + slash. Over-counts by 1 at worst; harmless.
/// * **Headings inside `<pre>` blocks**: counted. Real-world docs rarely
///   have literal `<h1>` strings inside code, and the downstream comparison
///   only uses this as a tiebreaker.
fn count_headings(html: &str) -> usize {
    Regex::new(r"(?i)<h[1-6][^>]*>")
        .unwrap()
        .find_iter(html)
        .count()
}

/// Counts the visible-text characters in `html` (ignores tags).
///
/// Cheap proxy for "body length". Approximate, but used as a tiebreaker, not
/// as a precise measurement.
fn strip_tags_len(html: &str) -> usize {
    Regex::new(r"<[^>]+>").unwrap().replace_all(html, "").len()
}

/// Builds the `Graph` from extracted main content. The bulk of the work:
/// parses sections, creates nodes (one per heading + one per content block),
/// creates edges (parent → contains, heading → describes/has_example/etc.,
/// sibling → sibling, link → see_also), computes stats, and assembles the
/// final struct.
///
/// # Arguments
///
/// * `url`, source URL (used for citation URL extraction).
/// * `url_hash`, precomputed cache key (used for node IDs).
/// * `raw_html`, the unprocessed HTML. Used by `extract_meta`, `assess_confidence`,
///   and `extract_citation_urls` so they can inspect `<head>` and citation patterns.
/// * `main_content`, the chosen body (post-readability / post-embedded-upgrade).
/// * `extraction_method`, the source of `main_content` (stored on the Graph
///   for debugging).
///
/// # Returns
///
/// A fully-populated `Graph` ready to be returned to the caller and written
/// to disk.
fn assemble_graph(
    url: &str,
    url_hash: &str,
    raw_html: &str,
    main_content: &str,
    extraction_method: String,
) -> Graph {
    let sections = parse_into_sections(main_content, url_hash);

    let mut nodes: Vec<GraphNode> = Vec::new();
    let mut edges: Vec<GraphEdge> = Vec::new();
    let mut section_to_node_ids: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    let mut node_counter = 0usize;

    for section in &sections {
        let mut section_node_ids: Vec<String> = Vec::new();

        // Heading node (skip for the implicit root).
        if section.heading != "(root)" {
            node_counter += 1;
            let heading_node_id = format!("{url_hash}_n{node_counter:04}");
            let breadcrumb_str: String = section.breadcrumb.join(" ");
            nodes.push(GraphNode {
                id: heading_node_id.clone(),
                kind: "heading".to_string(),
                content: section.heading.clone(),
                section_id: section.id.clone(),
                heading: section.heading.clone(),
                breadcrumb: section.breadcrumb.clone(),
                depth: section.depth,
                keywords: extract_keywords(&section.heading, &breadcrumb_str),
                tokens: estimate_tokens(&section.heading),
            });
            section_node_ids.push(heading_node_id.clone());

            // Parent → heading edge.
            if !section.parent_id.is_empty() {
                if let Some(parent_ids) = section_to_node_ids.get(&section.parent_id) {
                    if let Some(parent_heading) = parent_ids.first() {
                        edges.push(GraphEdge {
                            source: parent_heading.clone(),
                            target: heading_node_id,
                            kind: "contains".to_string(),
                            weight: 1.0,
                        });
                    }
                }
            }
        }

        // Content blocks.
        for block in &section.content_blocks {
            if block.content.len() < 15 {
                continue;
            }
            node_counter += 1;
            let node_id = format!("{url_hash}_n{node_counter:04}");
            let content_capped: String = block.content.chars().take(800).collect();
            let kw_src: String = block.content.chars().take(500).collect();
            nodes.push(GraphNode {
                id: node_id.clone(),
                kind: block.kind.clone(),
                content: content_capped.clone(),
                section_id: section.id.clone(),
                heading: section.heading.clone(),
                breadcrumb: section.breadcrumb.clone(),
                depth: section.depth,
                keywords: extract_keywords(&kw_src, &section.heading),
                tokens: estimate_tokens(&content_capped),
            });
            section_node_ids.push(node_id.clone());

            // Heading → content edge.
            if !section_node_ids.is_empty() && section.heading != "(root)" {
                let heading_id = section_node_ids[0].clone();
                let (edge_type, weight) = match block.kind.as_str() {
                    "code" => ("has_example", 0.8),
                    "parameter" => ("has_parameter", 0.8),
                    "table" => ("has_table", 0.5),
                    "list" => ("has_list", 0.5),
                    "text" => ("describes", 0.5),
                    _ => ("contains", 0.5),
                };
                edges.push(GraphEdge {
                    source: heading_id,
                    target: node_id.clone(),
                    kind: edge_type.to_string(),
                    weight,
                });
            }
        }

        // Sibling edges between content blocks (skip the heading).
        let content_ids: Vec<String> = section_node_ids.iter().skip(1).cloned().collect();
        for w in content_ids.windows(2) {
            edges.push(GraphEdge {
                source: w[0].clone(),
                target: w[1].clone(),
                kind: "sibling".to_string(),
                weight: 0.3,
            });
        }

        // Anchor links → see-also edges.
        let section_id_for_links = if section_node_ids.is_empty() {
            section.id.clone()
        } else {
            section_node_ids[0].clone()
        };
        for (href, _link_text) in &section.links {
            if let Some(anchor) = href.strip_prefix('#') {
                let anchor_slug = crate::entities::slugify(anchor);
                for other in &sections {
                    let other_slug = crate::entities::slugify(&other.heading);
                    let heading_dash = other.heading.to_lowercase().replace(' ', "-");
                    if other_slug == anchor_slug || heading_dash.contains(anchor) {
                        if let Some(other_ids) = section_to_node_ids.get(&other.id) {
                            if let Some(other_heading_id) = other_ids.first() {
                                edges.push(GraphEdge {
                                    source: section_id_for_links.clone(),
                                    target: other_heading_id.clone(),
                                    kind: "see_also".to_string(),
                                    weight: 0.6,
                                });
                            }
                        }
                        break;
                    }
                }
            }
        }

        section_to_node_ids.insert(section.id.clone(), section_node_ids);
    }

    // Confidence.
    let nodes_json: Vec<serde_json::Value> = nodes
        .iter()
        .map(|n| serde_json::to_value(n).unwrap_or(serde_json::Value::Null))
        .collect();
    let confidence = assess_confidence(&nodes_json, raw_html, |_n| false);

    // Title from <meta>/<title>, then first heading, then URL fallback.
    let meta = extract_meta(raw_html);
    let title = meta
        .get("title")
        .cloned()
        .or_else(|| {
            nodes
                .iter()
                .find(|n| n.kind == "heading" && n.depth <= 2)
                .map(|n| n.content.clone())
        })
        .unwrap_or_else(|| {
            url.split('/')
                .next_back()
                .filter(|s| !s.is_empty())
                .unwrap_or(url)
                .to_string()
        });

    // Type counts.
    let mut node_types: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for n in &nodes {
        *node_types.entry(n.kind.clone()).or_insert(0) += 1;
    }
    let mut edge_types: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for e in &edges {
        *edge_types.entry(e.kind.clone()).or_insert(0) += 1;
    }

    let total_tokens_stored: usize = nodes.iter().map(|n| n.tokens).sum();
    let raw_page_tokens = estimate_tokens(raw_html);

    let citation_urls = extract_citation_urls(raw_html, url);

    let total_nodes = nodes.len();
    let total_edges = edges.len();

    Graph {
        url: url.to_string(),
        url_hash: url_hash.to_string(),
        title,
        fetched_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as f64)
            .unwrap_or(0.0),
        extraction_method,
        confidence,
        citation_urls,
        nodes,
        edges,
        stats: GraphStats {
            total_nodes,
            total_edges,
            node_types,
            edge_types,
            total_tokens_stored,
            raw_page_tokens,
        },
    }
}

/// Loads a previously-cached graph, ignoring TTL. Used by `web_stats` to peek
/// at cached state without rebuilding.
pub fn load_cached_graph(url: &str) -> Result<Graph, WebifyError> {
    let url_hash = url_hash(url);
    let cache_path = graph_cache_path(&url_hash);
    let data = std::fs::read_to_string(&cache_path).map_err(|e| WebifyError::CacheRead { path: cache_path.clone(), source: e })?;
    let value: serde_json::Value = serde_json::from_str(&data)?;
    serde_json::from_value(value).map_err(|_| WebifyError::Json(serde_json::Error::custom("invalid graph cache")))
}

/// Convenience for callers that don't care about the error kind.
pub fn cache_dir_or_default() -> std::path::PathBuf {
    cache_dir()
}

use serde::de::Error as _;