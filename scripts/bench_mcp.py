#!/usr/bin/env python3
"""Drive the Rust webify-mcp server over stdio with JSON-RPC for benchmarking.

Sends `initialize` → `tools/list` → for each page `tools/call` for
web_build_rust and web_lookup_rust, records timing and JSON shape,
emits a Markdown summary table and writes raw results to JSON.

Usage:
    python scripts/bench_mcp.py [BIN] [CACHE_DIR]

Defaults:
    BIN        = /home/bruj0/.cargo/bin/webify-mcp
    CACHE_DIR  = /tmp/webify_test/rust_mcp_cache
"""

import json
import os
import statistics
import subprocess
import sys
import time
from pathlib import Path

DEFAULT_BIN = "/home/bruj0/.cargo/bin/webify-mcp"
DEFAULT_CACHE = "/tmp/webify_test/rust_mcp_cache"

PAGES = [
    ("https://docs.python.org/3/library/json.html", "json.dumps indent parameter"),
    ("https://docs.python.org/3/library/asyncio.html", "gather multiple coroutines"),
    ("https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Promise", "async await syntax"),
    ("https://react.dev/reference/react/useState", "update state based on previous"),
    ("https://docs.github.com/en/rest/repos/repos", "list repositories for user"),
    ("https://platform.openai.com/docs/api-reference/introduction", "runtime configuration"),
    ("https://tokio.rs/tokio/tutorial", "spawn tasks"),
    ("https://nextjs.org/docs/app/building-your-application/routing", "route groups"),
    ("https://tailwindcss.com/docs/flex-basis", "flex basis"),
    ("https://kubernetes.io/docs/concepts/workloads/pods/", "restart policy"),
]


def send(proc, msg):
    body = json.dumps(msg).encode()
    proc.stdin.write(b"Content-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body)
    proc.stdin.flush()


def recv(proc, timeout_s=120):
    """Read one Content-Length framed response. Returns dict or None."""
    deadline = time.time() + timeout_s
    header = b""
    while b"\r\n\r\n" not in header:
        if time.time() > deadline:
            raise TimeoutError("header timeout")
        chunk = proc.stdout.read(1)
        if not chunk:
            return None
        header += chunk
    n = int(header.split(b":", 1)[1].strip())
    body = b""
    while len(body) < n:
        if time.time() > deadline:
            raise TimeoutError("body timeout")
        body += proc.stdout.read(n - len(body))
    return json.loads(body)


def rpc(proc, method, params, msg_id):
    send(proc, {"jsonrpc": "2.0", "id": msg_id, "method": method, "params": params})
    return recv(proc)


def main():
    bin_path = sys.argv[1] if len(sys.argv) > 1 else DEFAULT_BIN
    cache_dir = sys.argv[2] if len(sys.argv) > 2 else DEFAULT_CACHE
    Path(cache_dir).mkdir(parents=True, exist_ok=True)

    env = {**os.environ, "WEBIFY_CACHE_DIR": cache_dir, "PATH": "/usr/bin:/bin"}
    proc = subprocess.Popen(
        [bin_path],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        env=env,
        bufsize=0,
    )

    # Initialize.
    init = rpc(
        proc,
        "initialize",
        {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0.1"}},
        1,
    )
    print(f"[init] server={init['result']['serverInfo']}")

    # List tools — must show _rust suffixed names.
    tools_resp = rpc(proc, "tools/list", {}, 2)
    names = sorted(t["name"] for t in tools_resp["result"]["tools"])
    print(f"[tools] {names}")
    expected = {"web_lookup_rust", "web_find_rust", "web_build_rust", "web_stats_rust"}
    assert expected.issubset(set(names)), f"missing tools: {expected - set(names)}"
    bare = {"web_lookup", "web_find", "web_build", "web_stats"} & set(names)
    assert not bare, f"bare tool names leaked: {bare}"
    print("[tools] all 4 _rust names present, no bare names")

    results = []
    msg_id = 10
    for url, query in PAGES:
        # Build (cold).
        t0 = time.time()
        r = rpc(proc, "tools/call", {"name": "web_build_rust", "arguments": {"url": url}}, msg_id)
        msg_id += 1
        build_dt = (time.time() - t0) * 1000
        build_data = json.loads(r["result"]["content"][0]["text"])

        # Lookup (warm).
        t0 = time.time()
        r = rpc(proc, "tools/call", {"name": "web_lookup_rust", "arguments": {"url": url, "query": query}}, msg_id)
        msg_id += 1
        lookup_dt = (time.time() - t0) * 1000
        lookup_data = json.loads(r["result"]["content"][0]["text"])

        results.append(
            {
                "url": url,
                "build_ok": build_data.get("ok"),
                "build_confidence": (build_data.get("confidence") or {}).get("score"),
                "build_tokens_stored": (build_data.get("stats") or {}).get("total_tokens_stored"),
                "build_raw_tokens": (build_data.get("stats") or {}).get("raw_page_tokens"),
                "build_method": build_data.get("extraction_method"),
                "build_ms": round(build_dt, 1),
                "lookup_status": lookup_data.get("status"),
                "lookup_tokens": lookup_data.get("tokens_used"),
                "lookup_ms": round(lookup_dt, 1),
                "lookup_content_len": len(lookup_data.get("content", "")),
            }
        )
        print(
            f"[{url[:55]:55s}] build={build_dt:7.0f}ms lookup={lookup_dt:6.1f}ms "
            f"tokens={lookup_data.get('tokens_used')}",
            flush=True,
        )

    proc.stdin.close()
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()

    # Write JSON.
    out_json = Path("/tmp/webify_test/rust_mcp_results.json")
    out_json.write_text(json.dumps(results, indent=2))

    # Summary.
    successes = sum(1 for r in results if r["build_ok"])
    lookups_ok = sum(1 for r in results if r["lookup_status"] == "success")
    lookup_ms = [r["lookup_ms"] for r in results if r["lookup_status"] == "success"]
    lookup_tokens = [r["lookup_tokens"] for r in results if r["lookup_status"] == "success"]
    build_ms = [r["build_ms"] for r in results if r["build_ms"] > 0]

    print("\n## Summary\n")
    print(f"- Reliability (build): {successes}/{len(results)} = {100 * successes / len(results):.0f}%")
    print(f"- Reliability (lookup success): {lookups_ok}/{len(results)}")
    if lookup_ms:
        print(f"- Lookup latency: avg={statistics.mean(lookup_ms):.1f}ms p50={statistics.median(lookup_ms):.1f}ms "
              f"p99={sorted(lookup_ms)[-1]:.1f}ms")
    if lookup_tokens:
        print(f"- Lookup tokens: avg={statistics.mean(lookup_tokens):.0f} "
              f"min={min(lookup_tokens)} max={max(lookup_tokens)}")
    if build_ms:
        print(f"- Build latency: avg={statistics.mean(build_ms):.0f}ms "
              f"min={min(build_ms):.0f}ms max={max(build_ms):.0f}ms")
    print(f"- Results: {out_json}")


if __name__ == "__main__":
    main()