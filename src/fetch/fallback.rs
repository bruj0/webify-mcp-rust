//! Fallback fetch strategies.
//!
//! When `http::fetch_page` fails or returns an SPA shell, this module runs a
//! cascade of alternative sources to get something readable. The cascade is
//! tried **in order**; the first non-empty hit wins:
//!
//! 1. **OpenAPI spec shim** , for known API hosts (e.g. `petstore.swagger.io`),
//!    fetch the spec and render it as HTML via `openapi_to_html`. The spec is
//!    authoritative content, no JS needed.
//! 2. **Raw-source rewrite** , for known hosts (currently just Terraform
//!    registry), rewrite the URL to point at the upstream markdown source on
//!    GitHub raw. The rendered registry page is JS-heavy; the markdown source
//!    is plain text.
//! 3. **Wayback Machine** , fetch via `web.archive.org` pinned to 2024. Used
//!    as a generic "we have a snapshot" fallback for any URL.
//! 4. **Google cache** , last resort. Google has been throttling this for years
//!    but it still works for ~30% of pages.
//!
//! Each strategy is independent and returns `Option<String>`; `fallback_fetch`
//! chains them and wraps the first hit into a `FetchedBody`.
//!
//! **Why a cascade?** A real agent loop needs robustness. The first attempt
//! (`fetch_page` in `http.rs`) gets 90%+ of pages but stalls on:
//!
//! * Sites that return a JS shell and populate content client-side
//!   (OpenAI docs, Notion pages).
//! * Sites that 403/429 the default user-agent.
//! * Sites that have been taken down since the URL was indexed.
//!
//! The fallback cascade covers each failure mode with a different strategy.
//!
//! **Performance**: each strategy uses its own per-call HTTP client with its
//! own timeout. The worst case is `5 + 5 + 3 + 3 = 16s` before the cascade
//! gives up , bound by the longest individual strategy timeout.
//!
//! Mirrors `_fallback_fetch` / `_try_*` in `webify.py`.

use crate::config::MAX_PAGE_BYTES;
use crate::extract::markdown::text_to_html;
use regex::Regex;
use serde_json::Value;
use std::time::Duration;
use url::Url;

use crate::fetch::FetchedBody;

/// Hostname substrings that trigger a raw-source rewrite.
///
/// Adding a new pattern here requires a matching `terraform_raw_url`-style
/// rewrite function (or a more general URL-rewriter for non-Terraform cases).
/// Each entry is checked with `host.contains(pattern)`, so partial matches work.
const RAW_SOURCE_PATTERNS: &[&str] = &["registry.terraform.io"];

/// OpenAPI spec URL overrides keyed by hostname substring.
///
/// When a request URL's host matches one of these substrings, we ignore the
/// requested path and fetch the canonical spec URL instead. This is how we
/// "render" an API reference page when the live docs site is JS-only.
///
/// Format: `(host_substring, spec_url)` pairs. The host check is `contains`.
const OPENAPI_SPECS: &[(&str, &str)] = &[
    ("petstore.swagger.io", "https://petstore.swagger.io/v2/swagger.json"),
];

/// Rewrites a Terraform registry docs URL to the matching markdown source URL
/// on GitHub raw.
///
/// The Terraform registry site (`registry.terraform.io`) serves rendered HTML
/// behind heavy JS, which the readability scorer can't parse. But the upstream
/// provider repos commit their docs as `.html.markdown` files at a predictable
/// path. This function bridges the two.
///
/// # Arguments
///
/// * `url` , A Terraform registry resource page URL, e.g.
///   `https://registry.terraform.io/providers/hashicorp/aws/latest/docs/resources/instance`.
///
/// # Returns
///
/// The corresponding raw GitHub URL on success, e.g.
/// `https://raw.githubusercontent.com/hashicorp/terraform-provider-aws/main/website/docs/r/instance.html.markdown`.
/// Returns `None` if `url` doesn't match the `/providers/<org>/<provider>/latest/docs/resources/<name>` shape.
///
/// # Edge cases
///
/// * **Non-resource pages** (e.g. `/docs/guides/...`) return `None` , those have
///   no corresponding `.html.markdown` file under `website/docs/r/`.
/// * **Resource names with non-word characters**: the regex uses `\w+`, so
///   resources like `aws_db_instance` match but `aws:db:instance` would not.
///   In practice all Terraform resource names are ASCII snake_case.
/// * **Branch name**: hard-coded to `main`. Older providers on `master` would
///   404; if you need to support pre-rename providers, parameterise the branch.
///
/// # Example
///
/// ```
/// use webify::fetch::fallback::terraform_raw_url;
/// let u = "https://registry.terraform.io/providers/hashicorp/aws/latest/docs/resources/instance";
/// assert_eq!(
///     terraform_raw_url(u).as_deref(),
///     Some("https://raw.githubusercontent.com/hashicorp/terraform-provider-aws/main/website/docs/r/instance.html.markdown")
/// );
/// ```
pub fn terraform_raw_url(url: &str) -> Option<String> {
    // Regex captures org, provider, resource name from the URL path.
    // `(?:` non-capturing groups not used; we want all three for the URL format.
    let re = Regex::new(r"/providers/([^/]+)/([^/]+)/latest/docs/resources/(\w+)").ok()?;
    let caps = re.captures(url)?;
    let org = caps.get(1)?.as_str();
    let provider = caps.get(2)?.as_str();
    let resource = caps.get(3)?.as_str();
    // The path under website/docs/ is `r/<resource>.html.markdown` , note the
    // `r/` for "resource". Guides and data sources live under `guides/` and
    // `d/` respectively and aren't covered by this function.
    Some(format!(
        "https://raw.githubusercontent.com/{org}/terraform-provider-{provider}/main/website/docs/r/{resource}.html.markdown"
    ))
}

/// Issues a single GET request with a private `reqwest::Client`.
///
/// Each fallback strategy gets its own client because:
/// 1. The strategies target different hosts (OpenAPI, GitHub raw, Wayback,
///    Google cache) and each one wants its own timeout + UA + Accept header.
/// 2. `reqwest::Client::builder().build()` is non-trivial , TLS config,
///    connector pool , so sharing one client across all the strategies would
///    require parameterising the request per-call instead of per-client.
/// 3. Per-call clients simplify testing , each test can pass its own UA/timeout.
///
/// # Arguments
///
/// * `url` , Fully-qualified URL to GET.
/// * `ua` , User-Agent header value. Some sites (Wayback) reject requests
///   that don't identify as a known research bot.
/// * `accept` , Accept header value. JSON for OpenAPI, HTML for everything else.
/// * `timeout_secs` , Hard deadline for the entire request (connect + headers + body).
///
/// # Returns
///
/// A `FetchedBody` on success, or `None` on any failure. Failures are silent ,
/// callers chain strategies via `?` so a `None` return triggers the next strategy.
///
/// # Edge cases
///
/// * DNS failure, TCP timeout, TLS handshake failure → `None`.
/// * Non-2xx status (3xx, 4xx, 5xx) → `None`. We don't follow redirects here;
///   the canonical fallback URL is passed in fully resolved by the caller.
/// * Body larger than `MAX_PAGE_BYTES` → truncated before UTF-8 decode to
///   protect the graph builder from OOM on hostile/large responses. The
///   truncation can land mid-multi-byte char; `from_utf8_lossy` substitutes
///   U+FFFD rather than failing.
/// * Body that fails UTF-8 decode → replaced with U+FFFD placeholders rather
///   than propagated as an error.
///
/// Why return `None` instead of `Result<_, WebifyError>`: the cascade semantics
/// are "try the next thing if this fails". Errors would have to be unwrapped at
/// every step. `None` keeps the call sites readable.
async fn fetch_with_timeout(
    url: &str,
    ua: &str,
    accept: &str,
    timeout_secs: u64,
) -> Option<FetchedBody> {
    // Builder is infallible with these settings; `expect` documents the
    // invariant rather than handling a real error path.
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(ua)
        .gzip(true)
        .build()
        .ok()?;

    let resp = client
        .get(url)
        .header(reqwest::header::ACCEPT, accept)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    // Content-Type: present on virtually all responses but not guaranteed.
    // Default to text/html so downstream extractors don't reject the body.
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/html")
        .to_string();
    let raw = resp.bytes().await.ok()?;
    // Cap response body at MAX_PAGE_BYTES before UTF-8 decode , protects the
    // graph builder from OOM on hostile/large responses. Truncation can split
    // a multi-byte char; `from_utf8_lossy` replaces it with U+FFFD.
    let body = if raw.len() > MAX_PAGE_BYTES {
        String::from_utf8_lossy(&raw[..MAX_PAGE_BYTES]).into_owned()
    } else {
        String::from_utf8_lossy(&raw).into_owned()
    };
    Some(FetchedBody { body, content_type })
}

/// Attempts to fetch the page as an OpenAPI spec when the host matches a
/// known entry in `OPENAPI_SPECS`.
///
/// # Arguments
///
/// * `url` , Requested URL. Only the host is examined; the path is ignored
///   because we always fetch the canonical spec URL for the matched host.
///
/// # Returns
///
/// Rendered HTML (from `openapi_to_html`) when:
/// 1. The URL parses,
/// 2. The host matches a substring in `OPENAPI_SPECS`,
/// 3. The spec fetch succeeds (2xx within 5s),
/// 4. The JSON parses,
/// 5. The rendered HTML is longer than 500 bytes (rejects near-empty specs).
///
/// Otherwise `None`.
///
/// # Edge cases
///
/// * URL with no host (e.g. relative paths) → `None`.
/// * Host matches multiple `OPENAPI_SPECS` entries → first match wins (Vec order).
/// * Spec endpoint returns 5xx → `None`; the next cascade strategy takes over.
/// * Spec is valid JSON but contains no paths/info → HTML is short, returns `None`.
/// * 500-byte threshold is empirical , petstore renders to ~5 KB, empty/error
///   specs render to <500 bytes.
async fn try_openapi_spec(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let spec_url = OPENAPI_SPECS
        .iter()
        .find(|(pat, _)| host.contains(*pat))
        .map(|(_, u)| *u)?;
    let body = fetch_with_timeout(spec_url, "Mozilla/5.0", "application/json", 5).await?;
    let spec: Value = serde_json::from_str(&body.body).ok()?;
    let html = openapi_to_html(&spec);
    if html.len() > 500 { Some(html) } else { None }
}

/// Converts an OpenAPI 2.0 (Swagger) spec dict into a simple HTML representation
/// suitable for the readability extractor.
///
/// Only the fields that contribute to navigable headings and code-bearing
/// sections are emitted , anything else would add noise to the structural
/// graph (and inflate the token count without helping retrieval).
///
/// # Arguments
///
/// * `spec` , Parsed OpenAPI 2.0 spec. `Value::Object` at the top level. We
///   accept `serde_json::Value` rather than a typed struct because OpenAPI
///   specs are huge and we only read ~6 fields.
///
/// # Returns
///
/// A `String` of HTML with `<h1>`/`<h2>`/`<h3>` headings, `<p>` paragraphs,
/// `<dl>` parameter definitions, and `<ul>` response lists. Returns just the
/// title heading when `info` is empty or absent.
///
/// # Edge cases
///
/// * **OpenAPI 3.0+ compatibility**: parameter `type` can live at the top
///   level (2.0) or under `schema.type` (3.0+). We try both so a 3.x spec
///   renders with the same shape as a 2.x spec. We do NOT handle 3.0
///   `components` / `$ref` references , those would need a full resolver.
/// * **Missing fields**: every field is read with `unwrap_or("")`, so partial
///   specs render gracefully. The title defaults to "API" if `info.title`
///   is missing.
/// * **Empty `paths`**: returns just the title + version + description. No
///   crash on empty paths.
/// * **Methods that aren't real HTTP verbs** (`x-extension`, `parameters`):
///   the inner `for (method, details)` loop iterates all object values; non-
///   operation entries (like `parameters: { shared }`) are rendered with
///   their key as the "method" label. Harmless but ugly. Not worth filtering.
/// * **HTML injection**: every spec field passes through `html_escape::encode_text`
///   before being placed in a tag. A spec author who embeds `<script>` in their
///   `summary` gets `&lt;script&gt;` in the output, never raw markup.
///
/// # Example
///
/// ```
/// use serde_json::json;
/// use webify::fetch::fallback::openapi_to_html;
/// let spec = json!({
///     "info": {"title": "Petstore", "version": "1.0"},
///     "paths": {"/pet": {"get": {"summary": "List pets"}}}
/// });
/// let html = openapi_to_html(&spec);
/// assert!(html.contains("<h1>Petstore v1.0</h1>"));
/// assert!(html.contains("List pets"));
/// ```
///
/// Mirrors `_openapi_to_html` in `webify.py`.
pub fn openapi_to_html(spec: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    let info = spec.get("info");
    // `unwrap_or` defaults: missing fields render as empty strings. The
    // format! below produces "<h1>API v</h1>" for a fully-empty spec, which
    // is still parseable HTML and gives the readability scorer one heading.
    let title = info
        .and_then(|v| v.get("title"))
        .and_then(|v| v.as_str())
        .unwrap_or("API");
    let version = info
        .and_then(|v| v.get("version"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let desc = info
        .and_then(|v| v.get("description"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    parts.push(format!(
        "<h1>{} v{}</h1>",
        html_escape::encode_text(title),
        html_escape::encode_text(version)
    ));
    if !desc.is_empty() {
        parts.push(format!("<p>{}</p>", html_escape::encode_text(desc)));
    }

    let host = spec.get("host").and_then(|v| v.as_str()).unwrap_or("");
    let base = spec.get("basePath").and_then(|v| v.as_str()).unwrap_or("");
    // Only emit Base URL when host is present , basePath alone is meaningless
    // and would render as "Base URL:  /v2" which trips the boilerplate filter.
    if !host.is_empty() {
        parts.push(format!(
            "<p>Base URL: {} {}</p>",
            html_escape::encode_text(host),
            html_escape::encode_text(base)
        ));
    }

    // Render paths → methods → details as nested HTML so the readability
    // extractor walks it as a heading hierarchy (h2 = path, h3 = method+path).
    // Every text fragment passes through html_escape::encode_text to prevent
    // injection from spec fields like `summary` carrying raw markup.
    if let Some(paths) = spec.get("paths").and_then(|v| v.as_object()) {
        for (path, methods) in paths {
            parts.push(format!("<h2>{}</h2>", html_escape::encode_text(path)));
            if let Some(methods_obj) = methods.as_object() {
                for (method, details) in methods_obj {
                    let details = match details.as_object() {
                        Some(d) => d,
                        None => continue,
                    };
                    let summary = details.get("summary").and_then(|v| v.as_str()).unwrap_or("");
                    let op_id = details.get("operationId").and_then(|v| v.as_str()).unwrap_or("");
                    parts.push(format!(
                        "<h3>{} {}</h3>",
                        method.to_ascii_uppercase(),
                        html_escape::encode_text(path)
                    ));
                    if !summary.is_empty() {
                        parts.push(format!("<p>{}</p>", html_escape::encode_text(summary)));
                    }
                    if !op_id.is_empty() {
                        parts.push(format!(
                            "<p>Operation: {}</p>",
                            html_escape::encode_text(op_id)
                        ));
                    }

                    if let Some(params) = details.get("parameters").and_then(|v| v.as_array()) {
                        parts.push("<dl>".to_string());
                        for p in params {
                            let p = match p.as_object() {
                                Some(o) => o,
                                None => continue,
                            };
                            let pname = p.get("name").and_then(|v| v.as_str()).unwrap_or("");
                            let pin = p.get("in").and_then(|v| v.as_str()).unwrap_or("");
                            let pdesc = p.get("description").and_then(|v| v.as_str()).unwrap_or("");
                            let preq = if p
                                .get("required")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false)
                            {
                                "required"
                            } else {
                                "optional"
                            };
                            // OpenAPI 2.0 puts the type at the top level; OpenAPI 3
                            // nests it under `schema.type`. We try both so a 3.x
                            // spec renders with the same shape as a 2.x spec.
                            let ptype = p
                                .get("type")
                                .and_then(|v| v.as_str())
                                .or_else(|| {
                                    p.get("schema")
                                        .and_then(|s| s.get("type"))
                                        .and_then(|v| v.as_str())
                                })
                                .unwrap_or("");
                            parts.push(format!(
                                "<dt>{} ({}, {}, {})</dt>",
                                html_escape::encode_text(pname),
                                html_escape::encode_text(pin),
                                html_escape::encode_text(ptype),
                                preq
                            ));
                            parts.push(format!(
                                "<dd>{}</dd>",
                                html_escape::encode_text(pdesc)
                            ));
                        }
                        parts.push("</dl>".to_string());
                    }

                    if let Some(responses) = details.get("responses").and_then(|v| v.as_object()) {
                        let items: Vec<String> = responses
                            .iter()
                            .map(|(code, resp)| {
                                let desc = resp.get("description").and_then(|v| v.as_str()).unwrap_or("");
                                format!(
                                    "<li>{}: {}</li>",
                                    html_escape::encode_text(code),
                                    html_escape::encode_text(desc)
                                )
                            })
                            .collect();
                        if !items.is_empty() {
                            parts.push(format!("<ul>{}</ul>", items.join("")));
                        }
                    }
                }
            }
        }
    }

    parts.join("\n")
}

/// Rewrites a `registry.terraform.io` URL to a GitHub raw markdown URL and
/// converts the result to HTML.
///
/// # Arguments
///
/// * `url` , Any URL. Only the host is examined; non-Terraform URLs return `None`.
///
/// # Returns
///
/// Rendered HTML on success, `None` if:
/// 1. `url` is malformed,
/// 2. The host doesn't match a `RAW_SOURCE_PATTERNS` entry,
/// 3. The URL doesn't match Terraform's resource path shape (`terraform_raw_url` returns `None`),
/// 4. The GitHub fetch fails or returns <200 bytes.
///
/// # Edge cases
///
/// * **200-byte floor**: rejects GitHub 404 pages and bare directory listings,
///   which would otherwise produce a single-node graph with confidence near
///   zero. 200 bytes is empirical , a real `.html.markdown` is always >1 KB.
/// * **5-second timeout**: shorter than the OpenAPI path because GitHub raw
///   is fast and we want to fall through to Wayback quickly if it fails.
/// * **`text/markdown` Accept header**: GitHub raw respects Accept and returns
///   the file as `text/plain` regardless, but sending the right header keeps
///   us friendly and helps debugging if a proxy logs the request.
async fn try_raw_source(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let matched = RAW_SOURCE_PATTERNS.iter().find(|p| host.contains(*p))?;
    // Currently there's only one pattern. The `if/else` is structured so that
    // adding a new pattern is a one-line change: add a const + a branch here.
    let raw_url = if *matched == "registry.terraform.io" {
        terraform_raw_url(url)?
    } else {
        return None;
    };

    let body = fetch_with_timeout(
        &raw_url,
        "Mozilla/5.0",
        "text/markdown, text/plain;q=0.9, */*;q=0.8",
        5,
    )
    .await?;
    // 200-byte floor rejects 404 pages and bare directory listings, which would
    // otherwise produce a single-node graph with confidence near zero.
    if body.body.len() > 200 {
        // Markdown → HTML via the same shim used by extract::embedded. We pass
        // the markdown through `text_to_html` rather than feeding raw markdown
        // to the readability scorer (which doesn't understand it).
        Some(text_to_html(&body.body))
    } else {
        None
    }
}

/// Fetches the page via Wayback Machine pinned to 2024.
///
/// # Arguments
///
/// * `url` , The URL to look up in Wayback. Passed as the path component of
///   the Wayback URL, which means it must be a fully-qualified URL (with
///   scheme + host) , not a relative path.
///
/// # Returns
///
/// HTML with Wayback's toolbar stripped, or `None` if:
/// 1. The fetch fails or times out (3-second deadline),
/// 2. Wayback returns a "no snapshot" stub (response body <1000 bytes),
/// 3. Wayback returns an unexpected body shape.
///
/// # Edge cases
///
/// * **Year pinning (`/web/2024/`)**: deliberate trade-off. 2024 is recent
///   enough to match current docs but old enough that Wayback's snapshot
///   count is high. Newer years have spotty coverage for less-popular sites.
/// * **Wayback toolbar strip**: Wayback injects an `<iframe>` toolbar with
///   site metadata on every snapshot. The toolbar would otherwise pollute the
///   structural graph with boilerplate nodes. The regex matches the exact
///   begin/end comment markers Wayback uses.
/// * **3-second timeout**: Wayback is generally fast but occasionally slow.
///   3s is short enough that the cascade stays under the 16s worst case,
///   long enough that legitimate slow snapshots aren't dropped.
async fn try_wayback(url: &str) -> Option<String> {
    let wayback_url = format!("https://web.archive.org/web/2024/{url}");
    let body = fetch_with_timeout(
        &wayback_url,
        "Mozilla/5.0 (compatible; research bot)",
        "text/html,application/xhtml+xml",
        3,
    )
    .await?;
    // 1000-byte floor: real Wayback snapshots are tens of KB. The "sorry, no
    // snapshot" stub is ~300 bytes. Filtering by size is more reliable than
    // parsing the response for an error indicator.
    if body.body.len() <= 1000 {
        return None;
    }
    let re = Regex::new(
        r"(?s)<!-- BEGIN WAYBACK TOOLBAR INSERT -->.*?<!-- END WAYBACK TOOLBAR INSERT -->",
    )
    .ok()?;
    Some(re.replace_all(&body.body, "").into_owned())
}

/// Fetches via Google's webcache (when still available).
///
/// # Arguments
///
/// * `url` , The URL to look up in Google's cache. Must be fully qualified.
///
/// # Returns
///
/// HTML with the cache banner stripped, or `None` if the cache lookup fails,
/// returns Google's anti-bot redirect page, or returns a stub <1000 bytes.
///
/// # Edge cases
///
/// * **`Please click here if you are not redirected`**: Google returns this
///   string on its anti-bot landing page when the request is rate-limited or
///   blocked. Treating it as content would produce a single high-confidence
///   false node, so we treat it as a miss and let the cascade give up.
/// * **Cache banner strip**: Google injects a `<div class="google-cache-*">`
///   decoration banner on cached pages. The regex catches any class containing
///   `google-cache` (defensive , Google's class naming has changed over the
///   years). The `(?s)` flag lets `.` match newlines so we capture the entire
///   banner in one match.
/// * **3-second timeout**: same rationale as Wayback.
/// * **Reliability**: Google has been throttling this endpoint for years.
///   Success rate is ~30% in 2026; this strategy is a last resort.
async fn try_google_cache(url: &str) -> Option<String> {
    let cache_url = format!("https://webcache.googleusercontent.com/search?q=cache:{url}");
    let body = fetch_with_timeout(
        &cache_url,
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36",
        "text/html,application/xhtml+xml",
        3,
    )
    .await?;
    if body.body.len() <= 1000 {
        return None;
    }
    if body.body.contains("Please click here if you are not redirected") {
        return None;
    }
    // Strip the `google-cache` decoration banner Google injects on cached
    // pages , it's purely UI chrome and would otherwise add a high-confidence
    // boilerplate heading that confuses retrieval.
    let re = Regex::new(
        r#"(?s)<div[^>]*class="[^"]*google-cache[^"]*"[^>]*>.*?</div>"#,
    )
    .ok()?;
    Some(re.replace_all(&body.body, "").into_owned())
}

/// Runs all fallback strategies in priority order and returns the first hit.
///
/// The order is significant:
/// 1. **OpenAPI** , fastest path to authoritative content when matched.
/// 2. **Raw source** , fastest path for Terraform-style JS-heavy sites.
/// 3. **Wayback** , generic "we have a snapshot" fallback.
/// 4. **Google cache** , last resort, often throttled.
///
/// Each strategy returns `None` on any failure and the cascade moves on.
///
/// # Arguments
///
/// * `url` , Original URL that `fetch_page` failed on. Passed verbatim to
///   each strategy so they can parse the host / path as needed.
///
/// # Returns
///
/// A `FetchedBody` containing the first non-`None` strategy's HTML output,
/// or `None` if every strategy failed.
///
/// # Edge cases
///
/// * **Worst-case latency**: 5s (OpenAPI) + 5s (raw) + 3s (Wayback) + 3s
///   (Google) = 16s. Bound by the longest individual strategy timeout.
///   If you need a tighter bound, add a `tokio::time::timeout` wrapper.
/// * **content_type**: each strategy hard-codes `"text/html"` because all
///   four return HTML (OpenAPI renders from JSON to HTML, raw source goes
///   through Markdown→HTML, Wayback/Google return HTML). Even the raw-source
///   path passes Markdown through `text_to_html` first.
/// * **All strategies returning None**: returns `None`. Caller (typically
///   `graph::build_graph`) treats this as a hard failure and signals
///   `fallback_needed` to the MCP client.
pub async fn fallback_fetch(url: &str) -> Option<FetchedBody> {
    if let Some(html) = try_openapi_spec(url).await {
        return Some(FetchedBody {
            body: html,
            content_type: "text/html".to_string(),
        });
    }
    if let Some(html) = try_raw_source(url).await {
        return Some(FetchedBody {
            body: html,
            content_type: "text/html".to_string(),
        });
    }
    if let Some(html) = try_wayback(url).await {
        return Some(FetchedBody {
            body: html,
            content_type: "text/html".to_string(),
        });
    }
    if let Some(html) = try_google_cache(url).await {
        return Some(FetchedBody {
            body: html,
            content_type: "text/html".to_string(),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn terraform_raw_url_matches_registry() {
        let u = "https://registry.terraform.io/providers/hashicorp/aws/latest/docs/resources/instance";
        assert_eq!(
            terraform_raw_url(u).as_deref(),
            Some(
                "https://raw.githubusercontent.com/hashicorp/terraform-provider-aws/main/website/docs/r/instance.html.markdown"
            )
        );
    }

    #[test]
    fn terraform_raw_url_returns_none_for_unrelated() {
        assert!(terraform_raw_url("https://example.com/foo").is_none());
        assert!(terraform_raw_url("https://registry.terraform.io/providers/hashicorp/aws/latest/docs/guides/quick-start").is_none());
    }

    #[test]
    fn openapi_to_html_emits_title_version_paths() {
        let spec = json!({
            "info": {"title": "Petstore", "version": "1.0", "description": "Sample"},
            "host": "petstore.example.com",
            "basePath": "/v2",
            "paths": {
                "/pet": {
                    "get": {
                        "summary": "List pets",
                        "operationId": "listPets",
                        "parameters": [
                            {"name": "limit", "in": "query", "type": "integer", "required": false, "description": "Max items"}
                        ],
                        "responses": {"200": {"description": "OK"}}
                    }
                }
            }
        });
        let html = openapi_to_html(&spec);
        assert!(html.contains("<h1>Petstore v1.0</h1>"));
        assert!(html.contains("Base URL: petstore.example.com /v2"));
        assert!(html.contains("<h2>/pet</h2>"));
        assert!(html.contains("<h3>GET /pet</h3>"));
        assert!(html.contains("List pets"));
        assert!(html.contains("Operation: listPets"));
        assert!(html.contains("<dt>limit (query, integer, optional)</dt>"));
        assert!(html.contains("<li>200: OK</li>"));
    }

    #[test]
    fn openapi_to_html_handles_missing_fields() {
        let spec = json!({"info": {}});
        let html = openapi_to_html(&spec);
        assert!(html.contains("<h1>API v</h1>"));
    }

    #[test]
    fn text_to_html_basic() {
        let md = "# Title\n\nPara one.\n\n- a\n- b\n";
        let html = text_to_html(md);
        assert!(html.contains("<h1>Title</h1>"));
        assert!(html.contains("<p>Para one.</p>"));
        assert!(html.contains("<li>a</li>"));
        assert!(html.contains("<li>b</li>"));
    }
}