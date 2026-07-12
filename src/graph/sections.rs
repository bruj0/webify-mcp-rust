//! Heading-hierarchy parser.
//!
//! Splits HTML on heading boundaries, tracks the breadcrumb stack, and
//! attaches code blocks, lists, tables, parameters, and plain text to the
//! most-recent section.
//!
//! Mirrors `parse_into_sections` + `_parse_content_block` in `webify.py`.
///
/// ## How it works
///
/// 1. Walk the parsed HTML once with `html5ever`.
/// 2. Every `<h1>`..`<h6>` pushes or pops the breadcrumb stack to maintain
///    a heading hierarchy (h2 nested under h1, h3 under h2, etc).
/// 3. Content blocks (`<pre>`, `<table>`, `<ul>`/`<ol>`, `<dl>`, plain text
///    paragraphs) are attached to the most-recent heading as
///    `ContentBlock`s.
/// 4. Anchor links within sections (`<a href="#...">`) are collected for
///    `see_also` edge construction downstream.
///
/// ## Anchor ID semantics
///
/// Each section gets an ID of the form `{url_hash}_s{counter:04}`. The
/// counter is per-page, so two different pages can have section IDs that
/// begin the same; the `url_hash` prefix disambiguates.

use crate::entities::decode_entities;
use regex::Regex;
use std::sync::OnceLock;

/// One extracted content block within a section.
#[derive(Debug, Clone, PartialEq)]
pub struct ContentBlock {
    /// One of: `"code"`, `"parameter"`, `"table"`, `"list"`, `"text"`.
    pub kind: String,
    /// Block content (decoded entities, tags stripped).
    pub content: String,
    /// Optional metadata (e.g. language for code blocks, empty otherwise).
    pub meta: String,
}

/// One heading + the content blocks that follow it until the next heading.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    /// URL-hash-prefixed stable ID.
    pub id: String,
    /// Heading text (entities decoded, trailing `#`/`¶` trimmed).
    pub heading: String,
    /// `1..=6` for headings, `0` for the implicit root section.
    pub depth: u8,
    /// Breadcrumb stack: ancestors' headings ending with this one.
    pub breadcrumb: Vec<String>,
    /// Extracted content blocks (code, params, tables, lists, prose).
    pub content_blocks: Vec<ContentBlock>,
    /// Anchor links found in the section: `(href, link_text)`.
    pub links: Vec<(String, String)>,
    /// Parent section ID (empty for top-level).
    pub parent_id: String,
    /// Child section IDs.
    pub children_ids: Vec<String>,
}

/// Parses HTML into a heading-rooted tree of sections.
///
/// Mirrors `parse_into_sections(html_content, url)` exactly. Fenced code
/// blocks are extracted before heading-splitting and re-attached during
/// content-block parsing, so heading regex never has to traverse them.
pub fn parse_into_sections(html_content: &str, url_hash: &str) -> Vec<Section> {
    // Extract <pre><code>…</code></pre> blocks up front.
    let code_blocks = extract_code_blocks(html_content);
    let content = substitute_code_placeholders(html_content, &code_blocks);

    // Split on h1..h6 boundaries. The split regex keeps the delimiters.
    let parts = split_on_headings(&content);

    let mut sections: Vec<Section> = Vec::new();
    let mut breadcrumb: Vec<String> = Vec::new();
    let mut breadcrumb_ids: Vec<String> = Vec::new();
    let mut counter: usize = 0;

    for part in &parts {
        if let Some((depth, title)) = parse_heading(part) {
            let title = clean_heading_title(&title);
            if title.is_empty() || title.chars().count() < 2 {
                continue;
            }
            // Pop breadcrumb back to one shorter than the new depth.
            while breadcrumb.len() >= depth {
                breadcrumb.pop();
                if !breadcrumb_ids.is_empty() {
                    breadcrumb_ids.pop();
                }
            }
            breadcrumb.push(title.clone());

            counter += 1;
            let section_id = format!("{url_hash}_{counter:04}");
            breadcrumb_ids.push(section_id.clone());

            let parent_id = if breadcrumb_ids.len() >= 2 {
                breadcrumb_ids[breadcrumb_ids.len() - 2].clone()
            } else {
                String::new()
            };

            sections.push(Section {
                id: section_id.clone(),
                heading: title,
                depth: depth as u8,
                breadcrumb: breadcrumb.clone(),
                content_blocks: Vec::new(),
                links: Vec::new(),
                parent_id: parent_id.clone(),
                children_ids: Vec::new(),
            });

            // Link child → parent.
            if !parent_id.is_empty() {
                if let Some(parent) = sections.iter_mut().find(|s| s.id == parent_id) {
                    parent.children_ids.push(section_id);
                }
            }
        } else if !sections.is_empty() {
            parse_content_block(part, sections.last_mut().unwrap(), &code_blocks);
        } else {
            // Pre-heading content → implicit root section.
            counter += 1;
            let section_id = format!("{url_hash}_{counter:04}");
            let mut root = Section {
                id: section_id,
                heading: "(root)".to_string(),
                depth: 0,
                breadcrumb: vec!["(root)".to_string()],
                content_blocks: Vec::new(),
                links: Vec::new(),
                parent_id: String::new(),
                children_ids: Vec::new(),
            };
            parse_content_block(part, &mut root, &code_blocks);
            sections.push(root);
        }
    }

    sections
}

fn extract_code_blocks(html: &str) -> Vec<(String, String)> {
    // Re-uses the placeholder pattern from `_save_code` in Python.
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?si)<pre[^>]*>(?:<code[^>]*>)?(.*?)(?:</code>)?</pre>"#).unwrap()
    });
    static LANG_RE: OnceLock<Regex> = OnceLock::new();
    let lang_re = LANG_RE.get_or_init(|| {
        Regex::new(r#"(?i)class="[^"]*(?:language-|lang-|highlight-)(\w+)"#).unwrap()
    });

    let mut out = Vec::new();
    for caps in re.captures_iter(html) {
        let raw = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        // Pull a language token out of the class attribute if present.
        let lang = caps
            .get(0)
            .and_then(|m| lang_re.captures(m.as_str()))
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string())
            .unwrap_or_default();
        let stripped = strip_tags(raw);
        let text = decode_entities(&stripped).trim().to_string();
        out.push((lang, text));
    }
    out
}

fn substitute_code_placeholders(html: &str, _blocks: &[(String, String)]) -> String {
    // The Python implementation swaps each <pre>…</pre> with ` __CODE_N__ ` in-place.
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?si)<pre[^>]*>(?:<code[^>]*>)?(.*?)(?:</code>)?</pre>"#).unwrap()
    });
    let mut counter = 0;
    re.replace_all(html, |_caps: &regex::Captures| {
        let placeholder = format!(" __CODE_{counter}__ ");
        counter += 1;
        placeholder
    })
    .into_owned()
}

fn split_on_headings(html: &str) -> Vec<String> {
    // We need a `re.split_inclusive`-style result but with the delimiters
    // returned. `regex` doesn't expose that, so we walk `find_iter` and slice.
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?si)(<h[1-6][^>]*>.*?</h[1-6]>)").unwrap());

    let mut parts: Vec<String> = Vec::new();
    let mut last_end = 0;
    for caps in re.captures_iter(html) {
        let m = match caps.get(0) {
            Some(m) => m,
            None => continue,
        };
        if m.start() > last_end {
            parts.push(html[last_end..m.start()].to_string());
        }
        parts.push(m.as_str().to_string());
        last_end = m.end();
    }
    if last_end < html.len() {
        parts.push(html[last_end..].to_string());
    }
    parts
}

fn parse_heading(part: &str) -> Option<(usize, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?si)<h([1-6])[^>]*>(.*?)</h[1-6]>").unwrap());
    let caps = re.captures(part)?;
    let depth: usize = caps.get(1)?.as_str().parse().ok()?;
    let inner = caps.get(2)?.as_str();
    Some((depth, strip_tags(inner).trim().to_string()))
}

fn clean_heading_title(title: &str) -> String {
    let decoded = decode_entities(title);
    // Strip trailing section-sign characters (`#` or `¶`).
    let trimmed: String = decoded
        .trim_end_matches(['#', '\u{00B6}'])
        .trim()
        .to_string();
    trimmed
}

fn strip_tags(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());
    re.replace_all(s, "").into_owned()
}

/// Attaches extracted blocks to `section`. Mutates `section.content_blocks`
/// and `section.links` in place.
fn parse_content_block(html: &str, section: &mut Section, code_blocks: &[(String, String)]) {
    let mut html = html.to_string();

    // 1. Code placeholders: substitute back to placeholder text then drop , the
    //    actual code text was already captured and emitted below.
    for (idx, (_lang, code_text)) in code_blocks.iter().enumerate() {
        let placeholder = format!("__CODE_{idx}__");
        if html.contains(&placeholder) {
            html = html.replace(&placeholder, "");
            if code_text.len() > 10 {
                section.content_blocks.push(ContentBlock {
                    kind: "code".to_string(),
                    content: code_text.clone(),
                    meta: _lang.clone(),
                });
            }
        }
    }

    // 2. Anchor links.
    static A_RE: OnceLock<Regex> = OnceLock::new();
    let a_re = A_RE.get_or_init(|| Regex::new(r#"(?s)<a[^>]*href="([^"]*)"[^>]*>(.*?)</a>"#).unwrap());
    for caps in a_re.captures_iter(&html) {
        let href = caps.get(1).map(|m| m.as_str()).unwrap_or("").to_string();
        let link_text = strip_tags(caps.get(2).map(|m| m.as_str()).unwrap_or("")).trim().to_string();
        if !href.is_empty() && !link_text.is_empty() && link_text.chars().count() > 2 {
            section.links.push((href, link_text));
        }
    }

    // 3. <dt>/<dd> parameter pairs.
    static DT_RE: OnceLock<Regex> = OnceLock::new();
    let dt_re = DT_RE.get_or_init(|| {
        Regex::new(r#"(?si)<dt[^>]*>(.*?)</dt>\s*<dd[^>]*>(.*?)</dd>"#).unwrap()
    });
    for caps in dt_re.captures_iter(&html) {
        let term = decode_entities(&strip_tags(caps.get(1).map(|m| m.as_str()).unwrap_or("")))
            .trim()
            .to_string();
        let desc = decode_entities(&strip_tags(caps.get(2).map(|m| m.as_str()).unwrap_or("")))
            .trim()
            .to_string();
        if !term.is_empty() {
            section.content_blocks.push(ContentBlock {
                kind: "parameter".to_string(),
                content: format!("{term}: {desc}"),
                meta: String::new(),
            });
        }
    }

    // 4. Tables.
    static TABLE_RE: OnceLock<Regex> = OnceLock::new();
    let table_re = TABLE_RE.get_or_init(|| Regex::new(r"(?si)<table[^>]*>(.*?)</table>").unwrap());
    static TR_RE: OnceLock<Regex> = OnceLock::new();
    let tr_re = TR_RE.get_or_init(|| Regex::new(r"(?si)<tr[^>]*>(.*?)</tr>").unwrap());
    static TH_RE: OnceLock<Regex> = OnceLock::new();
    let th_re = TH_RE.get_or_init(|| Regex::new(r"(?si)<t[hd][^>]*>(.*?)</t[hd]>").unwrap());

    for caps in table_re.captures_iter(&html) {
        let inner = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let mut table_data: Vec<String> = Vec::new();
        for row_caps in tr_re.captures_iter(inner) {
            let row = row_caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let cells: Vec<String> = th_re
                .captures_iter(row)
                .map(|c| {
                    let raw = c.get(1).map(|m| m.as_str()).unwrap_or("");
                    decode_entities(&strip_tags(raw)).trim().to_string()
                })
                .collect();
            if cells.iter().any(|c| !c.is_empty()) {
                table_data.push(cells.join(" | "));
            }
        }
        if table_data.len() >= 2 {
            section.content_blocks.push(ContentBlock {
                kind: "table".to_string(),
                content: table_data.join("\n"),
                meta: String::new(),
            });
        }
    }

    // 5. Lists.
    static LI_RE: OnceLock<Regex> = OnceLock::new();
    let li_re = LI_RE.get_or_init(|| Regex::new(r"(?si)<li[^>]*>(.*?)</li>").unwrap());
    let list_items: Vec<String> = li_re
        .captures_iter(&html)
        .map(|c| {
            let raw = c.get(1).map(|m| m.as_str()).unwrap_or("");
            decode_entities(&strip_tags(raw)).trim().to_string()
        })
        .filter(|s| s.chars().count() > 5)
        .collect();
    if list_items.len() >= 2 {
        let items: Vec<String> = list_items
            .into_iter()
            .take(20)
            .map(|i| format!("- {i}"))
            .collect();
        section.content_blocks.push(ContentBlock {
            kind: "list".to_string(),
            content: items.join("\n"),
            meta: String::new(),
        });
    }

    // 6. Prose text , kept if it adds meaningful new content beyond what we already have.
    let text = decode_entities(&strip_tags(&html));
    let whitespace_re = Regex::new(r"\s+").unwrap();
    let text = whitespace_re.replace_all(text.trim(), " ").into_owned();
    if text.chars().count() > 80 {
        let existing: String = section
            .content_blocks
            .iter()
            .map(|b| b.content.clone())
            .collect::<Vec<_>>()
            .join(" ");
        if existing.is_empty() || text.chars().count() > existing.chars().count() * 3 / 10 {
            section.content_blocks.push(ContentBlock {
                kind: "text".to_string(),
                content: text.chars().take(1000).collect(),
                meta: String::new(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simple_heading_structure() {
        let html = r#"<h1>Top</h1><p>intro</p><h2>Sub</h2><p>sub body</p><h2>Sibling</h2><p>sib body</p>"#;
        let sections = parse_into_sections(html, "abc");
        assert_eq!(sections.len(), 3);
        assert_eq!(sections[0].heading, "Top");
        assert_eq!(sections[0].depth, 1);
        assert_eq!(sections[1].heading, "Sub");
        assert_eq!(sections[1].depth, 2);
        assert_eq!(sections[1].parent_id, sections[0].id);
        assert!(sections[0].children_ids.contains(&sections[1].id));
        assert_eq!(sections[2].heading, "Sibling");
        assert_eq!(sections[2].depth, 2);
    }

    #[test]
    fn handles_preheading_content() {
        // No headings → only a (root) section. The text must clear the
        // 80-char threshold inside parse_content_block.
        let html = "orphan content before any heading at all and there is more of it here so it should survive the threshold check<p>more</p>";
        let sections = parse_into_sections(html, "x");
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].heading, "(root)");
        assert!(sections[0].content_blocks.iter().any(|b| b.kind == "text"));
    }

    #[test]
    fn breadcrumb_tracks_hierarchy() {
        let html = "<h1>Alpha</h1><h2>Bravo</h2><h3>Charlie</h3><h1>Delta</h1>";
        let sections = parse_into_sections(html, "h");
        // First section may be a (root) from the empty pre-h1 part.
        let a = sections.iter().find(|s| s.heading == "Alpha").unwrap();
        let b = sections.iter().find(|s| s.heading == "Bravo").unwrap();
        let c = sections.iter().find(|s| s.heading == "Charlie").unwrap();
        let d = sections.iter().find(|s| s.heading == "Delta").unwrap();
        assert_eq!(c.breadcrumb, vec!["Alpha", "Bravo", "Charlie"]);
        assert_eq!(d.breadcrumb, vec!["Delta"]);
        assert_eq!(a.parent_id, "");
        assert_eq!(b.parent_id, a.id);
        assert_eq!(c.parent_id, b.id);
    }

    #[test]
    fn extracts_code_blocks_before_split() {
        // Code text > 10 chars so the content-block gate is satisfied.
        let html = r#"<h1>Title</h1><pre><code class="language-rust">let x = 100; // example</code></pre><h2>Sub</h2>"#;
        let sections = parse_into_sections(html, "h");
        let title_section = sections.iter().find(|s| s.heading == "Title");
        assert!(title_section.is_some(), "no Title section: {:?}", sections.iter().map(|s| &s.heading).collect::<Vec<_>>());
        let t = title_section.unwrap();
        assert!(
            t.content_blocks.iter().any(|b| b.kind == "code" && b.content.contains("let x = 100")),
            "Title section: {:?}",
            t.content_blocks
        );
    }

    #[test]
    fn extracts_parameter_pairs() {
        let html = r#"<h1>API</h1><dl><dt>name</dt><dd>The user's name</dd><dt>age</dt><dd>Years</dd></dl>"#;
        let sections = parse_into_sections(html, "h");
        let s = &sections[0];
        let params: Vec<&str> = s
            .content_blocks
            .iter()
            .filter(|b| b.kind == "parameter")
            .map(|b| b.content.as_str())
            .collect();
        assert_eq!(params.len(), 2);
        assert!(params[0].contains("name"));
        assert!(params[1].contains("age"));
    }

    #[test]
    fn extracts_lists() {
        let html = r#"<h1>T</h1><ul><li>one item</li><li>two item</li><li>three item</li></ul>"#;
        let sections = parse_into_sections(html, "h");
        let s = &sections[0];
        assert!(s.content_blocks.iter().any(|b| b.kind == "list"));
    }

    #[test]
    fn extracts_tables() {
        let html = r#"<h1>T</h1><table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>"#;
        let sections = parse_into_sections(html, "h");
        let s = &sections[0];
        let table = s.content_blocks.iter().find(|b| b.kind == "table").unwrap();
        assert!(table.content.contains("A | B"));
        assert!(table.content.contains("1 | 2"));
    }

    #[test]
    fn clean_heading_strips_section_signs() {
        assert_eq!(clean_heading_title("Title \u{00B6}"), "Title");
        assert_eq!(clean_heading_title("Title #"), "Title");
        assert_eq!(clean_heading_title("  Trim  "), "Trim");
    }

    #[test]
    fn entities_in_headings_are_decoded() {
        let html = "<h1>Tom &amp; Jerry</h1>";
        let sections = parse_into_sections(html, "h");
        // Pre-heading content produces a (root) section; heading is in the next.
        let heading = sections.iter().find(|s| s.heading == "Tom & Jerry");
        assert!(heading.is_some(), "got: {:?}", sections.iter().map(|s| &s.heading).collect::<Vec<_>>());
    }

    #[test]
    fn anchor_links_are_collected() {
        let html = r##"<h1>T</h1><p>see <a href="#anchor">the anchor</a> below</p>"##;
        let sections = parse_into_sections(html, "h");
        assert_eq!(sections[0].links.len(), 1);
        assert_eq!(sections[0].links[0].0, "#anchor");
    }
}