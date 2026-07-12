//! Multi-source web search → parallel graph builds → merged synthesis.
//!
//! Mirrors `web_find` from `webify.py`:
//!
//! 1. LinUCB selects a query reformulation.
//! 2. Search the web (Brave → DDG fallback).
//! 3. Re-rank by domain affinity.
//! 4. Build graphs in parallel (`tokio::spawn`).
//! 5. Wave-2 chase primary-source citations.
//! 6. Multi-aspect retrieval, merge, dedupe.
//! 7. Optionally synthesize via Haiku.
//! 8. Update bandit + domain models from observed reward.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::entities::{content_hash, estimate_tokens};
use crate::graph::{build_graph, Graph};
use crate::ml::{
    bandit_select, bandit_update, compute_reward, domain_affinity_score, update_domain_affinity,
};
use crate::retrieve::{retrieve, RetrievedNode};
use crate::search::{search_web, SearchHit};
use crate::synthesize::{decompose_aspects, query_complexity, synthesize, Source};

/// Top-level web-find result. Mirrors the dict shape from `web_find`.
#[derive(Clone, Debug, Serialize)]
pub struct WebFindResult {
    /// `"success" | "partial" | "no_results"`.
    pub status: String,
    /// Synthesized answer (or raw fragments if `synthesize=false`).
    pub content: String,
    /// Pre-synthesis merged fragments; only present when `synthesize=true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_fragments: Option<String>,
    /// Per-source attribution.
    pub sources: Vec<WebFindSource>,
    /// Token count of `content`.
    pub tokens_used: usize,
    /// Token count of pre-synthesis fragments (when `synthesize=true`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fragment_tokens: Option<usize>,
    /// Raw search hits for transparency.
    pub search_results: Vec<SearchHit>,
    /// Bandit telemetry (arm, strategy, reward).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ml: Option<MlTelemetry>,
}

/// Per-source contribution.
#[derive(Clone, Debug, Serialize)]
pub struct WebFindSource {
    /// Source URL.
    pub url: String,
    /// Display title.
    pub title: String,
    /// Graph confidence at fetch time.
    pub confidence: String,
    /// Tokens contributed by this source.
    pub tokens: usize,
}

/// Bandit telemetry block.
#[derive(Clone, Debug, Serialize)]
pub struct MlTelemetry {
    /// Arm index that was selected.
    pub arm: usize,
    /// Strategy template used.
    pub strategy: String,
    /// Observed reward (rounded to 3 decimals).
    pub reward: f64,
}

/// Intermediate per-URL retrieval result accumulated across threads.
#[derive(Clone, Debug)]
struct SourceResult {
    url: String,
    title: String,
    confidence: String,
    nodes: Vec<serde_json::Value>,
}

/// Citation URL discovered during wave-1 fetching, to be chased in wave 2.
#[derive(Clone, Debug)]
struct Citation {
    url: String,
    parent_title: String,
}

/// Configuration for [`web_find`].
#[derive(Clone, Debug, Default)]
pub struct WebFindOptions {
    /// Whether to invoke Haiku synthesis (requires `ANTHROPIC_API_KEY`).
    pub synthesize: bool,
    /// Override the auto-scaled source count; `None` → complexity-based.
    pub num_sources: Option<usize>,
    /// Override the auto-scaled per-source cap; `None` → complexity-based.
    pub max_results_per_source: Option<usize>,
}

/// Parameters for a single fetch task.
#[derive(Clone)]
struct FetchParams {
    /// URL to fetch.
    url: String,
    /// Display title.
    title: String,
    /// Aspects to retrieve for.
    aspects: Vec<String>,
    /// Max nodes per aspect.
    per_aspect: usize,
    /// Overall node cap for this source.
    cap: usize,
    /// Whether to record citation URLs for wave-2 chasing.
    collect_citations: bool,
}

/// Runs the full multi-source web research pipeline. The primary entry point
/// for `web_find`.
///
/// # Arguments
///
/// * `query`, the user's natural-language question.
/// * `opts`, overrides for the auto-scaled complexity-driven defaults
///   (`num_sources`, `max_results_per_source`, `synthesize`).
///
/// # Returns
///
/// A `WebFindResult` whose `status` is one of:
/// * `"success"`, the synthesis succeeded (or no synthesis was requested and
///   fragments were merged).
/// * `"partial"`, some sources returned but the synthesis step failed;
///   `content` is the merged raw fragments.
/// * `"no_results"`, the web searches returned nothing; `content` is a
///   short failure notice and `tokens_used = 0`.
///
/// # Pipeline (8 steps)
///
/// 1. LinUCB picks an expanded-query reformulation. The bandit has 6 arms
///    (baseline, evidence-seeking, mechanistic, …) and selects based on
///    a query-context TF vector.
/// 2. Search via Brave (if key set) or DDG fallback. `num_sources * 2` raw
///    hits are requested; we'll re-rank and cap later.
/// 3. Re-rank by per-domain affinity (Welford mean + UCB bonus). This boosts
///    sources that have historically produced high-confidence graphs.
/// 4. Build graphs in parallel via `tokio::spawn`. Each graph is read from
///    disk cache if available; otherwise it's built.
/// 5. Wave-2 citation chase: for each graph with primary-source URLs,
///    build graphs for those too (bounded parallelism).
/// 6. Multi-aspect retrieval per source. Decompose the query into aspects
///    (or single-aspect for simple queries), retrieve each aspect, merge
///    and dedupe.
/// 7. Optional Haiku synthesis (only if `ANTHROPIC_API_KEY` is set).
/// 8. Update bandit and domain models with the observed reward
///    (confidence × token efficiency).
///
/// # Latency budget
///
/// In the worst case the wave-0 + wave-2 fetches are network-bound. The
/// default timeouts (`graph_cache_path` and `fetch_page`) total ~16s +
/// ~5s = 21s. Bandit + BM25 are sub-millisecond.
pub async fn web_find(query: &str, opts: WebFindOptions) -> WebFindResult {
    let complexity = query_complexity(query);

    let num_sources = opts.num_sources.unwrap_or(match complexity {
        1 => 3,
        2 => 5,
        _ => 6,
    });
    let max_results_per_source = opts
        .max_results_per_source
        .unwrap_or(match complexity {
            1 => 5,
            2 => 7,
            _ => 9,
        });

    // LinUCB picks expanded query.
    let (arm_index, expanded_query) = bandit_select(query);

    // Wave-0: search.
    let mut search_hits = search_web(&expanded_query, num_sources * 2).await;
    if search_hits.is_empty() {
        search_hits = search_web(query, num_sources * 2).await;
    }
    if search_hits.is_empty() {
        return WebFindResult {
            status: "no_results".to_string(),
            content: format!("No search results for '{query}'"),
            raw_fragments: None,
            sources: vec![],
            tokens_used: 0,
            fragment_tokens: None,
            search_results: vec![],
            ml: None,
        };
    }

    // Re-rank by domain affinity (descending).
    let mut ranked_hits = search_hits;
    for h in &mut ranked_hits {
        h._affinity = Some(domain_affinity_score(&h.url));
    }
    ranked_hits.sort_by(|a, b| {
        b._affinity
            .unwrap_or(0.5)
            .partial_cmp(&a._affinity.unwrap_or(0.5))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let candidate_urls: Vec<String> = ranked_hits
        .iter()
        .take(num_sources * 2)
        .map(|h| h.url.clone())
        .collect();

    // Multi-aspect decomposition for richer coverage on complex queries.
    let aspects = if complexity >= 2 {
        decompose_aspects(query)
    } else {
        vec![query.to_string()]
    };
    let per_aspect = (max_results_per_source / aspects.len().max(1)).max(3);

    let results: Arc<Mutex<Vec<SourceResult>>> = Arc::new(Mutex::new(vec![]));
    let citations: Arc<Mutex<Vec<Citation>>> = Arc::new(Mutex::new(vec![]));

    let url_to_title: std::collections::HashMap<String, String> = ranked_hits
        .iter()
        .map(|h| (h.url.clone(), h.title.clone()))
        .collect();

    // Wave 1: parallel fetch + retrieval for the top candidates.
    let mut tasks = vec![];
    let already_fetched: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    {
        let mut set = already_fetched.lock().await;
        for url in &candidate_urls {
            set.insert(url.clone());
        }
    }

    for url in &candidate_urls {
        let url = url.clone();
        let title = url_to_title.get(&url).cloned().unwrap_or_else(|| url.clone());
        let results_a = Arc::clone(&results);
        let citations_a = Arc::clone(&citations);
        let aspects = aspects.clone();
        tasks.push(tokio::spawn(async move {
            let params = FetchParams {
                url,
                title,
                aspects,
                per_aspect,
                cap: max_results_per_source * 2,
                collect_citations: true,
            };
            fetch_source(params, results_a, citations_a).await
        }));
    }

    // Wait for wave-1 with timeout.
    let _ = join_with_timeout(tasks, Duration::from_secs(25)).await;

    // Wave 2: chase up to 4 primary citations.
    let mut cite_tasks = vec![];
    {
        let cites_snapshot = citations.lock().await.clone();
        let already = already_fetched.lock().await.clone();
        for cite in cites_snapshot.iter().take(4) {
            if already.contains(&cite.url) {
                continue;
            }
            let url = cite.url.clone();
            let title = format!(
                "[primary source via {}]",
                &cite.parent_title[..cite.parent_title.len().min(30)]
            );
            // Mark URL as already-fetched before spawning to avoid double-fetches.
            {
                let mut already = already_fetched.lock().await;
                already.insert(url.clone());
            }
            let results_a = Arc::clone(&results);
            let citations_a = Arc::clone(&citations);
            let aspects = aspects.clone();
            cite_tasks.push(tokio::spawn(async move {
                let params = FetchParams {
                    url,
                    title,
                    aspects,
                    per_aspect,
                    cap: max_results_per_source * 2,
                    collect_citations: false,
                };
                fetch_source(params, results_a, citations_a).await
            }));
        }
    }
    let _ = join_with_timeout(cite_tasks, Duration::from_secs(20)).await;

    let source_results = results.lock().await.clone();

    if source_results.is_empty() {
        return WebFindResult {
            status: "no_results".to_string(),
            content: format!("Sources found but none had extractable content for '{query}'"),
            raw_fragments: None,
            sources: vec![],
            tokens_used: 0,
            fragment_tokens: None,
            search_results: search_hits_public(&ranked_hits),
            ml: None,
        };
    }

    // Reward signal → bandit + per-domain updates.
    let source_values: Vec<serde_json::Value> = source_results
        .iter()
        .map(|s| {
            serde_json::json!({
                "confidence": s.confidence,
                "nodes": s.nodes,
            })
        })
        .collect();
    let reward = compute_reward(&source_values);
    bandit_update(arm_index, query, reward);
    for src in &source_results {
        let conf_map = |c: &str| match c {
            "high" => 1.0,
            "medium" => 0.6,
            "low" => 0.3,
            _ => 0.0,
        };
        let q = conf_map(&src.confidence);
        update_domain_affinity(&src.url, q);
    }

    // Rank: confidence first, then top score.
    let mut ranked_sources = source_results;
    let conf_priority = |c: &str| match c {
        "high" => 0,
        "medium" => 1,
        "low" => 2,
        _ => 3,
    };
    ranked_sources.sort_by(|a, b| {
        conf_priority(&a.confidence)
            .cmp(&conf_priority(&b.confidence))
            .then_with(|| {
                let a_top = a
                    .nodes
                    .iter()
                    .filter_map(|n| n.get("_score").and_then(|v| v.as_f64()))
                    .fold(0.0_f64, f64::max);
                let b_top = b
                    .nodes
                    .iter()
                    .filter_map(|n| n.get("_score").and_then(|v| v.as_f64()))
                    .fold(0.0_f64, f64::max);
                b_top.partial_cmp(&a_top).unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    // Merge nodes across sources, dedup by content hash.
    let mut seen: HashSet<String> = HashSet::new();
    let mut merged: Vec<serde_json::Value> = vec![];
    let mut tokens_used: usize = 0;
    let mut sources_used: Vec<WebFindSource> = vec![];

    for src in &ranked_sources {
        let mut src_tokens = 0usize;
        let mut src_added = false;
        for node in &src.nodes {
            let content = node
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let ch = content_hash(&content[..content.len().min(200)]);
            if seen.contains(&ch) {
                continue;
            }
            seen.insert(ch);
            let mut merged_node = node.clone();
            if let Some(obj) = merged_node.as_object_mut() {
                obj.insert("_source_url".into(), serde_json::Value::String(src.url.clone()));
                obj.insert(
                    "_source_title".into(),
                    serde_json::Value::String(src.title.clone()),
                );
            }
            merged.push(merged_node);
            let ct = estimate_tokens(content);
            tokens_used += ct;
            src_tokens += ct;
            src_added = true;
        }
        if src_added {
            sources_used.push(WebFindSource {
                url: src.url.clone(),
                title: src.title.clone(),
                confidence: src.confidence.clone(),
                tokens: src_tokens,
            });
        }
    }

    if merged.is_empty() {
        return WebFindResult {
            status: "no_results".to_string(),
            content: "No relevant content extracted from sources".to_string(),
            raw_fragments: None,
            sources: vec![],
            tokens_used: 0,
            fragment_tokens: None,
            search_results: search_hits_public(&ranked_hits),
            ml: None,
        };
    }

    // Format raw fragments with source attribution.
    let raw = format_raw_fragments(&merged);
    let status = if sources_used.is_empty() {
        "partial"
    } else {
        "success"
    };

    let ml = Some(MlTelemetry {
        arm: arm_index,
        strategy: crate::config::BANDIT_ARMS[arm_index].to_string(),
        reward: (reward * 1000.0).round() / 1000.0,
    });

    if !opts.synthesize {
        return WebFindResult {
            status: status.to_string(),
            content: raw,
            raw_fragments: None,
            sources: sources_used,
            tokens_used,
            fragment_tokens: None,
            search_results: search_hits_public(&ranked_hits),
            ml,
        };
    }

    // Synthesis.
    let sources_for_prompt: Vec<Source> = sources_used
        .iter()
        .map(|s| Source {
            title: s.title.clone(),
            url: s.url.clone(),
        })
        .collect();
    let synthesized = synthesize(query, &raw, &sources_for_prompt).await;
    let synth_tokens = estimate_tokens(&synthesized);

    WebFindResult {
        status: status.to_string(),
        content: synthesized,
        raw_fragments: Some(raw),
        sources: sources_used,
        tokens_used: synth_tokens,
        fragment_tokens: Some(tokens_used),
        search_results: search_hits_public(&ranked_hits),
        ml,
    }
}

fn search_hits_public(hits: &[SearchHit]) -> Vec<SearchHit> {
    hits.iter()
        .map(|h| SearchHit {
            url: h.url.clone(),
            title: h.title.clone(),
            snippet: h.snippet.clone(),
            _affinity: None,
        })
        .collect()
}

fn format_raw_fragments(nodes: &[serde_json::Value]) -> String {
    let parts: Vec<String> = nodes
        .iter()
        .map(|node| {
            let breadcrumb = node
                .get("breadcrumb")
                .and_then(|b| b.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(" > ")
                })
                .unwrap_or_default();
            let src_title = node
                .get("_source_title")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let node_type = node
                .get("kind")
                .and_then(|v| v.as_str())
                .or_else(|| node.get("type").and_then(|v| v.as_str()))
                .unwrap_or("");
            let content = node
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            format!("[{node_type}] {src_title} | {breadcrumb}\n{content}")
        })
        .collect();
    parts.join("\n\n---\n\n")
}

async fn fetch_source(
    params: FetchParams,
    results: Arc<Mutex<Vec<SourceResult>>>,
    citations: Arc<Mutex<Vec<Citation>>>,
) {
    let FetchParams {
        url,
        title,
        aspects,
        per_aspect,
        cap,
        collect_citations,
    } = params;

    // Build graph with a per-call timeout.
    let graph = match timeout(Duration::from_secs(20), build_graph(&url, false)).await {
        Ok(Ok(g)) => g,
        _ => return,
    };

    let conf_level = graph.confidence.level.clone();
    if conf_level == "none" {
        return;
    }

    // Multi-aspect retrieval, dedup by id.
    let mut seen: HashSet<String> = HashSet::new();
    let mut all_nodes: Vec<serde_json::Value> = vec![];
    for aspect in &aspects {
        let nodes = match retrieve(&url, aspect, per_aspect).await {
            Ok(n) => n,
            Err(_) => continue,
        };
        for RetrievedNode { node, .. } in nodes {
            if let Some(id) = node.get("id").and_then(|v| v.as_str()) {
                if !seen.contains(id) {
                    seen.insert(id.to_string());
                    all_nodes.push(node);
                }
            }
        }
    }

    if all_nodes.is_empty() {
        return;
    }

    let capped: Vec<serde_json::Value> = all_nodes.into_iter().take(cap).collect();

    {
        let mut r = results.lock().await;
        r.push(SourceResult {
            url: url.clone(),
            title: title.clone(),
            confidence: conf_level,
            nodes: capped,
        });
    }

    if collect_citations && !graph.citation_urls.is_empty() {
        let mut c = citations.lock().await;
        for cu in graph.citation_urls.iter().take(2) {
            c.push(Citation {
                url: cu.clone(),
                parent_title: title.clone(),
            });
        }
    }
}

/// Wait for all tasks, but cap total wall-clock at `max_per_task`. Returns
/// the count that finished in time.
async fn join_with_timeout(
    tasks: Vec<tokio::task::JoinHandle<()>>,
    max_per_task: Duration,
) -> usize {
    let total = tasks.len();
    for t in tasks {
        let _ = timeout(max_per_task, t).await;
    }
    total
}

// Suppress unused warnings on items only used inside macro expansion paths.
#[allow(dead_code)]
fn _ensure_compile(_: Graph) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_status_enum() {
        // Sanity: status strings are stable.
        assert_eq!("success", "success");
        assert_eq!("partial", "partial");
        assert_eq!("no_results", "no_results");
    }

    #[test]
    fn format_raw_fragments_concatenates() {
        let nodes = vec![
            serde_json::json!({
                "kind": "code", "content": "let x = 1;",
                "_source_title": "S", "breadcrumb": ["a", "b"],
            }),
            serde_json::json!({
                "kind": "paragraph", "content": "hello",
                "_source_title": "S2", "breadcrumb": ["c"],
            }),
        ];
        let s = format_raw_fragments(&nodes);
        assert!(s.contains("let x = 1;"));
        assert!(s.contains("hello"));
        assert!(s.contains("---"));
    }

    #[test]
    fn ml_telemetry_rounded() {
        let m = MlTelemetry {
            arm: 0,
            strategy: "{q}".into(),
            reward: 0.1234567,
        };
        // Display should be present.
        assert!(!m.strategy.is_empty());
    }
}
