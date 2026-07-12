//! Fallback fetch strategies.
//!
//! Tries, in order: OpenAPI spec shim, raw-source rewrite (e.g. Terraform registry
//! maps to GitHub raw markdown), Wayback Machine, Google cache.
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
const RAW_SOURCE_PATTERNS: &[&str] = &["registry.terraform.io"];

/// OpenAPI spec URL overrides keyed by hostname substring.
const OPENAPI_SPECS: &[(&str, &str)] = &[
    ("petstore.swagger.io", "https://petstore.swagger.io/v2/swagger.json"),
];

/// Returns the raw GitHub URL for a Terraform registry resource page, if matched.
///
/// Example: `https://registry.terraform.io/providers/hashicorp/aws/latest/docs/resources/instance`
/// → `https://raw.githubusercontent.com/hashicorp/terraform-provider-aws/main/website/docs/r/instance.html.markdown`
pub fn terraform_raw_url(url: &str) -> Option<String> {
    let re = Regex::new(r"/providers/([^/]+)/([^/]+)/latest/docs/resources/(\w+)").ok()?;
    let caps = re.captures(url)?;
    let org = caps.get(1)?.as_str();
    let provider = caps.get(2)?.as_str();
    let resource = caps.get(3)?.as_str();
    Some(format!(
        "https://raw.githubusercontent.com/{org}/terraform-provider-{provider}/main/website/docs/r/{resource}.html.markdown"
    ))
}

async fn fetch_with_timeout(
    url: &str,
    ua: &str,
    accept: &str,
    timeout_secs: u64,
) -> Option<FetchedBody> {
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
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/html")
        .to_string();
    let raw = resp.bytes().await.ok()?;
    let body = if raw.len() > MAX_PAGE_BYTES {
        String::from_utf8_lossy(&raw[..MAX_PAGE_BYTES]).into_owned()
    } else {
        String::from_utf8_lossy(&raw).into_owned()
    };
    Some(FetchedBody { body, content_type })
}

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

/// Converts an OpenAPI 2.0 (Swagger) spec dict into a simple HTML representation.
///
/// Mirrors `_openapi_to_html` in `webify.py`.
pub fn openapi_to_html(spec: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    let info = spec.get("info");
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
    if !host.is_empty() {
        parts.push(format!(
            "<p>Base URL: {} {}</p>",
            html_escape::encode_text(host),
            html_escape::encode_text(base)
        ));
    }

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

async fn try_raw_source(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let matched = RAW_SOURCE_PATTERNS.iter().find(|p| host.contains(*p))?;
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
    if body.body.len() > 200 {
        Some(text_to_html(&body.body))
    } else {
        None
    }
}

async fn try_wayback(url: &str) -> Option<String> {
    let wayback_url = format!("https://web.archive.org/web/2024/{url}");
    let body = fetch_with_timeout(
        &wayback_url,
        "Mozilla/5.0 (compatible; research bot)",
        "text/html,application/xhtml+xml",
        3,
    )
    .await?;
    if body.body.len() <= 1000 {
        return None;
    }
    let re = Regex::new(
        r"(?s)<!-- BEGIN WAYBACK TOOLBAR INSERT -->.*?<!-- END WAYBACK TOOLBAR INSERT -->",
    )
    .ok()?;
    Some(re.replace_all(&body.body, "").into_owned())
}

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
    // The raw string literal uses the `r"..."` form here; the `class="..."`
    // substring is unambiguous because we only need to find it once and replace
    // through the closing </div>.
    let re = Regex::new(
        r#"(?s)<div[^>]*class="[^"]*google-cache[^"]*"[^>]*>.*?</div>"#,
    )
    .ok()?;
    Some(re.replace_all(&body.body, "").into_owned())
}

/// Runs all fallback strategies in priority order and returns the first hit.
///
/// Mirrors `_fallback_fetch` in `webify.py` exactly. Each strategy uses its own
/// per-call client (with its own timeout), so the overall wait is bounded by
/// `5 + 5 + 3 + 3 = 16s` in the worst case.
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