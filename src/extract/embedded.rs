//! Embedded data extraction from JS-driven sites.
//!
//! Pulls structured content out of:
//!   - `<script id="__NEXT_DATA__">` (Next.js)
//!   - `<script type="application/ld+json">` (Schema.org JSON-LD, incl. Q&A)
//!   - `window.__NUXT__ = ...` (Nuxt.js)
//!
//! Then walks the JSON tree looking for "content-shaped" keys
//! (`content`, `body`, `markdown`, `html`, ...) up to a depth cap.

use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;

/// Walks a JSON value looking for content-shaped strings.
///
/// Returns the longest content found, capped at 10_000 chars. Mirrors
/// `_walk_json_for_content` in `webify.py`. Depth-bounded to prevent
/// pathological recursion on cyclic or deeply nested payloads.
pub fn walk_json_for_content(data: &Value, max_depth: usize) -> Option<String> {
    walk_json_inner(data, max_depth, 0)
}

fn walk_json_inner(data: &Value, max_depth: usize, depth: usize) -> Option<String> {
    if depth > max_depth {
        return None;
    }

    const CONTENT_KEYS: &[&str] = &[
        "content",
        "body",
        "text",
        "description",
        "markdown",
        "html",
        "raw",
        "article",
        "post",
        "excerpt",
        "summary",
        "rendered",
    ];
    let keys: HashSet<String> = CONTENT_KEYS.iter().map(|s| s.to_lowercase()).collect();

    let mut parts: Vec<String> = Vec::new();

    match data {
        Value::Object(map) => {
            for (k, v) in map {
                if let Value::String(s) = v {
                    if s.len() > 200 && keys.contains(&k.to_lowercase()) {
                        parts.push(s.clone());
                    }
                } else if v.is_object() || v.is_array() {
                    if let Some(sub) = walk_json_inner(v, max_depth, depth + 1) {
                        if sub.len() > 200 {
                            parts.push(sub);
                        }
                    }
                }
            }
        }
        Value::Array(arr) => {
            for item in arr.iter().take(50) {
                if let Some(sub) = walk_json_inner(item, max_depth, depth + 1) {
                    if sub.len() > 200 {
                        parts.push(sub);
                    }
                }
            }
        }
        _ => {}
    }

    if parts.is_empty() {
        None
    } else {
        parts.sort_by_key(|s| std::cmp::Reverse(s.len()));
        let longest = parts.into_iter().next().unwrap();
        Some(longest.chars().take(10_000).collect())
    }
}

/// Extracts content from `<script id="__NEXT_DATA__">` blocks.
///
/// Returns the longest content-shaped string found in the embedded JSON,
/// capped at 10k chars.
pub fn extract_next_data(html: &str) -> Option<String> {
    let re = Regex::new(r#"(?s)<script[^>]*id="__NEXT_DATA__"[^>]*>(.*?)</script>"#).ok()?;
    let caps = re.captures(html)?;
    let raw = caps.get(1)?.as_str();
    let data: Value = serde_json::from_str(raw).ok()?;
    walk_json_for_content(&data, 8)
}

/// Extracts content from JSON-LD `<script type="application/ld+json">` blocks.
///
/// Looks for `articleBody`, `description`, `text`, `content`, `mainEntity`,
/// plus FAQ-style `mainEntity` lists of `{name, acceptedAnswer.text}`.
pub fn extract_json_ld(html: &str) -> Option<String> {
    let re = Regex::new(r#"(?s)<script[^>]*type="application/ld\+json"[^>]*>(.*?)</script>"#).ok()?;
    let mut parts: Vec<String> = Vec::new();
    let mut found_any = false;

    for caps in re.captures_iter(html) {
        let raw = match caps.get(1) {
            Some(m) => m.as_str(),
            None => continue,
        };
        let data: Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let Value::Object(map) = data else { continue };

        for key in ["articleBody", "description", "text", "content", "mainEntity"] {
            if let Some(Value::String(s)) = map.get(key) {
                if s.len() > 100 {
                    parts.push(s.clone());
                    found_any = true;
                }
            }
        }
        if let Some(Value::Array(entities)) = map.get("mainEntity") {
            for entity in entities.iter().take(20) {
                let Value::Object(entity_map) = entity else { continue };
                let q = entity_map
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let a = entity_map
                    .get("acceptedAnswer")
                    .and_then(|v| v.get("text"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !q.is_empty() && !a.is_empty() {
                    parts.push(format!("## {q}\n{a}"));
                    found_any = true;
                }
            }
        }
    }

    if found_any {
        Some(parts.join("\n\n"))
    } else {
        None
    }
}

/// Extracts content from Nuxt's `window.__NUXT__ = {...};` payload.
pub fn extract_nuxt_data(html: &str) -> Option<String> {
    // Nuxt ships the object literal inline; we capture from `{` to the closing `};`.
    let re = Regex::new(r"(?s)window\.__NUXT__\s*=\s*(\{.*?\});?\s*</script>").ok()?;
    let caps = re.captures(html)?;
    let raw = caps.get(1)?.as_str();
    // Sanity: must start with `{` and have JSON-looking content within the first 100 chars.
    if !raw.starts_with('{') || !raw[..raw.len().min(100)].contains('"') {
        return None;
    }
    let data: Value = serde_json::from_str(raw).ok()?;
    walk_json_for_content(&data, 6)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn walk_finds_content_key() {
        let v = json!({
            "props": {
                "pageProps": {
                    "content": "x".repeat(300),
                    "other": "short"
                }
            }
        });
        let out = walk_json_for_content(&v, 8).unwrap();
        assert_eq!(out.len(), 300);
    }

    #[test]
    fn walk_picks_longest() {
        let v = json!({
            "a": {"content": "short".repeat(50)},
            "b": {"content": "long".repeat(100)}
        });
        let out = walk_json_for_content(&v, 8).unwrap();
        assert_eq!(out.len(), 400);
    }

    #[test]
    fn walk_respects_depth() {
        let v = json!({
            "l1": {"l2": {"l3": {"l4": {"l5": {"l6": {"content": "deep".repeat(100)}}}}}}
        });
        assert!(walk_json_for_content(&v, 3).is_none());
        assert!(walk_json_for_content(&v, 8).is_some());
    }

    #[test]
    fn walk_handles_arrays() {
        let v = json!([
            {"content": "a".repeat(250)},
            {"content": "b".repeat(500)}
        ]);
        let out = walk_json_for_content(&v, 4).unwrap();
        assert_eq!(out.len(), 500);
    }

    #[test]
    fn next_data_extraction() {
        let body = "x".repeat(250);
        let html = format!(
            r#"<html><script id="__NEXT_DATA__" type="application/json">{{"props":{{"pageProps":{{"content":"{body}"}}}}}}</script></html>"#
        );
        let out = extract_next_data(&html).unwrap();
        assert!(out.len() > 200);
    }

    #[test]
    fn next_data_returns_none_when_missing() {
        assert!(extract_next_data("<html><body>nothing</body></html>").is_none());
    }

    #[test]
    fn json_ld_article_body() {
        let body = "y".repeat(300);
        let html = format!(
            r#"<script type="application/ld+json">{{"@type":"Article","articleBody":"{body}"}}</script>"#
        );
        let out = extract_json_ld(&html).unwrap();
        assert!(out.len() > 100);
    }

    #[test]
    fn json_ld_faq() {
        let html = r#"<script type="application/ld+json">
            {"@type": "FAQPage", "mainEntity": [
                {"name": "Q1", "acceptedAnswer": {"text": "A1"}},
                {"name": "Q2", "acceptedAnswer": {"text": "A2"}}
            ]}
        </script>"#;
        let out = extract_json_ld(html).unwrap();
        assert!(out.contains("## Q1"));
        assert!(out.contains("A1"));
        assert!(out.contains("## Q2"));
        assert!(out.contains("A2"));
    }

    #[test]
    fn json_ld_skips_invalid_blocks() {
        let body = "z".repeat(300);
        let html = format!(
            r#"<script type="application/ld+json">{{"not":"json}}</script>
<script type="application/ld+json">{{"@type":"Article","articleBody":"{body}"}}</script>"#
        );
        let out = extract_json_ld(&html);
        assert!(out.is_some());
    }

    #[test]
    fn nuxt_data_extraction() {
        let body = "x".repeat(300);
        // The regex is non-greedy, so we craft a payload where the outer braces
        // are the Nuxt assignment itself.
        let html = format!(
            r#"<script>window.__NUXT__ = {{"content":"{body}"}};</script>"#
        );
        let out = extract_nuxt_data(&html).unwrap();
        assert_eq!(out.len(), 300);
    }

    #[test]
    fn nuxt_data_returns_none_when_missing() {
        assert!(extract_nuxt_data("<html>plain</html>").is_none());
    }

    #[test]
    fn nuxt_data_skips_non_json() {
        let html = r#"<script>window.__NUXT__ = notjson;</script>"#;
        assert!(extract_nuxt_data(html).is_none());
    }
}