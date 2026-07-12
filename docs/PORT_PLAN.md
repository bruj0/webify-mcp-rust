# Webify-MCP → Rust Port Plan

**Source**: `/home/bruj0/projects/webify-mcp/` (Python, 2213 LOC + 131 LOC MCP server)
**Target**: `/home/bruj0/projects/webify-mcp-rust/` (Rust 2021, single binary + library)

---

## Goals

Full 1:1 functional parity with the Python implementation:

| Surface | Must match |
|---|---|
| MCP tool signatures | `web_lookup`, `web_find`, `web_build`, `web_stats` |
| Tool descriptions | identical text — drives downstream prompt policy |
| Cache file format | `{url_hash}.json`, `ml_state.json` — Rust must read Python-built caches and vice versa |
| LinUCB config | `_BANDIT_DIM=16`, `_BANDIT_ALPHA=1.0`, 6 arms |
| BM25 config | `k1=1.5, b=0.75`; field weights 1×/3×/2×; type bonuses |
| Fallback proxies | Wayback, Google cache, raw-source rewrites (Terraform registry, etc.) |
| Confidence scoring | signals + thresholds + SPA detection |
| Parallel fetch | per-URL task with timeout |
| Citation chasing | primary-source URL patterns (DOI, PubMed, .edu, etc.) |
| Haiku synthesis | optional, graceful fallback if no API key |

**Where Rust wins without effort**: real DOM via `scraper`/html5ever (replaces regex stack-balancing), true async parallelism via `tokio` (replaces GIL-bound threads), compile-time JSON Schema correctness via `schemars`.

**Where we deliberately defer**: no headless browser, no SQLite, no Python cache state beyond what's in `ml_state.json` + per-URL JSON.

---

## Stack

| Concern | Crate | Version | Why |
|---|---|---|---|
| Async runtime | `tokio` | 1 (full) | Required by `rmcp`; powers HTTP, parallelism, timeouts |
| MCP SDK | `rmcp` | 2 | Official Rust SDK, 25M downloads, stdio + macros |
| MCP macros | `rmcp-macros` | 2 | `#[tool]`, `#[tool_router]`, `#[tool_handler]` |
| HTTP client | `reqwest` | 0.12 | rustls (pure-Rust TLS), gzip, json — async, de-facto standard |
| HTML parsing | `scraper` | 0.27 | CSS selectors on top of `html5ever` — spec-correct, fast |
| HTML5 parser | `html5ever` | 0.27 | Underlying parser for `scraper` |
| Serialization | `serde` + `serde_json` | 1 | Cache I/O + MCP transport |
| JSON Schema | `schemars` | 1 | Generated `inputSchema` for MCP tools |
| CLI | `clap` | 4 (derive) | `webify build | lookup | stats | find | search` |
| Errors | `anyhow` + `thiserror` | 1 | `anyhow` at boundaries, `thiserror` in lib |
| Logging | `tracing` + `tracing-subscriber` | 0.1 / 0.3 | stderr-only (stdout reserved for MCP stdio) |
| URL parsing | `url` | 2 | Domain extraction, URL joining |
| Hashing | `sha2` + `md-5` | 0.10 / 0.10 | `_url_hash` (SHA-256), `_content_hash` (MD5) |
| HTML entities | `html-escape` | 0.2 | `_decode_entities` |
| Regex | `regex` | 1 | Token extraction, nav heading patterns, primary-source detection |
| Percent-encoding | `percent-encoding` | 2 | DDG search form encoding |
| One-time init | `once_cell` | 1 | Projection matrix lazy init for LinUCB |

**NOT included** (deliberate):
- No `nalgebra` — keep LinUCB hand-rolled to mirror Python's stdlib-only constraint.
- No `serde_json` macros beyond `json!` — schemas explicit via `schemars`.
- No `async-trait` — `rmcp` handlers are async natively.

---

## Module Layout

```
src/
├── lib.rs                  // pub mod re-exports
├── main.rs                 // MCP server entry (#[tokio::main]) — DONE
├── config.rs               // env vars, paths, constants
├── error.rs                // WebifyError (thiserror)
├── entities.rs             // decode_entities, token estimate, keyword/camel-split
├── fetch/
│   ├── mod.rs              // fetch_page, content-type guards
│   ├── http.rs             // reqwest client builder, gzip, timeouts
│   └── fallback.rs         // OpenAPI, terraform raw, wayback, google-cache
├── extract/
│   ├── mod.rs              // extract_main_content (readability scoring)
│   ├── embedded.rs         // __NEXT_DATA__, JSON-LD, Nuxt walk
│   └── markdown.rs         // text_to_html (md → html shim)
├── graph/
│   ├── mod.rs              // build_graph (orchestrator), cache I/O
│   ├── sections.rs         // parse_into_sections + Section
│   ├── nodes.rs            // GraphNode, GraphEdge, types
│   ├── confidence.rs       // _assess_confidence (signals → score)
│   └── meta.rs             // <meta> + <title> extraction, citation URL extraction
├── search/
│   ├── mod.rs              // search_web entry; brave → ddg dispatch
│   ├── brave.rs            // _search_brave
│   ├── ddg.rs              // _search_ddg (lite POST, parse results)
│   └── primary.rs          // PRIMARY_SOURCE_PATTERNS, _extract_citation_urls
├── retrieve/
│   ├── mod.rs              // retrieve() + smart_lookup()
│   ├── bm25.rs             // _build_idf, _bm25_score, _is_nav_node
│   └── subtree.rs          // _collect_subtree, anchor scoring
├── ml/
│   ├── mod.rs              // _query_complexity, _decompose_aspects, _compute_reward
│   ├── bandit.rs           // LinUCB: Sherman-Morrison, projection matrix
│   └── domain.rs           // Welford online stats + UCB
├── synthesize.rs           // _synthesize (Haiku call + graceful fallback)
└── bin/
    └── webify_cli.rs       // webify build|lookup|stats|find|search — DONE (stub)
```

**Principle**: functional core (pure scoring/parsing) + imperative shell (I/O concurrency). Each module has one reason to change.

---

## Build Order

Each step ends with `cargo clippy --all-targets -- -W clippy::all -D warnings` clean and the MCP stdio loop still booting.

| # | Step | Verify |
|---|---|---|
| 1 | **Scaffold** — `Cargo.toml` + `main.rs` + `bin/webify_cli.rs` stub; 4 stub tools | `cargo build --bin webify-mcp` succeeds; `cargo clippy -D warnings` clean; `cargo run --bin webify-mcp` accepts MCP `initialize` over stdio |
| 2 | **core: config + error + entities** | `cargo test` for entity decode, token estimate, camel split |
| 3 | **fetch::http** with `reqwest` + gzip | Smoke test against a known URL with `webify` CLI `search` (skips graph build) |
| 4 | **fetch::fallback** — OpenAPI, Terraform raw, Wayback, Google cache | Unit tests with recorded HTTP fixtures |
| 5 | **extract::markdown** + **extract::embedded** | Unit tests for `__NEXT_DATA__`, JSON-LD, Nuxt walks on canned HTML |
| 6 | **extract::mod** — readability scoring with `scraper` DOM | Compare against Python `extract_main_content` output on 2-3 fixtures |
| 7 | **graph::sections** + **graph::nodes** | Heading hierarchy parses; node types map correctly |
| 8 | **graph::confidence** + **graph::meta** | Unit tests on known-good/known-bad HTML signals |
| 9 | **graph::mod** — `build_graph` orchestrator + cache I/O | End-to-end build against a real URL; cache file format matches Python |
| 10 | **retrieve::bm25** + **retrieve::subtree** | Parity test against Python `retrieve()` on 3 cached URLs |
| 11 | **search::brave** + **search::ddg** | Smoke test with `BRAVE_SEARCH_API_KEY` and fallback |
| 12 | **ml::bandit** + **ml::domain** | Unit tests: Sherman-Morrison idempotency, Welford update; round-trip with `ml_state.json` |
| 13 | **synthesize** — single Haiku call + graceful fallback | Unit test: no key → returns fragments unchanged |
| 14 | **web_find orchestration** — parallel fetch, citation chasing, multi-aspect decomposition, reward update | End-to-end test on a query with mocked search results |
| 15 | **CLI** — wire `bin/webify_cli.rs` to real implementations | Manual test of each subcommand |
| 16 | **README.md** + Dockerfile-less install (`cargo install --path .`) | Doc review |
| 17 | **Bench sanity** — re-run a 3-query subset of `BENCHMARKS.md` against the Python baseline (optional) | Manual review |

---

## Test Strategy

- **Unit tests in-module** (`#[cfg(test)]`):
  - `entities` — entity decode, token estimate, camel split, keyword extraction
  - `graph::confidence` — each signal's threshold
  - `retrieve::bm25` — score on hand-crafted nodes; field weights; type bonuses
  - `ml::bandit` — Sherman-Morrison idempotency; arm selection with known state
  - `ml::domain` — Welford update matches NumPy
  - `ml::mod` — `_query_complexity` signals; `_decompose_aspects` splits
  - `extract::embedded` — `__NEXT_DATA__`, JSON-LD walks on canned HTML

- **Parity tests** (`tests/parity.rs`):
  - Feed 2-3 cached `webify` JSON graphs (built by Python) through `retrieve()`
  - Assert top-3 node IDs match what Python's `retrieve()` returns on the same inputs
  - Validates the cache file format is round-trip-stable

- **Integration smoke** (`tests/smoke.rs`):
  - Build the binary, launch with a fake stdio client, call `web_stats` on a fixture URL
  - Skip if no network — gated on `#[cfg(feature = "network-tests")]`

---

## Risk Register

| Risk | Mitigation |
|---|---|
| `scraper` DOM differs from regex-sliced output on weird HTML | Parity tests against Python's `extract_main_content` on 3-5 real pages before refactoring |
| `reqwest` doesn't decompress by default | Enable `.gzip(true)` on the client builder (Brave returns gzip) |
| MCP stdio must not write to stdout | All `tracing` → stderr; `eprintln!` banned in `main.rs` |
| `rmcp` macro API churn | Pin to `2.2.0` exact; doc that dep may need bump on SDK 3.x |
| Python cache file with `\xa0`/`\u00b6` in node content | `serde_json` round-trips these fine — no action |
| `serde_json::json!` macro vs. `schemars` schema drift | All tool return types use explicit `serde_json::json!` shape — no derived types on outputs |
| `tool_handler` macro only accepts string literals for `instructions` | Inline literal in macro attribute (no `const` path) — see main.rs |
| `rmcp 2.x` renamed `Content` → `ContentBlock` | All tool return sites use `ContentBlock::text(...)` |

---

## Decisions Locked

- **Scope**: Full 1:1 parity (all 4 tools + bandit + synthesis + citation chasing)
- **Parser**: `scraper` (html5ever) — real DOM, fixes regex quirks on nested HTML
- **Commits**: Local only, user pushes when ready
- **Stack**: tokio · rmcp 2.2 · reqwest (rustls, gzip) · scraper 0.27 · serde · schemars 1 · clap 4 · tracing
- **Layout**: 12-module `src/` split by concern + `bin/webify_cli.rs` for the CLI; single `webify-mcp` binary as the MCP entry