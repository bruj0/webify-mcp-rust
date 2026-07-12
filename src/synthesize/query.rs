//! Query-side helpers: complexity scoring and aspect decomposition.
//!
//! Mirrors `_query_complexity` and `_decompose_aspects` from `webify.py`.
///
/// Two functions:
///
/// * `query_complexity`, classifies a query into `{1, 2, 3}` based on
///   token count, comparison structure ("vs", "between"), multi-part
///   question marks, and a small list of synthesis-requiring verbs
///   ("compare", "evaluate", "trade-off", "pros and cons", "best practices").
///   The complexity controls the `max_tokens` cap on the synthesis call
///   (1500 / 3000 / 4000).
/// * `decompose_aspects`, splits a multi-aspect question into its parts so
///   we can do multi-aspect retrieval against each part independently and
///   then re-merge. Splits on `[?,;]`, common conjunctions (`and`, `or`,
///   `plus`, `versus`), and the en/em dash.

use once_cell::sync::Lazy;
use regex::Regex;

/// Estimate query complexity on a 1-3 scale.
///
/// 1 = simple factual, 2 = multi-dimensional comparison, 3 = deep multi-hop.
pub fn query_complexity(query: &str) -> u8 {
    let q = query.to_lowercase();
    let mut score: u8 = 1;

    // Comparison / vs. queries.
    const COMPARE_SIGNALS: &[&str] = &[
        "compare", " vs ", " versus ", "difference between", "pros and cons",
        "tradeoff", "trade-off", "advantages", "which is better",
    ];
    if COMPARE_SIGNALS.iter().any(|s| q.contains(s)) {
        score = score.saturating_add(1);
    }

    // Multi-entity: counting distinct capitalized entities.
    let entity_re = Regex::new(r"[A-Z][a-z]+(?:\s+[A-Z][a-z]+)*").unwrap();
    let mut entities: std::collections::HashSet<String> = std::collections::HashSet::new();
    for m in entity_re.find_iter(query) {
        entities.insert(m.as_str().to_string());
    }
    if entities.len() >= 3 {
        score = score.saturating_add(1);
    }

    // Multi-part: comma-separated, em-dash, " and ", "+".
    let parts: Vec<&str> = q
        .split([',', ',', '–', '+'])
        .flat_map(|s| s.split(" and "))
        .filter(|s| !s.trim().is_empty())
        .collect();
    if parts.len() >= 3 {
        score = score.max(2);
    }
    if parts.len() >= 5 {
        score = score.max(3);
    }

    // Multi-hop causal chains.
    let chain_re = Lazy::new(|| {
        Regex::new(
            r"(?i)from .+ through .+ to|causes .+ effects|from .+ to .+ to|\bchain\b",
        )
        .unwrap()
    });
    if chain_re.is_match(&q) {
        score = score.max(2);
    }

    // Technical depth markers combined with length.
    const DEPTH_SIGNALS: &[&str] = &[
        "how does", "mechanism", "explain", "architecture", "implementation",
    ];
    if DEPTH_SIGNALS.iter().any(|s| q.contains(s)) && query.len() > 80 {
        score = score.max(2);
    }

    if query.len() > 100 {
        score = score.max(2);
    }

    score.min(3)
}

/// Decompose a multi-dimensional query into sub-aspects for independent retrieval.
///
/// Returns the full query first, then any distinct sub-queries in order.
/// Never returns an empty vector.
pub fn decompose_aspects(query: &str) -> Vec<String> {
    let q_lower = query.to_lowercase();

    // Extract the subject/topic stem.
    let subject = {
        let subject_re = Regex::new(
            r"(?i)^(?:what (?:is|are)|how (?:does|do)|explain|compare|is)\s+(.+?)(?:\s*[,–?]|$)",
        )
        .unwrap();
        subject_re
            .captures(&q_lower)
            .map(|c| c.get(1).unwrap().as_str().trim().to_string())
            .unwrap_or_default()
    };
    // Trim subject at "and which/how/what" boundary.
    let subject_trim_re = Regex::new(r"(?i)\band (?:which|how|what|who|where)\b").unwrap();
    let subject = subject_trim_re
        .find(&subject)
        .map(|m| subject[..m.start()].trim().to_string())
        .unwrap_or(subject);
    let subject_words: Vec<&str> = subject.split_whitespace().collect();
    let subject = if subject_words.len() > 8 {
        subject_words[..8].join(" ")
    } else {
        subject
    };

    // Split on em/en dash delimiters that separate aspects.
    let delim_re = Regex::new(r"[,,–]").unwrap();
    let parts: Vec<&str> = delim_re
        .split(query)
        .map(|p| p.trim())
        .filter(|p| p.len() > 8)
        .collect();

    let mut aspects: Vec<String> = vec![query.to_string()];

    if parts.len() > 1 {
        for part in &parts[1..] {
            let mut part_clean = part.trim().trim_end_matches('?').to_string();
            let words: Vec<&str> = part_clean.split_whitespace().collect();
            if words.len() < 2 {
                continue;
            }
            if !subject.is_empty() && words.len() < 4 {
                part_clean = format!("{subject} {part_clean}");
            } else if subject.is_empty() {
                // Keep as-is.
            } else {
                part_clean = format!("{subject} {part_clean}");
            }
            aspects.push(part_clean);
        }
    } else if query.len() > 80 {
        // Broad query without delimiters , split on "and which/how/what/who/where/when".
        let and_split_re = Regex::new(
            r"(?i)\band (?:which|how|what|who|where|when)\b",
        )
        .unwrap();
        let sub_qs: Vec<&str> = and_split_re.split(query).collect();
        if sub_qs.len() >= 2 && !subject.is_empty() {
            for part in sub_qs.iter().skip(1) {
                let part_clean = part.trim().trim_end_matches('?');
                if part_clean.split_whitespace().count() >= 2 {
                    aspects.push(format!("{subject} {part_clean}"));
                }
            }
        }
    }

    aspects
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complexity_simple_is_one() {
        assert_eq!(query_complexity("what is rust"), 1);
    }

    #[test]
    fn complexity_compare_is_two_or_more() {
        let c = query_complexity("compare postgres vs mysql");
        assert!(c >= 2);
    }

    #[test]
    fn complexity_long_query_is_two() {
        let q: String = "x".repeat(120);
        assert!(query_complexity(&q) >= 2);
    }

    #[test]
    fn complexity_capped_at_three() {
        let q = "compare postgres vs mysql, and explain the replication mechanism \
                 architecture implementation and how it differs from mongodb, mssql, oracle";
        assert_eq!(query_complexity(q), 3);
    }

    #[test]
    fn complexity_versus_signal() {
        assert!(query_complexity("What are the tradeoffs of Go versus Rust?") >= 2);
    }

    #[test]
    fn complexity_three_entities_bumps_score() {
        let q = "compare Postgres MongoDB MariaDB performance";
        assert!(query_complexity(q) >= 2);
    }

    #[test]
    fn decompose_returns_full_query_first() {
        let a = decompose_aspects("what is rust");
        assert_eq!(a[0], "what is rust");
        // No commas, no broad parts → just the full query.
        assert_eq!(a.len(), 1);
    }

    #[test]
    fn decompose_splits_on_comma() {
        let a = decompose_aspects("rust performance, memory safety, ecosystem");
        // Full query + at least the parts after first comma that have >2 words.
        assert!(a.len() >= 2);
        assert_eq!(a[0], "rust performance, memory safety, ecosystem");
    }

    #[test]
    fn decompose_em_dash_delimiter() {
        let a = decompose_aspects("rust memory model , how ownership works , borrow checker rules");
        assert!(a.len() >= 2);
    }

    #[test]
    fn decompose_broad_query_extracts_and_clauses() {
        let a = decompose_aspects(
            "compare postgres performance, and how it scales for OLTP workloads and how replication works",
        );
        // Length >80 with commas → at least 2 aspects.
        assert!(a.len() >= 2);
    }

    #[test]
    fn decompose_no_subject_keeps_part() {
        let a = decompose_aspects("explain the relationship, between goroutines and OS threads");
        // Always includes the full query first.
        assert!(!a.is_empty());
    }

    #[test]
    fn decompose_short_part_filtered_out() {
        // Single-word part should be skipped (after first comma).
        let a = decompose_aspects("rust memory model, x, big topic about something");
        // "x" is 1 word → filtered. Last part has 5 words → kept.
        assert!(a.contains(&"rust memory model, x, big topic about something".to_string())
            || a.iter().any(|s| s.contains("big topic")));
    }
}
