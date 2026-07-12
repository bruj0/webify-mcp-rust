//! Content extraction from raw HTML.
//!
//! - `markdown` — converts a Markdown subset to HTML (`_text_to_html` in Python).
//! - `embedded` — pulls structured content from `__NEXT_DATA__`, JSON-LD, Nuxt,
//!   and walks JSON trees to find rich content keys.
//! - `mod` — `extract_main_content` (readability-style scoring) using `scraper`.

pub mod embedded;
pub mod markdown;

pub use embedded::{extract_json_ld, extract_next_data, extract_nuxt_data, walk_json_for_content};
pub use markdown::text_to_html;

use regex::Regex;
use scraper::{element_ref::ElementRef, Html, Selector};

/// Readability-style content extraction.
///
/// Strips `<script>`, `<style>`, `<noscript>`, and HTML comments, finds `<body>`,
/// scores each candidate block (`<main|article|section|div>`) using the same
/// heuristic as the Python implementation, and returns the highest-scoring
/// block. Falls back to the body with nav/aside/footer/header stripped if no
/// candidate clears the threshold.
pub fn extract_main_content(html: &str) -> String {
    let cleaned = strip_noise(html);
    let body = match find_body(&cleaned) {
        Some(b) => b,
        None => return cleaned,
    };

    let parsed = Html::parse_document(&format!("<html><body>{body}</body></html>"));
    let block_sel = Selector::parse("main, article, section, div").unwrap();
    let h_sel = Selector::parse("h1, h2, h3, h4, h5, h6").unwrap();
    let pre_sel = Selector::parse("pre").unwrap();
    let a_sel = Selector::parse("a").unwrap();

    let mut candidates: Vec<(f64, usize, String)> = Vec::new();

    for el in parsed.select(&block_sel) {
        let tag = el.value().name().to_lowercase();
        let class_id = class_and_id(&el);
        let text_len = el.text().collect::<String>().trim().len();
        let link_text = el
            .select(&a_sel)
            .map(|a| a.text().collect::<String>())
            .collect::<Vec<_>>()
            .join("");
        let link_len = strip_tags_len(&link_text);

        let mut score = score_block(&tag, &class_id, text_len, link_len);

        // Bonus for headings inside the block.
        let heading_count = el.select(&h_sel).count();
        score += (heading_count as f64) * 3.0;

        // Bonus for <pre> code blocks.
        let code_count = el.select(&pre_sel).count();
        score += (code_count as f64) * 4.0;

        if text_len > 200 {
            let inner_html = el.inner_html();
            candidates.push((score, text_len, inner_html));
        }
    }

    if let Some((score, len, html)) = candidates.into_iter().max_by(|a, b| {
        // Sort by (-score, -len) so we prefer highest score, ties broken by longest.
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.cmp(&a.1))
    }) {
        // Re-parse the candidate to count headings (Python checks `<h[1-6]` in the
        // raw substring).
        let re_h = Regex::new(r"<h[1-6]").unwrap();
        if score > 10.0 || re_h.find_iter(&html).count() >= 2 || len > 2000 {
            return html;
        }
    }

    // Fallback: strip nav/aside/footer/header and class-flagged divs.
    fallback_strip(&cleaned)
}

fn strip_noise(html: &str) -> String {
    let mut s = html.to_string();
    let patterns = [
        r"(?si)<script[^>]*>.*?</script>",
        r"(?si)<style[^>]*>.*?</style>",
        r"(?si)<noscript[^>]*>.*?</noscript>",
        r"(?s)<!--.*?-->",
    ];
    for pat in patterns {
        if let Ok(re) = Regex::new(pat) {
            s = re.replace_all(&s, "").into_owned();
        }
    }
    s
}

fn find_body(html: &str) -> Option<String> {
    let re = Regex::new(r"(?si)<body[^>]*>(.*?)</body>").ok()?;
    let caps = re.captures(html)?;
    Some(caps.get(1)?.as_str().to_string())
}

fn class_and_id(el: &ElementRef<'_>) -> String {
    let mut s = String::new();
    if let Some(cls) = el.attr("class") {
        s.push_str(cls);
        s.push(' ');
    }
    if let Some(id) = el.attr("id") {
        s.push_str(id);
    }
    s
}

fn strip_tags_len(s: &str) -> usize {
    let re = Regex::new(r"<[^>]+>").unwrap();
    re.replace_all(s, "").len()
}

fn score_block(tag: &str, class_id: &str, text_len: usize, link_len: usize) -> f64 {
    let pos_re = Regex::new("(?i)article|body|content|entry|main|page|post|text|blog|story|paragraph|prose|doc").unwrap();
    let neg_re = Regex::new("(?i)combx|comment|contact|footer|footnote|masthead|media|meta|outbrain|promo|related|scroll|shoutbox|sidebar|sponsor|shopping|tags|tool|widget|nav|menu|breadcrumb|cookie|banner|popup|modal|overlay|skip|pagination|toolbar").unwrap();

    let tag_scores: &[(&str, i32)] = &[
        ("article", 10), ("main", 10), ("section", 5), ("div", 3), ("p", 5),
        ("pre", 8), ("code", 6), ("table", 3), ("ul", 2), ("ol", 2), ("dl", 4),
        ("blockquote", 3), ("figure", 3),
        ("nav", -10), ("footer", -10), ("header", -5), ("aside", -8),
        ("form", -5), ("button", -5),
    ];
    let mut score: f64 = tag_scores
        .iter()
        .find(|(t, _)| *t == tag)
        .map(|(_, s)| *s as f64)
        .unwrap_or(0.0);

    if !class_id.is_empty() {
        if pos_re.is_match(class_id) {
            score += 15.0;
        }
        if neg_re.is_match(class_id) {
            score -= 20.0;
        }
    }
    if text_len > 0 {
        score += (text_len as f64 / 100.0).min(10.0);
    }
    if text_len > 0 && link_len > 0 {
        let ratio = link_len as f64 / text_len as f64;
        if ratio > 0.5 {
            score -= 10.0;
        } else if ratio > 0.3 {
            score -= 5.0;
        }
    }
    score
}

fn fallback_strip(body_html: &str) -> String {
    let mut s = body_html.to_string();
    let patterns = [
        r"(?si)<nav[^>]*>.*?</nav>",
        r"(?si)<footer[^>]*>.*?</footer>",
        r"(?si)<aside[^>]*>.*?</aside>",
        r"(?si)<header[^>]*>.*?</header>",
        r#"(?si)<div[^>]*class="[^"]*(?:nav|menu|sidebar|footer|header|banner|cookie|popup)[^"]*"[^>]*>.*?</div>"#,
    ];
    for pat in patterns {
        if let Ok(re) = Regex::new(pat) {
            s = re.replace_all(&s, "").into_owned();
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_picks_article_over_nav() {
        let html = r#"
            <html><body>
                <nav class="main-nav"><a href="/x">x</a></nav>
                <article class="post-content">
                    <h1>Title</h1>
                    <p>Body paragraph that is long enough to be a real candidate block. \
                    It needs to exceed the 200-char threshold so that the block survives \
                    the candidate filter and gets scored against competing blocks. Lorem \
                    ipsum dolor sit amet, consectetur adipiscing elit. Sed do eiusmod.</p>
                    <p>Second paragraph adding more body so the block wins.</p>
                </article>
                <footer>footer noise</footer>
            </body></html>
        "#;
        let out = extract_main_content(html);
        // Should retain the article content
        assert!(out.contains("Title"));
        assert!(out.contains("Lorem"));
        // Should drop nav and footer (via candidate selection OR fallback strip)
        assert!(!out.contains("main-nav"));
        assert!(!out.contains("footer noise"));
    }

    #[test]
    fn extract_strips_script_and_style() {
        let html = r#"<html><body><script>alert(1)</script><style>.x{}</style><p>kept body here and also more text to be above the threshold easily</p></body></html>"#;
        let out = extract_main_content(html);
        assert!(!out.contains("alert(1)"));
        assert!(!out.contains(".x{}"));
        assert!(out.contains("kept body"));
    }

    #[test]
    fn extract_handles_no_body() {
        let html = r#"<html><p>orphan</p></html>"#;
        let out = extract_main_content(html);
        assert!(out.contains("orphan"));
    }

    #[test]
    fn extract_penalises_high_link_density() {
        // Two competing candidates: the article should win despite the link soup
        // also being a div with substantial text length.
        let html = r#"<html><body>
            <article class="post-content">
                <h1>Real Article</h1>
                <p>This is a long-form paragraph with real prose content. It is dense
                with meaningful sentences and should outscore a link-heavy block of
                equivalent length. Lorem ipsum dolor sit amet, consectetur adipiscing
                elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua.</p>
                <p>Second paragraph to push the text length well over the threshold so the
                candidate survives the filter and gets scored against competing blocks.</p>
            </article>
            <div class="links-block">
                <a href="/a">short link one</a>
                <a href="/b">short link two</a>
                <a href="/c">short link three</a>
                <a href="/d">short link four</a>
                <a href="/e">short link five</a>
                <a href="/f">short link six</a>
                <a href="/g">short link seven</a>
                <a href="/h">short link eight</a>
            </div>
        </body></html>"#;
        let out = extract_main_content(html);
        // Article should win.
        assert!(out.contains("Real Article"));
    }

    #[test]
    fn extract_returns_body_when_no_candidates() {
        let html = r#"<html><body><p>only a tiny paragraph of text content that is definitely below the 200 char threshold</p></body></html>"#;
        let out = extract_main_content(html);
        assert!(out.contains("only a tiny paragraph"));
    }

    #[test]
    fn fallback_strips_nav_footer_aside_header() {
        let html = r#"<html><body>
            <nav>nav</nav>
            <p>kept body here and also more text to be above the threshold easily</p>
            <aside>aside</aside>
            <footer>footer</footer>
        </body></html>"#;
        let out = extract_main_content(html);
        assert!(!out.contains(">nav<"));
        assert!(!out.contains(">aside<"));
        assert!(!out.contains(">footer<"));
    }

    #[test]
    fn score_block_article_bonus() {
        let s = score_block("article", "x", 1000, 100);
        assert!(s > 10.0);
    }

    #[test]
    fn score_block_negative_class() {
        let s_pos = score_block("div", "main-content", 500, 0);
        let s_neg = score_block("div", "sidebar-nav", 500, 0);
        assert!(s_pos > s_neg);
    }

    #[test]
    fn score_block_penalises_high_link_ratio() {
        let s_low = score_block("div", "", 1000, 100);
        let s_high = score_block("div", "", 1000, 800);
        assert!(s_low > s_high);
    }
}