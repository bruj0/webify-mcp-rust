# Plan: Finish the Rust MCP tool stubs and rename them with `-rust` suffix

**Status:** Draft — awaiting approval before implementation
**Date:** 2026-07-12
**Goal:** Replace the 4 stub tool bodies in `src/main.rs` with real calls into the
existing Rust modules so the Rust MCP server is feature-complete, and rename the
tools with a `-rust` suffix so the Rust and Python servers can coexist side-by-side
in the same MCP client without collisions.

---

## 1. Current state (audit)

Four tools in [src/main.rs](/home/bruj0/projects/webify-mcp-rust/src/main.rs) all
return stub payloads — including `web_build` and `web_stats`, which the bench
report at [docs/COMPARISON.md](COMPARISON.md) currently treats as "working".

| Tool            | Line | Current stub payload                                                                | Real backend (exists in repo)                                            |
|-----------------|------|-------------------------------------------------------------------------------------|--------------------------------------------------------------------------|
| `web_lookup`    | 108  | `status=fallback_needed`, `tokens_used=0`, `_params=...`                             | [`retrieve::smart_lookup`](/home/bruj0/projects/webify-mcp-rust/src/retrieve/mod.rs) |
| `web_find`      | 133  | `status=stub`, `content="Rust port in progress"`                                    | [`search`](/home/bruj0/projects/webify-mcp-rust/src/search/mod.rs) + [`orchestrate`](/home/bruj0/projects/webify-mcp-rust/src/orchestrate/mod.rs) + [`synthesize`](/home/bruj0/projects/webify-mcp-rust/src/synthesize/mod.rs) |
| `web_build`     | 154  | `ok=false, error="Rust port in progress"`                                           | [`graph::build_graph`](/home/bruj0/projects/webify-mcp-rust/src/graph/mod.rs)        |
| `web_stats`     | 172  | `ok=false, error="Rust port in progress"`                                           | [`graph` stats functions](/home/bruj0/projects/webify-mcp-rust/src/graph/mod.rs)     |

**Why `web_build` returns a stub too:** during the prior session `mcp_webify web_build`
returned real data (graphs, confidence, token counts). That came from a different
code path or binary revision. The current `main.rs` head returns the stub. The
bench script in `/tmp/webify_test/bench_py.py` succeeded by directly spawning
the Rust CLI (`/home/bruj0/.cargo/bin/webify build …`), not the MCP server. So
the MCP server is not yet feature-complete — this plan fixes that.

**Naming collision:** MCP client (VS Code) namespaces tools by server name
(`webify-mcp` vs `webify-mcp-py`), so duplicate tool names *work* but are
confusing in the UI and in logs. The `-rust` suffix makes the source explicit.

---

## 2. Target tool surface

| Old name        | New name           | Wired to                                          | Behaviour parity with Python `mcp_server.py` |
|-----------------|--------------------|---------------------------------------------------|---------------------------------------------|
| `web_lookup`    | `web_lookup_rust`  | `retrieve::smart_lookup(url, query, max_results)` | identical JSON shape                        |
| `web_find`      | `web_find_rust`    | `search` → `orchestrate` → `synthesize`           | identical JSON shape                        |
| `web_build`     | `web_build_rust`   | `graph::build_graph(url, force_refresh)`          | identical JSON shape                        |
| `web_stats`     | `web_stats_rust`   | graph cache stats (node/edge counts, confidence)  | identical JSON shape                        |

The `WebifyServer` struct stays a zero-sized type. The tool bodies stay
`async fn … Result<CallToolResult, McpError>` and serialize results as
`ContentBlock::text(serde_json::to_string(...))` — same wrapping the stubs use
today.

---

## 3. Step-by-step implementation

### Step 1 — Re-export the four backend entry points

File: [src/lib.rs](/home/bruj0/projects/webify-mcp-rust/src/lib.rs)

```rust
pub mod graph;
pub mod retrieve;
pub mod search;
pub mod orchestrate;
pub mod synthesize;
```

Verify each module already exports the function we need. Read each `mod.rs`,
confirm signatures; add `pub use` re-exports only if a deeper path is required.
**Acceptance:** `cargo check` passes, no warnings about unused items.

### Step 2 — Add an `McpGraph` DTO

The Python server returns these top-level keys for `web_build`:
`ok`, `url`, `title`, `stats {total_nodes,total_edges,node_types,edge_types,
total_tokens_stored,raw_page_tokens}`, `confidence {level,score,reason,
signals}`, `extraction_method`.

File: new `src/mcp_dto.rs`

```rust
use serde::Serialize;

#[derive(Serialize)]
pub struct McpBuildResponse {
    pub ok: bool,
    pub url: String,
    pub title: String,
    pub stats: McpStats,
    pub confidence: McpConfidence,
    pub extraction_method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
```

Implement `From<webify::graph::Graph> for McpBuildResponse` so the conversion
lives next to the DTO. **Acceptance:** `cargo doc --no-deps` renders.

### Step 3 — Replace each stub body

Edit [src/main.rs](/home/bruj0/projects/webify-mcp-rust/src/main.rs):

- **`web_build_rust`** (renamed from `web_build`, line 154):
  call `webify::graph::build_graph(&params.url, params.force_refresh).await`,
  map the result to `McpBuildResponse`, serialize. On error, return
  `ok=false, error=…`. Drop the `_params` echo key — it leaked the schema.

- **`web_stats_rust`** (renamed from `web_stats`, line 172):
  load the cache file (see `try_read_cache` in
  [`src/graph/mod.rs`](/home/bruj0/projects/webify-mcp-rust/src/graph/mod.rs#L116)),
  serialize `stats` + `confidence` only. On cache miss return
  `ok=false, error="not built"`.

- **`web_lookup_rust`** (renamed from `web_lookup`, line 108):
  call `webify::retrieve::smart_lookup(&params.url, &params.query,
  params.max_results).await`. Match Python's response keys exactly:
  `status`, `content`, `confidence`, `method`, `tokens_used`,
  `fallback_reason`.

- **`web_find_rust`** (renamed from `web_find`, line 133):
  pipeline — `search::ddg::search(&params.query, params.num_sources)` →
  `orchestrate::run(urls)` → `synthesize::synthesize(fragments, query)`.
  Match Python's response keys: `status`, `content`, `sources[]`,
  `tokens_used`, `search_results[]`.

**Acceptance per tool:** the JSON shape is byte-compatible with the Python
server's output for the same input. Verified by JSON-schema comparison in
Step 5.

### Step 4 — Rename tools and update instructions

In [`#[tool_handler(...)]`](/home/bruj0/projects/webify-mcp-rust/src/main.rs#L181)
update `name = "webify"` to `name = "webify-rust"` and bump `version = "0.2.0"`.
Update the instructions string so rule #1 routes to `web_find_rust` and
`web_lookup_rust`. Update the `POLICY`/`_POLICY` text the same way in
[mcp_server.py](/home/bruj0/projects/webify-mcp/mcp_server.py) so the Python
server's instructions mention `web_find` / `web_lookup` (no suffix) — only the
Rust server's instructions mention the `_rust` suffix.

**Acceptance:** `cargo build --release` succeeds. Both binaries launch via
the existing `~/.cargo/bin/webify-mcp` and `~/.local/venvs/webify-mcp/bin/webify-mcp`.

### Step 5 — Verification harness

Adapt `/tmp/webify_test/bench_py.py` into
`/home/bruj0/projects/webify-mcp-rust/scripts/bench_mcp.py`:

1. Spawn `/home/bruj0/.cargo/bin/webify-mcp` over stdio (same JSON-RPC dance).
2. `initialize` → `tools/list` → assert the four `-rust` names appear and the
   bare names do not.
3. For each of the 10 BENCHMARKS.md pages:
   - Call `web_build_rust` cold → assert `ok=true`, `confidence.score >= 70`
     (or `fallback_needed` for OpenAI), record `total_tokens_stored`,
     `raw_page_tokens`, `build_ms`.
   - Call `web_lookup_rust` warm → assert `status=success`,
     `tokens_used > 0`, record `lookup_ms`, `lookup_tokens`.
   - JSON-schema-compare against `/tmp/webify_test/py_results.json` for the
     same URLs; diff the keys, allow the Rust side to have *fewer* boilerplate
     fields but never different top-level semantics.
4. Write `/tmp/webify_test/rust_mcp_results.json` and print a Markdown summary
   table (avg build ms, p50/p99 lookup ms, reliability, avg token savings).

**Acceptance:** script exits 0; summary table shows `reliability = 9/10`
(matches Python), avg lookup `tokens_used` in the 200-600 range, lookup
p99 under 20 ms (Python measured 13.1 ms p99; Rust should match or beat).

### Step 6 — Update user-facing docs

- [README.md](/home/bruj0/projects/webify-mcp-rust/README.md): replace "Rust
  port in progress" placeholders. Add a one-liner noting both servers can
  coexist and listing the `-rust` suffixed tool names.
- [docs/COMPARISON.md](COMPARISON.md): once Step 5 produces numbers, fill in
  the Rust column with real measurements (currently placeholder values).

---

## 4. Risks and mitigations

| Risk                                                                | Mitigation                                                                  |
|---------------------------------------------------------------------|------------------------------------------------------------------------------|
| `search::ddg::search` panics on rate-limit / network failure        | Wrap in `tokio::task::spawn` + timeout (10s); return `status=fallback_needed` instead of crashing the MCP server. |
| `synthesize` requires a Claude API key not available in CI          | Skip the call in tests; assert `status=success, content=non-empty` only. Document the env var (`ANTHROPIC_API_KEY`) in README. |
| Tool rename breaks existing VS Code user pinned tool calls          | This is a 0.x project; no production users yet. Bump version + add a CHANGELOG entry. |
| JSON shape drift between Rust and Python                             | Pin a shared test fixture (10 pages × 4 tools = 40 expected JSON files) under `tests/fixtures/expected/`. Both backends must produce these exactly. |
| `web_find_rust` cold path >30s due to many parallel fetches         | Cap `num_sources` default at 5; document the trade-off; surface `tokens_used` in the response so users see the cost. |

---

## 5. Out of scope (explicit non-goals)

- No changes to the Python server's behavior — only its embedded instruction text.
- No new module splits inside `webify-mcp-rust` — work stays in `main.rs` +
  new `mcp_dto.rs`. Refactoring belongs in a follow-up plan.
- No CI pipeline changes — verification harness is a local script. Adding
  GitHub Actions is a separate task.
- No removal of the `webify` Python MCP wrapper from VS Code. Both run in
  parallel; the user picks per-call.

---

## 6. Effort estimate (rough — for ordering, not commitment)

| Step                                       | Effort    | Order |
|--------------------------------------------|-----------|-------|
| Step 1 — re-exports                         | S (30 m)  | 1     |
| Step 2 — DTO + From impl                    | S (30 m)  | 2     |
| Step 3a — wire `web_build_rust` + `web_stats_rust` | M (2 h) | 3     |
| Step 3b — wire `web_lookup_rust`            | M (2 h)   | 4     |
| Step 3c — wire `web_find_rust`              | L (4 h)   | 5     |
| Step 4 — rename + instructions              | S (30 m)  | 6     |
| Step 5 — bench harness + JSON diff          | M (2 h)   | 7     |
| Step 6 — docs                               | S (30 m)  | 8     |

Steps 3a → 3b → 3c are sequential because each depends on the previous tool
producing real graphs that the next tool consumes. Everything else can
interleave.

---

## 7. Definition of done

- [ ] All four `web_*_rust` tools return non-stub responses for the 10 BENCHMARKS
      pages (OpenAI may be `fallback_needed` — that's parity, not regression).
- [ ] `tools/list` on the Rust server shows only `web_*_rust` names.
- [ ] `bench_mcp.py` exits 0; its summary table shows reliability ≥ 9/10 and
      token savings ≥ 80% per page.
- [ ] `docs/COMPARISON.md` updated with real Rust column.
- [ ] `cargo build --release` and `cargo test` pass with zero warnings.