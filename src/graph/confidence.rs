//! Heuristic confidence scorer.
//!
//! Mirrors `_assess_confidence` in `webify.py`. Returns a 0-100 score plus a
//! `level` (one of `"high"`, `"medium"`, `"low"`, `"none"`) and the signals
//! that drove the score, used by the MCP tool to decide whether to return
//! the graph or signal `low_confidence` to the caller.
//!
//! Signals detected:
//!
//! * **Node count and average content length** (required to be above
//!   `MIN_NODES_FOR_CONFIDENCE` and `MIN_AVG_CONTENT_LEN` for high
//!   confidence).
//! * **Heading / code / list / text presence** (all weighted, code blocks
//!   most heavily because they signal runnable documentation).
//! * **Boilerplate keywords** (`"cookie"`, `"privacy"`, `"sign in"`, …)
//!   that hint at a chrome-heavy or marketing-style page.
/// * **Nav-shell inflation** (many short heading nodes, weight=0.6+,
///   average content length below floor). Treated as a sign of a JS SPA
///   shell where readability saw the nav but not the content.
/// * **Thin-content at scale** (JS app shells): large `avg_content_len`
///   but very few nodes.
/// * **SPA shell with minimal server HTML** (zero nodes).

use crate::config::{MAX_BOILERPLATE_RATIO, MIN_AVG_CONTENT_LEN, MIN_NODES_FOR_CONFIDENCE};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Result of the heuristic confidence scorer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Confidence {
    /// One of `"high"`, `"medium"`, `"low"`, `"none"`.
    pub level: String,
    /// Numeric score in `[0, 100]+`.
    pub score: i32,
    /// Human-readable explanation of the score.
    pub reason: String,
    /// Breakdown of signals that fed into the score.
    pub signals: ConfidenceSignals,
}

/// Per-signal breakdown used to compute the [`Confidence`] score.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConfidenceSignals {
    /// Total node count extracted from the page.
    pub num_nodes: usize,
    /// Average content length per node, in characters.
    pub avg_content_len: usize,
    /// Number of `heading` nodes.
    pub headings: usize,
    /// Number of `code` nodes.
    pub code_blocks: usize,
    /// Count of boilerplate keywords found across the first 10 nodes.
    pub boilerplate_hits: usize,
}

/// Computes a confidence score for the given node list and raw HTML.
///
/// `is_nav_node` is supplied by the caller because the heuristic depends on
/// `retrieve::bm25::is_nav_node` (defined in step 10). We accept it as a
/// closure to keep this module decoupled.
pub fn assess_confidence(
    nodes: &[serde_json::Value],
    html: &str,
    is_nav_node: impl Fn(&serde_json::Value) -> bool,
) -> Confidence {
    if nodes.is_empty() {
        return Confidence {
            level: "none".to_string(),
            score: 0,
            reason: "no nodes extracted".to_string(),
            signals: ConfidenceSignals::default(),
        };
    }

    let num_nodes = nodes.len();
    let avg_content_len =
        (nodes.iter().map(|n| n.get("content").and_then(|v| v.as_str()).unwrap_or("").len()).sum::<usize>() as f64
            / num_nodes as f64) as usize;

    let mut type_counts: HashMap<String, usize> = HashMap::new();
    for n in nodes {
        let t = n.get("type").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
        *type_counts.entry(t).or_insert(0) += 1;
    }
    let heading_count = *type_counts.get("heading").unwrap_or(&0);
    let code_count = *type_counts.get("code").unwrap_or(&0);
    let list_count = *type_counts.get("list").unwrap_or(&0);
    let text_count = *type_counts.get("text").unwrap_or(&0);

    let boilerplate_words = [
        "cookie", "privacy", "consent", "subscribe", "newsletter",
        "sign in", "log in", "accept", "terms", "policy",
    ];
    let all_content = nodes
        .iter()
        .take(10)
        .filter_map(|n| n.get("content").and_then(|v| v.as_str()))
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let boilerplate_hits = boilerplate_words.iter().filter(|w| all_content.contains(*w)).count();

    let mut score = 0i32;
    let mut reasons: Vec<String> = Vec::new();

    if num_nodes >= MIN_NODES_FOR_CONFIDENCE {
        score += 30;
    } else if num_nodes >= 3 {
        score += 15;
    } else {
        reasons.push(format!("only {num_nodes} nodes"));
    }

    if avg_content_len >= MIN_AVG_CONTENT_LEN {
        score += 20;
    } else {
        reasons.push(format!("avg content too short ({avg_content_len} chars)"));
    }

    if heading_count >= 3 {
        score += 20;
    } else if heading_count >= 1 {
        score += 10;
    } else {
        reasons.push("no headings found".to_string());
    }

    if code_count >= 1 {
        score += 15;
    }
    if text_count >= 2 || list_count >= 2 {
        score += 15;
    }

    if boilerplate_hits >= 3 {
        score -= 30;
        reasons.push(format!("boilerplate detected ({boilerplate_hits} signals)"));
    }

    // Nav-shell inflation (false-confidence pattern on JS-heavy docs sites).
    let nav_count = nodes.iter().filter(|n| is_nav_node(n)).count();
    let nav_ratio = nav_count as f64 / num_nodes as f64;
    if nav_ratio > MAX_BOILERPLATE_RATIO {
        score -= 25;
        reasons.push(format!("nav-shell inflation ({}% nav nodes)", (nav_ratio * 100.0) as i32));
    } else if nav_ratio > 0.4 {
        score -= 10;
        reasons.push(format!("high nav ratio ({}%)", (nav_ratio * 100.0) as i32));
    }

    // High node count but very thin content = JS app shell.
    if num_nodes >= 20 && avg_content_len < 60 {
        score -= 20;
        reasons.push(format!(
            "thin content at scale ({num_nodes} nodes, avg {avg_content_len} chars)"
        ));
    }

    // SPA shell with minimal server HTML.
    if html.contains("<div id=\"root\"></div>") || html.contains("<div id=\"app\"></div>") {
        let text_in_body_len = strip_tags_len(html);
        let script_len = sum_script_len(html);
        if script_len > text_in_body_len * 3 {
            score -= 20;
            reasons.push("SPA with minimal server HTML".to_string());
        }
    }

    let level = if score >= 70 {
        "high"
    } else if score >= 40 {
        "medium"
    } else if score >= 20 {
        "low"
    } else {
        "none"
    };

    Confidence {
        level: level.to_string(),
        score,
        reason: if reasons.is_empty() {
            "good extraction".to_string()
        } else {
            reasons.join("; ")
        },
        signals: ConfidenceSignals {
            num_nodes,
            avg_content_len,
            headings: heading_count,
            code_blocks: code_count,
            boilerplate_hits,
        },
    }
}

fn strip_tags_len(html: &str) -> usize {
    let re = Regex::new(r"<[^>]+>").unwrap();
    re.replace_all(html, "").len()
}

fn sum_script_len(html: &str) -> usize {
    let re = Regex::new(r"(?si)<script[^>]*>.*?</script>").unwrap();
    re.find_iter(html).map(|m| m.as_str().len()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_node(kind: &str, content: &str) -> serde_json::Value {
        json!({"type": kind, "content": content})
    }

    #[test]
    fn empty_nodes_returns_none() {
        let c = assess_confidence(&[], "<html></html>", |_| false);
        assert_eq!(c.level, "none");
        assert_eq!(c.score, 0);
    }

    #[test]
    fn rich_page_scores_high() {
        let nodes = vec![
            make_node("heading", "Title"),
            make_node("text", &"x".repeat(500)),
            make_node("code", &"y".repeat(100)),
            make_node("code", &"z".repeat(100)),
            make_node("text", &"w".repeat(500)),
            make_node("text", &"v".repeat(500)),
        ];
        let c = assess_confidence(&nodes, "<html></html>", |_| false);
        // 30 (nodes) + 20 (avg) + 10 (1 heading) + 15 (code) + 15 (text>=2) = 90 → high
        assert_eq!(c.level, "high");
        assert!(c.score >= 70);
    }

    #[test]
    fn boilerplate_penalised() {
        let mut nodes = Vec::new();
        for i in 0..6 {
            nodes.push(make_node("text", &format!("item {i} cookie privacy consent subscribe newsletter {}", "x".repeat(100))));
        }
        let c = assess_confidence(&nodes, "<html></html>", |_| false);
        assert!(c.score < 70);
    }

    #[test]
    fn nav_inflation_penalised() {
        let mut nodes: Vec<serde_json::Value> = (0..10)
            .map(|i| json!({"type": "heading", "content": format!("Overview {i}"), "breadcrumb": ["Overview"]}))
            .collect();
        nodes.push(make_node("text", "real body content"));
        let c = assess_confidence(&nodes, "<html></html>", |n| {
            n.get("type").and_then(|v| v.as_str()) == Some("heading")
                && n.get("breadcrumb").and_then(|v| v.as_array()).map(|a| a.len() <= 1).unwrap_or(false)
        });
        assert!(c.reason.contains("nav"));
    }

    #[test]
    fn thin_content_at_scale_penalised() {
        let nodes: Vec<serde_json::Value> = (0..25)
            .map(|i| json!({"type": "heading", "content": format!("h{i}"), "depth": 2}))
            .collect();
        let c = assess_confidence(&nodes, "<html></html>", |_| false);
        // 25 nodes >= 20, but very thin content → penalty
        assert!(c.reason.contains("thin") || c.level == "low" || c.level == "none");
    }
}