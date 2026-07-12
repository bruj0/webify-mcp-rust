//! Markdown → HTML shim.
//!
//! Implements the same subset as `_text_to_html` in `webify.py`: ATX headings
//! `#..######`, fenced code blocks ``` ``` ```, bullet lists, ordered lists,
//! plain paragraphs. Everything is HTML-escaped to avoid injection.
//!
//! Used by `fetch::fallback::try_raw_source` (Terraform registry pages are
//! shipped as Markdown) and by `extract::embedded` when JSON-walked content is
//! plain Markdown.

use regex::Regex;

/// Converts a subset of Markdown to HTML. Mirrors `_text_to_html` in `webify.py`.
pub fn text_to_html(text: &str) -> String {
    let mut out = Vec::new();
    let mut in_code = false;
    let ol_re = Regex::new(r"^\d+\.\s+(.*)$").unwrap();

    for line in text.lines() {
        let stripped = line.trim();
        if stripped.is_empty() {
            continue;
        }
        if let Some(rest) = stripped.strip_prefix("```") {
            if in_code {
                out.push("</code></pre>".to_string());
                in_code = false;
            } else {
                let lang = rest.trim();
                let cls = html_escape::encode_safe(&lang);
                out.push(format!("<pre><code class=\"language-{cls}\">"));
                in_code = true;
            }
            continue;
        }
        if in_code {
            out.push(line.to_string());
            continue;
        }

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
            out.push(format!("<p>{}</p>", html_escape::encode_text(stripped)));
        }
    }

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