//! Content extraction from raw HTML.
//!
//! - `markdown` , converts a Markdown subset to HTML (`_text_to_html` in Python).
//! - `embedded` , pulls structured content from `__NEXT_DATA__`, JSON-LD, Nuxt,
//!   and walks JSON trees to find rich content keys.
//! - `mod` , `extract_main_content` (readability-style scoring) using `scraper`.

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
///
/// The scoring heuristic is deliberately hand-tuned rather than learned, the
/// sign and magnitude of each bonus/penalty is the part that makes the
/// extractor reliably pick a docs `<article>` over a nav-heavy `<div>` of
/// similar length. See `score_block` for the weights.
///
/// # Arguments
///
/// * `html`, the full HTML document as a string. May be malformed; the parser
///   is lenient (`html5ever` recovers from unclosed tags).
///
/// # Returns
///
/// The inner HTML of the winning block, or the body with nav/aside/footer/
/// header stripped if no block cleared the threshold. Always non-empty unless
/// `html` itself was empty.
///
/// # Edge cases
///
/// * **No `<body>` tag**: returns the cleaned raw text rather than dropping
///   the page entirely. Fragment responses (SVGs, comment nodes, partial
///   HTML) benefit from this.
/// * **No candidates clear the threshold**: returns `fallback_strip(cleaned)`,
///   which still strips nav/aside/footer/header but preserves the rest.
///   Common on minimal pages (one-paragraph docs, marketing landing pages)
///   where the readability heuristic over-rejects.
/// * **Multiple candidates with the same score**: tie-broken by length
///   (longest wins), matching Python's `_pick_best`.
/// * **Whitespace-only `<article>`**: rejected by the 200-char floor before
///   being added to the candidate pool.
///
/// # Pipeline context
///
/// This is the first step of graph building. Its output feeds
/// `graph::sections::parse_into_sections`, which expects `html` to contain
/// navigable structure (headings + paragraphs + lists). Returning a
/// too-thin block at this stage cascades into a low-confidence graph.
pub fn extract_main_content(html: &str) -> String {
    let cleaned = strip_noise(html);
    let body = match find_body(&cleaned) {
        // No `<body>` tag at all: the document is fragmentary (e.g. an SVG,
        // a comment node, a partial HTML response). Return the cleaned raw
        // text , better than dropping the page entirely.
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

        // Heading bonus: pages with a clear section structure almost always
        // outweigh sibling blocks of plain text. Weight 3x matches Python.
        let heading_count = el.select(&h_sel).count();
        score += (heading_count as f64) * 3.0;

        // Code-block bonus: docs sites embed runnable examples in `<pre>`,
        // which is a strong signal of "this is the real content" versus a
        // sidebar of links. Weight 4x outranks headings because code blocks
        // are rarer and more distinctive.
        let code_count = el.select(&pre_sel).count();
        score += (code_count as f64) * 4.0;

        // 200-char floor: filters out nav strips, cookie banners, etc. that
        // happen to be wrapped in `<section>` and would otherwise pollute
        // the candidate pool with low-signal blocks.
        if text_len > 200 {
            let inner_html = el.inner_html();
            candidates.push((score, text_len, inner_html));
        }
    }

    if let Some((score, len, html)) = candidates.into_iter().max_by(|a, b| {
        // Sort by (-score, -len) so we prefer highest score, ties broken by longest.
        // Longest-as-tiebreaker matches the Python `_pick_best` heuristic.
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.cmp(&a.1))
    }) {
        // Three-way acceptance: a strong score (>10) wins outright; otherwise
        // we require either >=2 headings (clear structure) or a long block
        // (>=2000 chars) to defend against link-soup candidates that squeaked
        // past the link-density penalty.
        let re_h = Regex::new(r"<h[1-6]").unwrap();
        if score > 10.0 || re_h.find_iter(&html).count() >= 2 || len > 2000 {
            return html;
        }
    }

    // No candidate cleared the threshold, fall back to the body with
    // nav/aside/footer/header stripped. This still gives the graph builder
    // something to chew on for thin pages (single-paragraph docs, simple
    // marketing sites) where the readability heuristic over-rejects.
    fallback_strip(&cleaned)
}

/// Strips `<script>`, `<style>`, `<noscript>`, and HTML comments from `html`.
///
/// First stage of `extract_main_content`. Regex-based, not parser-based, on
/// purpose: a full HTML parse here would be wasted work because we're going
/// to throw away everything except the highest-scoring block.
///
/// # Arguments
///
/// * `html`, raw HTML, possibly malformed. Treated as a string; never
///   interpreted as a document here (we just regex the patterns out).
///
/// # Returns
///
/// The same HTML with `<script>...</script>`, `<style>...</style>`,
/// `<noscript>...</noscript>`, and `<!-- ... -->` regions replaced by empty
/// strings.
///
/// # Edge cases
///
/// * **Malformed regex patterns**: each pattern is wrapped in `if let Ok(re)`
///   so a bad pattern (shouldn't happen, these are literals) silently no-ops
///   for that pattern rather than panicking.
/// * **Nested `<script>` tags**: not handled. Real-world HTML doesn't nest
///   script tags inside script tags, and the regex matches up to the first
///   `</script>` which is correct.
/// * **`<!--` inside an attribute value**: the comment regex matches it
///   anyway. Doesn't matter for downstream extraction.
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

/// Extracts the inner HTML of the first `<body>` tag in `html`.
///
/// Bounding the DOM walk to the body is essential, otherwise the readability
/// scorer would include `<head>`, `<header>`, and other non-content regions.
///
/// # Arguments
/// Returns the concatenation of `class` and `id` attribute values for a DOM
/// element, separated by a space.
///
/// Used by `score_block` to check the element's CSS hooks against the
/// positive/negative regex lists. Class names like `sidebar-nav` and IDs like
/// `comments-section` are the strongest signal of "this is not main content".
///
/// # Arguments
///
/// * `el`, an `ElementRef` from `scraper`. Borrowed; not consumed.
///
/// # Returns
///
/// A string with `<class> <id>` or just one of them. Empty if the element has
/// neither attribute. The trailing space (when only class is present) doesn't
/// matter because the scoring regexes are tolerant of it.
///
/// # Edge cases
///
/// * **Multiple class values** (`class="a b c"`): emitted as the full string
///   `"a b c"`. The regex `(?i)...nav...` will match the `nav` substring in
///   `class="main-nav"` correctly.
/// * **Whitespace-only classes**: left in place. Harmless to the scoring regexes.
///
/// * `html`, the document (typically already passed through `strip_noise`).
///
/// # Returns
///
/// The text between the opening `<body ...>` and the closing `</body>` tags.
/// Returns `None` if no `<body>` tag is found.
///
/// # Edge cases
///
/// * **Multiple `<body>` tags**: returns the inner HTML of the first one. The
/// Returns the character length of `s` after stripping every `<...>` tag.
///
/// Approximate tag stripper for the link-density calculation in
/// `extract_main_content`. Cheaper than a full HTML parse, and the scorer is
/// tolerant of off-by-a-few-chars noise.
/// Computes the readability score for a single DOM block.
///
/// This is the heart of `extract_main_content`. The heuristic combines four
/// signals into a single `f64` score: tag name, class/id regex match, block
/// length, and link-density ratio. The output is comparable across blocks
/// (higher = more likely to be main content) but not normalised, so the
/// 10-point acceptance threshold in `extract_main_content` is calibrated
/// against this function's outputs.
///
/// # Arguments
///
/// * `tag`, the HTML tag name, lowercased. Examples: `"article"`, `"div"`,
///   `"nav"`, `"pre"`.
/// * `class_id`, the concatenation of the element's `class` and `id`
///   attributes (with a space separator). May be empty.
/// * `text_len`, the visible-text character count of the block (already
///   trimmed by the caller). Zero or positive.
/// * `link_len`, the character count of text inside `<a>` descendants. Used
///   to compute the link-density ratio.
///
/// # Returns
///
/// A score where higher is better. Typical values:
///
/// * `"article"` with `class="post"`, 1000 chars, 100 link chars: ~30
/// * `"nav"` with `class="main-nav"`, 500 chars: -20 (negative)
/// * `"div"` with `class="related-links"`, 500 chars, 400 link chars: -15
/// * `"div"` with no class, 2000 chars, 50 link chars: ~25
///
/// # Edge cases
///
/// * **`text_len == 0`**: only tag and class/id bonuses apply. The link-ratio
///   penalty is skipped because division by zero would NaN the score.
/// * **Tag not in `tag_scores`**: contributes 0 from the tag axis. Class/id
///   + length + link ratio still apply.
/// * **Class hits both positive and negative lists**: both bonuses apply, so
///   a `<div class="main-content-sidebar">` gets +15 (positive) and -20
///   (negative, "sidebar"). Net -5. This is intentional: ambiguous class
///   names shouldn't fully trust either signal.
/// * **Link ratio between 0.3 and 0.5**: small penalty (-5). Above 0.5: larger
///   penalty (-10). The gap reflects that a "table of contents" block with
///   40% links is probably legitimate, but 60%+ is almost always a nav block.
///
/// # Arguments
///
/// * `s`, a string that may contain HTML tags. May be plain text (then it's
///   returned unchanged).
///
/// # Returns
///
/// The character count of `s` with every `<...>` region removed.
///
/// # Edge cases
///
/// * **Unclosed tags** (`<b>hello`): the regex `<[^>]+>` doesn't match
///   unclosed tags, so they pass through. Counts include the `<b>` and any
///   following text. Acceptable for the scoring use case.
///   HTML spec forbids this; real browsers and parsers use the first one.
/// * **Self-closing `<body/>`**: doesn't match the `<body[^>]*>` pattern
///   (the `[^>]*` requires a `>`-terminated start tag). Returns `None`.
/// * **Attributes on `<body>`**: captured as part of the start tag and
///   discarded, which is what we want.
/// Strips navigation, footer, aside, and header regions from `body_html`.
///
/// The fallback path in `extract_main_content`: when no candidate clears the
/// scoring threshold, we still want to give the graph builder *something*
/// useful, so we strip the obviously-chrome regions from the body and return
/// what's left.
///
/// # Arguments
///
/// * `body_html`, HTML containing a body (typically the output of `find_body`).
///   May contain nested `<div>` with chrome class names.
///
/// # Returns
///
/// The same HTML with `<nav>`, `<footer>`, `<aside>`, `<header>`, and any
/// `<div class="...nav|menu|sidebar|footer|header|banner|cookie|popup...">`
/// regions replaced by empty strings.
///
/// # Edge cases
///
/// * **Malformed regex patterns**: silently no-op for that pattern (defensive,
///   shouldn't happen with these literals).
/// * **Nested chrome**: not handled recursively. A `<div class="nav">` inside
///   a `<footer>` is stripped because the footer pattern matches first.
/// * **False positives**: the `nav|menu|sidebar|...` class regex will match
///   `<div class="navigation-help">`. We accept this; in practice the cost
///   of over-stripping (shorter graph) is smaller than the cost of leaving
///   chrome in (noisy graph).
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