//! Synthesis: query classification, aspect decomposition, and Haiku synthesis.
//!
//! Mirrors `_query_complexity`, `_decompose_aspects`, and `_synthesize` from
//! `webify.py`. The class is `MINIMAX` *not* used here — this module is invoked
//! only from the orchestration layer, which lives outside this crate's
//! responsibility.

use crate::config::anthropic_api_key;

pub mod query;

pub use query::{decompose_aspects, query_complexity};

/// Source citation used in the synthesis prompt.
#[derive(Clone, Debug)]
pub struct Source {
    /// Display title for citation.
    pub title: String,
    /// URL the fragment came from.
    pub url: String,
}

/// One Haiku call to synthesize a structured answer from fragments.
///
/// Returns the synthesis text on success. On missing key or API error,
/// returns the original `fragments` unchanged (graceful fallback).
///
/// `complexity` ∈ {1, 2, 3} controls `max_tokens`:
///
/// | complexity | max_tokens |
/// | ---------- | ---------- |
/// | 1          | 1500       |
/// | 2          | 3000       |
/// | 3          | 4000       |
pub async fn synthesize(query: &str, fragments: &str, sources: &[Source]) -> String {
    let api_key = match anthropic_api_key() {
        Some(k) if !k.is_empty() => k,
        _ => return fragments.to_string(),
    };

    let complexity = query_complexity(query);
    let source_list = sources
        .iter()
        .take(8)
        .map(|s| format!("- {} ({})", s.title, s.url))
        .collect::<Vec<_>>()
        .join("\n");

    let depth_instruction = if complexity >= 2 {
        "- This is a multi-dimensional question — cover EVERY aspect asked about in depth\n\
         - For comparisons: address each item across each dimension explicitly with specifics\n\
         - Prefer concrete data (numbers, benchmarks, versions) over vague summaries\n\
         - Be thorough — aim for a complete reference answer, not a brief summary\n\
         - Include implementation details, edge cases, and practical recommendations\n"
    } else {
        ""
    };

    let prompt = format!(
        "You are a research synthesizer. Using ONLY the source fragments below, \
         answer the question precisely and completely.\n\n\
         QUESTION: {query}\n\n\
         SOURCES USED:\n{source_list}\n\n\
         FRAGMENTS:\n{fragments}\n\n\
         Write a structured answer that:\n\
         - Covers all key mechanisms, findings, and evidence from the fragments\n\
         - Includes specific numbers, study names, or effect sizes where present\n\
         - Notes caveats and limitations explicitly\n\
         - Cites which source each major claim comes from\n\
         - Uses markdown headers and bullet points for clarity\n\
         {depth_instruction}\
         Do not add information not present in the fragments."
    );

    let max_tokens = match complexity {
        1 => 1500,
        2 => 3000,
        _ => 4000,
    };

    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
    {
        Ok(c) => c,
        Err(_) => return fragments.to_string(),
    };

    let payload = serde_json::json!({
        "model": "claude-haiku-4-5-20251001",
        "max_tokens": max_tokens,
        "messages": [{"role": "user", "content": prompt}],
    });

    let resp = client
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .json(&payload)
        .send()
        .await;

    match resp {
        Ok(r) => match r.json::<serde_json::Value>().await {
            Ok(data) => data["content"][0]["text"]
                .as_str()
                .map(|s| s.to_string())
                .unwrap_or_else(|| fragments.to_string()),
            Err(_) => fragments.to_string(),
        },
        Err(_) => fragments.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesize_falls_back_without_key() {
        std::env::remove_var("ANTHROPIC_API_KEY");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let s = rt.block_on(synthesize("test", "raw fragments", &[]));
        // Falls back to raw fragments unchanged.
        assert_eq!(s, "raw fragments");
    }

    #[test]
    fn synthesize_falls_back_when_empty_key() {
        std::env::set_var("ANTHROPIC_API_KEY", "");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let s = rt.block_on(synthesize("test", "raw fragments", &[]));
        assert_eq!(s, "raw fragments");
        std::env::remove_var("ANTHROPIC_API_KEY");
    }

    #[test]
    fn source_serializes_in_list() {
        let s = [
            Source {
                title: "Doc A".into(),
                url: "https://example.com/a".into(),
            },
            Source {
                title: "Doc B".into(),
                url: "https://example.com/b".into(),
            },
        ];
        let formatted = s
            .iter()
            .map(|x| format!("- {} ({})", x.title, x.url))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(formatted.contains("Doc A"));
        assert!(formatted.contains("Doc B"));
    }
}
