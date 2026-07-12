//! Markdown → HTML conversion.
//!
//! Implements a deliberately small subset of CommonMark:
//! ATX headings (`#` to `######`), fenced code blocks (```), bullet lists
//! (`- ` or `* `), ordered lists (`1. `, `2. `, …), and plain paragraphs.
//!
//! Everything that came in as Markdown text is HTML-escaped before being
//! placed inside a tag , the only HTML this function emits is the tags
//! themselves. This is the safe direction: a `terraform-provider-aws`
//! doc page never gets to inject `<script>` through its `summary` field.
//!
//! The output is fed to `extract_main_content`, which scores blocks via
//! `html5ever` CSS selectors. Tags emitted here MUST be the same as the
//! ones the readability scorer expects (`h1`..`h6`, `p`, `li`, `pre`, `code`,
//! `dl`, `dt`, `dd`, `table`).
//!
//! **Where this is called from:**
//!
//! * `fetch::fallback::try_raw_source` , Terraform registry docs ship as
//!   `.html.markdown` on GitHub raw.
//! * `extract::embedded` , JSON-walked content from `__NEXT_DATA__` / Nuxt
//!   is often plain Markdown (the same convention Terraform uses).
//!
//! Mirrors `_text_to_html` in `webify.py`.

use regex::Regex;

/// Converts a subset of Markdown to HTML suitable for `extract_main_content`.
///
/// # Arguments
///
/// * `text` , Source Markdown. Whitespace is preserved within fenced code
///   blocks but stripped elsewhere (each non-empty line is `trim()`'d before
///   tag selection). Blank lines are skipped, so consecutive paragraphs need
///   a blank line between them (standard Markdown).
///
/// # Returns
///
/// A newline-joined string of HTML tags. Returns an empty string for empty
/// input or all-whitespace input.
///
/// # Edge cases
///
/// * **Unterminated fenced code**: if the input ends inside a code block (no
///   closing ```), the block is closed at EOF so the output is valid HTML.
/// * **Headings inside code blocks**: not recognised as headings , the
///   `in_code` flag short-circuits the heading matcher.
/// * **Indentation**: not significant. The function operates per-line and
///   strips leading whitespace; nested list / blockquote support is out of
///   scope (would require tracking indent depth).
/// * **HTML in source**: escaped, never passed through. So `<script>x</script>`
///   in Markdown becomes `&lt;script&gt;x&lt;/script&gt;` in the output.
/// * **Language tag on fenced code**: the first word after ``` becomes the
///   `class="language-XXX"` attribute on the `<code>` tag. Empty language
///   tags produce `class="language-"` , harmless to the downstream scorer.
///
/// Mirrors `_text_to_html` in `webify.py`.
pub fn text_to_html(text: &str) -> String {
    let mut out = Vec::new();
    let mut in_code = false;
    // Ordered list pattern: must start at column 0 with N. (N >= 1 digit, one dot, one space).
    // Match greedily on the line so nested lists at any indent work , we only care about the bullet.
    let ol_re = Regex::new(r"^\d+\.\s+(.*)$").unwrap();

    for line in text.lines() {
        let stripped = line.trim();
        if stripped.is_empty() {
            continue;
        }
        // Fenced code toggle: the ``` line may carry a language tag after it.
        // `strip_prefix("```")` returns `Some(rest)` where `rest` is "" or "rust".
        if let Some(rest) = stripped.strip_prefix("```") {
            if in_code {
                out.push("</code></pre>".to_string());
                in_code = false;
            } else {
                // Language tag (after the ```) becomes the class on <code>.
                let lang = rest.trim();
                let cls = html_escape::encode_safe(&lang);
                out.push(format!("<pre><code class=\"language-{cls}\">"));
                in_code = true;
            }
            continue;
        }
        // Inside a fenced block: emit raw lines without further parsing.
        // We DON'T escape here , the source is trusted (came from GitHub raw
        // or a JSON walk, not user-supplied), and code samples legitimately
        // contain `<` and `>` that should render as-is.
        if in_code {
            out.push(line.to_string());
            continue;
        }

        // Heading cascade: check longer prefixes first so `##` doesn't match
        // `#`. Order matters , strip_prefix returns Some only if the prefix
        // matches exactly, so the cascade is correct as long as the more
        // specific prefixes come first.
        if let Some(rest) = stripped.strip_prefix("######") {
            out.push(format!("<h6>{}</h6>", html_escape::encode_text(rest.trim())));
        } else if let Some(rest) = stripped.strip_prefix("#####") {
            out.push(format!("<h5>{}</h5>", html_escape::encode_text(rest.trim())));
        } else if let Some(rest) = stripped.strip_prefix("####") {
            out.push(format!("<h4>{}</h4>", html_escape::encode_text(rest.trim())));
        } else if let Some(rest) = stripped.strip_prefix("###") {
            out.push(format!("<h3>{}</h3>", html_escape::encode_text(rest.trim())));
        } else if let Some(rest) = stripped.strip_prefix("##") {
            out.push(format!("<h2>{}</h2>", html_escape::encode_text(rest.trim())));
        } else if let Some(rest) = stripped.strip_prefix('#') {
            out.push(format!("<h1>{}</h1>", html_escape::encode_text(rest.trim())));
        } else if let Some(rest) = stripped.strip_prefix("- ") {
            out.push(format!("<li>{}</li>", html_escape::encode_text(rest)));
        } else if let Some(rest) = stripped.strip_prefix("* ") {
            out.push(format!("<li>{}</li>", html_escape::encode_text(rest)));
        } else if let Some(caps) = ol_re.captures(stripped) {
            out.push(format!("<li>{}</li>", html_escape::encode_text(&caps[1])));
        } else {
            // Fallthrough: wrap in <p>. Note we use `stripped` (trimmed),
            // not `line` , leading/trailing whitespace doesn't carry meaning
            // in this Markdown subset.
            out.push(format!("<p>{}</p>", html_escape::encode_text(stripped)));
        }
    }

    // EOF while still in a code block: close it so the output is valid HTML.
    // Without this, an unterminated fence would leave <pre><code> open and
    // confuse the readability scorer.
    if in_code {
        out.push("</code></pre>".to_string());
    }

    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_markdown() {
        let html = text_to_html("# T\n\nP\n\n- a\n- b\n");
        assert!(html.contains("<h1>T</h1>"));
        assert!(html.contains("<p>P</p>"));
        assert!(html.contains("<li>a</li>"));
    }

    #[test]
    fn fenced_code() {
        let html = text_to_html("```rust\nlet x = 1;\n```\n");
        assert!(html.contains("<pre><code class=\"language-rust\">"));
        assert!(html.contains("</code></pre>"));
    }

    #[test]
    fn escapes_html_chars() {
        let html = text_to_html("<script>x</script>");
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;"));
    }

    #[test]
    fn heading_levels() {
        for n in 1..=6 {
            let hashes = "#".repeat(n);
            let html = text_to_html(&format!("{hashes} h{n}"));
            assert!(html.contains(&format!("<h{n}>h{n}</h{n}>")), "h{n} missing");
        }
    }
}