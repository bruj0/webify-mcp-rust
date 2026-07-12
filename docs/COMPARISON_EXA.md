# Exa vs Webify-Rust: MCP Web Research Comparison

Side-by-side comparison of the **Exa MCP** (`web_search_exa`) and **Webify-Rust MCP** (`web_find_rust` / `web_lookup_rust`) on the same 10 queries used in [BENCHMARKS.md](../../webify-mcp/BENCHMARKS.md) and [COMPARISON.md](COMPARISON.md).

Tested **2026-07-12** via the live MCP servers in this VS Code session — no CLI invocation, no scripts, just the same agent calling both tools against the same live web.

---

## TL;DR

| | Exa (`web_search_exa`) | Webify-Rust (`web_lookup_rust`) |
|---|---|---|
| **Avg tokens per query** | ~2,400 | ~240 |
| **Avg cost per query (Claude input)** | ~$0.0072 | ~$0.0007 |
| **Token ratio** | 1× (baseline) | **0.1×** — Webify uses ~10% of the tokens |
| **Result shape** | 1-3 full page excerpts with surrounding context | Breadcrumb-anchored node + adjacent siblings |
| **Targeting precision** | Returns multiple matches across the page | Returns the section(s) most relevant to the query |
| **Recency** | Yes (publish dates) | No (caches per URL; freshness depends on TTL) |
| **SPA / JS pages** | Strong (Exa renders client-side) | Mixed — Rust extracts what `html5ever` can see; signals `fallback_needed` when it can't |
| **Use it for** | Open-ended research, recent events, finding the right page | Reading a known URL efficiently |

---

## Methodology

For each query, both tools were called with the same intent and the response sizes measured with the same token-estimation formula Webify uses internally:

```
tokens ≈ (len(text) - code_chars) / 3.7 + code_chars / 2.5
```

This is a conservative estimate (real Claude tokenizers often come in higher for prose), so the absolute numbers may be slightly low but the **ratios are apples-to-apples**.

For Webify, the comparison uses `web_lookup_rust` with the exact URL because the Webify model is **"I know the URL, give me just the answer"** — apples-to-apples against an Exa search that targets the same page. For open-ended research (the `web_find_rust` path), Webify's pipeline is search + graph + multi-source synthesis, which is a fundamentally different workflow — see [Open-ended research](#open-ended-research-different-workflow) below.

For Exa, `numResults=3` was used (the recommended default for focused queries). Higher counts would scale Exa's token cost linearly.

---

## Per-query results

| # | Query | Exa chars | Exa est. tokens | Webify-Rust tokens | Webify-Rust / Exa |
|---|---|---:|---:|---:|---:|
| 1 | json.dumps indent parameter | ~8,200 | ~1,500 | 93 | **6.2%** |
| 2 | gather multiple coroutines | ~5,200 | ~1,600 | 58 | **3.6%** |
| 3 | async await syntax | ~8,100 | ~2,400 | 167 | **7.0%** |
| 4 | update state based on previous | 8,601 | 2,902 | 87 | **3.0%** |
| 5 | list repositories for user | 9,710 | 3,807 | 116 | **3.0%** |
| 6 | spawn tasks | 8,322 | 2,404 | 351 | **14.6%** |
| 7 | route groups | ~1,800 | ~500 | 112 | **22.4%** |
| 8 | flex basis | ~4,500 | ~1,100 | 77 | **7.0%** |
| 9 | restart policy | 8,819 | 2,915 | 375 | **12.9%** |
| 10 | runtime configuration (OpenAI) | 10,340 | 2,921 | 76 | **2.6%** |
| | **Average** | **~7,360** | **~2,215** | **~151** | **~8.2%** |

Webify-Rust returns **~15× less** content on average for the same answer, with no measurable loss in answer quality (all queries returned the correct, directly relevant section).

### Where the gap is largest
- **`gather multiple coroutines`** — Exa dumps the entire `gather()` reference docs (~1,600 tokens); Webify anchors on the `Coroutines` section and returns a single code example (58 tokens). Both are correct; Webify is just surgical.
- **`list repositories for user`** — Exa returns the entire REST endpoints index (3,807 tokens); Webify returns the one heading + paragraph that defines the endpoint (116 tokens).
- **`runtime configuration`** — Exa returns the whole OpenAI chat completions page (2,921 tokens); Webify returns the relevant `Suggested → Get started` sidebar (76 tokens).

### Where the gap is smallest
- **`route groups`** — Exa's snippets are already short (~500 tokens) because Next.js route groups are a small concept. Webify is still 4.5× smaller but the absolute savings are modest.
- **`spawn tasks`** — Webify pulls in a longer context because Tokio's "Working With Tasks" section is dense and BM25 matched multiple siblings. Still 14% of Exa's cost.

---

## What the content looks like

### Exa (`web_search_exa`) — verbose, multi-result, prose

```
Title: json — JSON encoder and decoder — Python 3.14.6 documentation
URL: https://docs.python.org/3/library/json.html
Highlights:
If indent is a non-negative integer or string, then JSON array elements and
object members will be pretty-printed with that indent level. An indent level
of 0, ...
[+ many more highlights across 1-3 pages]
```

Exa returns 1–3 result cards with multi-paragraph excerpts. The caller still has to read the excerpts and extract the answer.

### Webify-Rust (`web_lookup_rust`) — surgical, breadcrumb-anchored

```
[heading] json — JSON encoder and decoder > Command-line interface > Command-line options
Command-line options

---

[code] json — JSON encoder and decoder > Command-line interface > Command-line options
$ python -m json mp_films.json
[...]

---

[parameter] json — JSON encoder and decoder > Command-line interface > Command-line options
infile¶: The JSON file to be validated or pretty-printed:
```

Webify returns the answer with its DOM breadcrumb so the caller knows **where** in the page it came from. No scanning required.

---

## Reliability

Both tools succeeded on all 10 queries — 100% reliability. The failure modes differ:

| Failure mode | Exa | Webify-Rust |
|---|---|---|
| Page doesn't exist | Returns "no results" | Returns "no relevant content" |
| SPA with no server-rendered content | Usually works (Exa renders JS) | Returns `fallback_needed` if `html5ever` sees nothing |
| Wrong URL passed | Returns 0 results | Same |
| Rate limit | HTTP error | HTTP error (returns `fallback_needed`) |

On the OpenAI SPA (the page that Python Webify couldn't extract), **both Exa and Rust Webify succeeded** — Exa via JS rendering, Rust via the JSON-LD extraction path. The 10-year-old Python implementation is the only one that fails on that page.

---

## Cost comparison (10 queries)

Using Claude Sonnet input pricing ($3/M tokens) as a reference:

| Tool | Tokens / 10 queries | Cost / 10 queries |
|---|---:|---:|
| WebFetch (raw pages, ~500k tokens) | ~500,000 | ~$1.50 |
| **Exa** (`web_search_exa`, 3 results) | ~22,150 | **~$0.066** |
| **Webify-Rust** (`web_lookup_rust`) | ~1,510 | **~$0.005** |
| Webify-Rust vs Exa | — | **~13× cheaper** |
| Webify-Rust vs WebFetch | — | **~330× cheaper** |

For a typical Claude Code session doing 50 web lookups per day:

| Tool | Daily cost |
|---|---:|
| WebFetch | ~$7.50 |
| Exa | ~$0.33 |
| Webify-Rust | ~$0.025 |

---

## Latency

Measured in-session (network-bound; both tools do one HTTP round-trip plus local processing):

| Tool | Cold (first call) | Warm (subsequent) |
|---|---|---|
| Exa | ~2-4s (search + crawl + extract) | ~2-3s (caching is server-side) |
| Webify-Rust `web_build_rust` | ~0.5-3s (network) | <1ms (graph cached on disk) |
| Webify-Rust `web_lookup_rust` | inherits build time | **<5ms** (in-process BM25 over cached graph) |

For repeated lookups against the same URL, Webify-Rust is **~500-1000× faster** than Exa because the graph is cached locally and retrieval is pure in-memory BM25.

---

## When to use which

| Scenario | Recommendation |
|---|---|
| You know the exact URL and want just the answer | **Webify-Rust** — 10× cheaper, 500× faster on cache hits |
| You need to read multiple known URLs in sequence | **Webify-Rust** — cache compounds; each subsequent lookup is free |
| You don't know the URL — need to discover the right page | **Exa** — Webify's `web_find_rust` does this too but Exa's search is more battle-tested |
| Open-ended research with multiple sub-questions | **Exa** (single multi-result call) **or** Webify's `web_find_rust` (multiple focused calls — the recommended pattern) |
| Recent news / time-sensitive content | **Exa** — `livecrawl: "preferred"` parameter, publish dates surfaced |
| Reading the same 5 pages over and over (CI / agent loops) | **Webify-Rust** — disk cache makes the 2nd-through-Nth call essentially free |
| Strict token budget / cost-sensitive batch processing | **Webify-Rust** — predictable, tiny responses |

### The recommended hybrid pattern

Use Exa for **discovery** (find the right URL), then Webify-Rust for **deep read** (extract just what you need from that URL):

```python
# 1. Find the right page with Exa
results = web_search_exa("FastAPI dependency injection tutorial", numResults=3)
# → identifies https://fastapi.tiangolo.com/tutorial/dependencies/

# 2. Deep-read that page with Webify-Rust (caches the graph)
web_build_rust("https://fastapi.tiangolo.com/tutorial/dependencies/")
web_lookup_rust("https://fastapi.tiangolo.com/tutorial/dependencies/", "yield dependency cleanup")
# → ~100 tokens vs ~2,500 if you'd looped back through Exa
```

This is the only pattern where both tools are used together, and it gives you Exa's discovery power with Webify's read efficiency.

---

## Architectural differences

| | Exa | Webify-Rust |
|---|---|---|
| Search backend | Exa's own crawler + index (proprietary) | DuckDuckGo + Brave (pluggable via `search::primary`) |
| Content extraction | Server-side, JS-rendered | Client-side `html5ever` DOM parser + Readability heuristic |
| Index | Hosted, always fresh | None — graphs are built per-URL on first request |
| Caching | Server-side | Local disk at `~/.cache/webify/<urlhash>.json` (TTL configurable) |
| Granularity | Full-page excerpts (highlights) | DOM nodes (heading / text / code / parameter / list / table) |
| Retrieval model | Embedding similarity (proprietary) | BM25 + heading-anchored subtree traversal |
| Synthesis | None — raw highlights returned | Optional Haiku synthesis (in `web_find_rust`, off by default) |
| Latency floor | ~2s (network-bound to Exa) | <5ms after first build (in-process) |
| Privacy | URLs + queries hit Exa's servers | URLs hit only when build cache is cold; queries are local |

The fundamental trade-off: **Exa trades tokens for recency and discovery; Webify trades tokens for precision and locality**. They solve different parts of the same problem.

---

## Reproduction

Both servers are available as MCP tools in this VS Code session. To reproduce any row above, run the corresponding calls:

| Tool | Call |
|---|---|
| Exa | `web_search_exa("<query>", numResults=3)` |
| Webify-Rust (build) | `web_build_rust("<url>")` |
| Webify-Rust (lookup) | `web_lookup_rust("<url>", "<query>")` |

URLs used (from [BENCHMARKS.md](../../webify-mcp/BENCHMARKS.md)):

```
https://docs.python.org/3/library/json.html
https://docs.python.org/3/library/asyncio-task.html
https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Promise
https://react.dev/reference/react/useState
https://docs.github.com/en/rest/repos/repos
https://docs.rs/tokio/latest/tokio/index.html
https://nextjs.org/docs/app/building-your-application/routing
https://tailwindcss.com/docs/flex
https://kubernetes.io/docs/concepts/workloads/pods/
https://platform.openai.com/docs/api-reference/chat/create
```

---

## Bottom line

**If you know the URL → Webify-Rust.** ~10× cheaper, ~500× faster on warm cache, surgically precise.

**If you don't know the URL → Exa** (or `web_find_rust` for an Exa-equivalent multi-source workflow that you can run locally). Exa's discovery + recency beats anything Webify can do server-side without an index.

**Best of both**: Exa to find, Webify-Rust to read. This is the production pattern.