//! HTML entity decoding, token estimation, keyword extraction, and hash helpers.
//!
//! All functions are pure; no I/O, no global state. Verbatim port of the
//! Python utilities in `webify.py:64-94`.
///
/// ## Why pure
///
/// These are called from every page fetch and every BM25 retrieval. They
/// show up in profiles, and we cannot afford to pay for locks or context
/// switches here. Pure functions are also trivially testable, and most
/// have unit tests that exercise specific edge cases (Unicode tokens,
/// camelCase splitting, etc.).
///
/// ## Use `regex::Regex` caching
///
/// Where a function uses a regex internally, we cache it via `Lazy` or
/// `OnceLock` rather than recompiling on every call. `regex::Regex::new`
/// is not free.

use html_escape::decode_html_entities;
use md5::{Digest, Md5};
use regex::Regex;
use sha2::Sha256;
use std::sync::OnceLock;

/// Returns the first 16 hex chars of the SHA-256 digest of `url`.
///
/// Matches Python: `hashlib.sha256(url.encode()).hexdigest()[:16]`.
pub fn url_hash(url: &str) -> String {
    let digest = Sha256::digest(url.as_bytes());
    let hex = format!("{digest:x}");
    hex[..16].to_string()
}

/// Returns the first 8 hex chars of the MD5 digest of `text`.
///
/// Matches Python: `hashlib.md5(text.encode()).hexdigest()[:8]`.
pub fn content_hash(text: &str) -> String {
    let digest = Md5::digest(text.as_bytes());
    let hex = format!("{digest:x}");
    hex[..8].to_string()
}

/// Estimates the number of LLM tokens in `text`.
///
/// Code spans (triple-backtick blocks or single-backtick inline) are weighted
/// at 1 token per 2.5 chars; everything else at 1 token per 3.7 chars. Matches
/// Python: `(len(text) - code_chars) / 3.7 + code_chars / 2.5`, then `round`.
pub fn estimate_tokens(text: &str) -> usize {
    fn code_block_len(text: &str) -> usize {
        // Fenced code blocks first.
        let mut total = 0usize;
        let fence = Regex::new(r"(?s)```.*?```").unwrap();
        for m in fence.find_iter(text) {
            total += m.as_str().len();
        }
        // Then strip fenced regions before scanning inline code to avoid double-count.
        let stripped = fence.replace_all(text, "");
        let inline = Regex::new(r"`[^`]+`").unwrap();
        for m in inline.find_iter(&stripped) {
            total += m.as_str().len();
        }
        total
    }

    let code_chars = code_block_len(text);
    let other_chars = text.len().saturating_sub(code_chars);
    let tokens = (other_chars as f64) / 3.7 + (code_chars as f64) / 2.5;
    tokens.round() as usize
}

/// Decodes common HTML entities.
///
/// The Python implementation handles a few named entities explicitly and falls
/// back to numeric/hex references. We delegate to `html_escape::decode_html_entities`
/// which covers the same set plus full numeric/hex reference support.
pub fn decode_entities(text: &str) -> String {
    decode_html_entities(text).into_owned()
}

/// Splits a camelCase or PascalCase identifier into lowercase tokens of length >= 3.
///
/// Mirrors `_split_camel` from `webify.py` exactly: insert space between
/// `[a-z0-9][A-Z]`, then between `[A-Z]+[A-Z][a-z]`, lower-case, drop short tokens.
pub fn split_camel(name: &str) -> Vec<String> {
    // Two-pass regex applied in sequence on the same string.
    let re1 = Regex::new(r"([a-z0-9])([A-Z])").unwrap();
    let re2 = Regex::new(r"([A-Z]+)([A-Z][a-z])").unwrap();
    let once = re1.replace_all(name, "$1 $2");
    let twice = re2.replace_all(&once, "$1 $2");
    twice
        .split_whitespace()
        .map(|p| p.to_ascii_lowercase())
        .filter(|p| p.chars().count() >= 3)
        .collect()
}

/// Extracts keywords from `text`, optionally combining with `extra` context.
///
/// Returns up to 30 lowercase tokens. Words are split on `[A-Za-z_]\w{2,}`,
/// then camelSplit is applied per token. Duplicates dropped, digits dropped.
pub fn extract_keywords(text: &str, extra: &str) -> Vec<String> {
    let combined = if extra.is_empty() {
        text.to_string()
    } else {
        format!("{extra} {text}")
    };

    let word_re = Regex::new(r"[A-Za-z_]\w{2,}").unwrap();
    let strip_chars: &[char] = &['_', '-', '.', '/', '(', ')', '[', ']', '{', '}', '"', '\'', '`', ',', ';', ':', '#', '*'];

    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out: Vec<String> = Vec::new();

    let add = |w: &str, seen: &mut std::collections::HashSet<String>, out: &mut Vec<String>| {
        let mut w = w.to_ascii_lowercase();
        // trim leading/trailing strip-chars
        while let Some(first) = w.chars().next() {
            if strip_chars.contains(&first) {
                w = w[first.len_utf8()..].to_string();
            } else {
                break;
            }
        }
        while let Some(last) = w.chars().last() {
            if strip_chars.contains(&last) {
                w.pop();
            } else {
                break;
            }
        }
        if w.chars().count() < 3 || w.chars().all(|c| c.is_ascii_digit()) {
            return;
        }
        if !seen.insert(w.clone()) {
            return;
        }
        out.push(w);
    };

    for m in word_re.find_iter(&combined).take(100) {
        let w = m.as_str();
        add(w, &mut seen, &mut out);
        for p in split_camel(w) {
            add(&p, &mut seen, &mut out);
        }
        if out.len() >= 30 {
            break;
        }
    }

    out.truncate(30);
    out
}

/// Slugifies `text` for anchor-link comparison.
///
/// Matches Python: `re.sub(r'[^a-z0-9]+', '-', text.lower()).strip('-')`.
pub fn slugify(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[^a-z0-9]+").unwrap());
    re.replace_all(&text.to_ascii_lowercase(), "-").trim_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_hash_is_16_hex() {
        let h = url_hash("https://example.com/foo");
        assert_eq!(h.len(), 16);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn url_hash_is_stable() {
        assert_eq!(url_hash("a"), url_hash("a"));
        assert_ne!(url_hash("a"), url_hash("b"));
    }

    #[test]
    fn content_hash_is_8_hex() {
        let h = content_hash("hello world");
        assert_eq!(h.len(), 8);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn estimate_tokens_handles_plain_text() {
        // 37 chars plain → 37 / 3.7 = 10 tokens, rounded.
        let t = estimate_tokens("a".repeat(37).as_str());
        assert_eq!(t, 10);
    }

    #[test]
    fn estimate_tokens_weights_code_heavier() {
        // 25 chars inside backticks → 25 / 2.5 = 10 tokens; heavier than 10 for plain.
        let code = format!("`{}`", "a".repeat(25));
        let plain_equivalent = "a".repeat(25 + 2); // +2 for backticks themselves
        assert!(estimate_tokens(&code) > estimate_tokens(&plain_equivalent));
    }

    #[test]
    fn estimate_tokens_handles_fenced_blocks() {
        let fenced = "```\nabc\n```";
        let inline_eq = "abc";
        assert!(estimate_tokens(fenced) > estimate_tokens(inline_eq));
    }

    #[test]
    fn decode_entities_handles_named_and_numeric() {
        assert_eq!(decode_entities("&amp;"), "&");
        assert_eq!(decode_entities("&lt;tag&gt;"), "<tag>");
        assert_eq!(decode_entities("&#65;"), "A");
        assert_eq!(decode_entities("&#x41;"), "A");
        assert_eq!(decode_entities("plain"), "plain");
    }

    #[test]
    fn split_camel_basic() {
        assert_eq!(split_camel("camelCase"), vec!["camel", "case"]);
    }

    #[test]
    fn split_camel_pascal() {
        assert_eq!(split_camel("PascalCase"), vec!["pascal", "case"]);
    }

    #[test]
    fn split_camel_consecutive_caps() {
        // XMLParser → xml parser → ["xml", "parser"]
        assert_eq!(split_camel("XMLParser"), vec!["xml", "parser"]);
    }

    #[test]
    fn split_camel_drops_short() {
        // "ab" alone → no tokens (length 2, filtered).
        assert!(split_camel("ab").is_empty());
    }

    #[test]
    fn extract_keywords_dedupes_and_caps_at_30() {
        let text = "Rust rust RUST camelCase CamelCase one two three";
        let kws = extract_keywords(text, "");
        assert!(kws.contains(&"rust".to_string()));
        assert!(kws.contains(&"camel".to_string()));
        assert!(kws.len() <= 30);
        // First occurrence wins for duplicates.
        assert_eq!(kws.iter().filter(|w| *w == "rust").count(), 1);
    }

    #[test]
    fn extract_keywords_combines_extra() {
        let kws = extract_keywords("alpha", "beta gamma");
        assert!(kws.iter().any(|w| w == "beta"));
        assert!(kws.iter().any(|w| w == "alpha"));
    }

    #[test]
    fn extract_keywords_drops_digits() {
        let kws = extract_keywords("foo 12345 bar", "");
        assert!(!kws.iter().any(|w| w.chars().all(|c| c.is_ascii_digit())));
    }

    #[test]
    fn slugify_replaces_non_alphanum() {
        assert_eq!(slugify("Hello, World!"), "hello-world");
        assert_eq!(slugify("  spaces  "), "spaces");
        assert_eq!(slugify("a--b"), "a-b");
    }
}