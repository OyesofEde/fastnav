# FastNav — faster browser/PC navigation for AI agents

Skyvern-style idea, built locally: instead of feeding the AI a screenshot or
the full page DOM every step, feed it a **tiny indexed list of actionable
elements** (`@e1`, `@e2`, …), then **batch its actions into one validated
plan**. Smaller context + fewer round-trips = faster navigation.

- **Rust, zero dependencies** — HTML parsing, JSON, SHA-256 and the small
  regex engine behind `find_elements` are implemented in `src/lib.rs`.
  Nothing to install beyond a Rust toolchain; one static binary out
  (~570 KB stripped).
- **Local only** — reads HTML files/strings. No live browser, no network,
  no clicking, no signing, no payment. A browser executor can consume the
  plan JSON later; this tool is the fast "eyes + planner" layer.
- Design: [ARCHITECTURE.md](ARCHITECTURE.md) · Measured numbers:
  [BENCHMARK-RUST.txt](BENCHMARK-RUST.txt) (Rust vs the original Python)

Originally written in stdlib-only Python; rewritten in Rust with identical
features, output formats and element signatures — snapshot/JSON/stats/plan
output is byte-identical to the Python version on the sample pages, and
parse is **6–8× faster** (see benchmark file).

## Quick start

```bash
cargo build --release

# 1. See the compact snapshot the AI would read (instead of 131 KB of HTML)
./target/release/fastnav snapshot samples/shop.html --limit 15

# 2. Size / token stats: raw HTML vs snapshot
./target/release/fastnav stats samples/shop.html

# 3. Benchmark parse time + compression on all sample pages
./target/release/fastnav benchmark samples/dashboard.html samples/shop.html samples/docs.html

# 4. Run the tests (36)
cargo test --release
```

Snapshot output looks like:

```
# MegaStore - Electronics
@e1 [a] "Home" href="/"
@e11 [a] "Cart (2)" href="/cart"
@e13 [input] "Search 40,000 products" type="text" name="q"
@e14 [input] "Go" type="submit"
@e15 [h1] "Electronics deals"
```

Only interactive elements + headings survive. Hidden elements, scripts,
styles, layout markup, and duplicates are dropped; text is truncated;
attributes are filtered to `href/type/name/placeholder/aria-label/id`.

## Batched action plans

Give it intents (by `@ref` or by visible text); get back one validated plan
JSON an executor could run in a single round-trip:

```bash
cat > /tmp/intents.json <<'EOF'
[
  {"action": "fill",    "text": "Search 40,000 products", "value": "headphones"},
  {"action": "click",   "text": "Go"},
  {"action": "wait",    "stable_ms": 300},
  {"action": "extract", "text": "Electronics deals"}
]
EOF
./target/release/fastnav plan samples/shop.html /tmp/intents.json
```

Each step carries its ref, selector, and signature; consecutive
wait/extract steps share a batch; the summary reports round-trips saved
vs one-action-at-a-time (4 actions → 1 plan = 3 round-trips saved).

**Safety gate:** any step touching payment (pay/checkout/buy now/transfer/
card…), signing (sign transaction/signature/approve transaction), or
credentials/secrets (password fields, seed phrase, mnemonic, private key,
OTP…) refuses the *whole* plan. Those actions stay in human hands.
Ordinary navigation like "Sign in" is allowed.

## Selector cache

Remember elements across snapshots so known selectors are reused and
changed elements are detected (signature mismatch = miss, never blindly
trust a stale ref):

```bash
./target/release/fastnav snapshot samples/dashboard.html --cache /tmp/cache.json --limit 5
./target/release/fastnav snapshot samples/dashboard.html --cache /tmp/cache.json --limit 5
# second run reports cache hits on stderr
```

## Use as a library

```rust
use fastnav::{parse_html, build_plan, parse_json, SelectorCache, wait_for_stable};
use std::path::PathBuf;

let snap = parse_html(&html, Some(80));
println!("{}", snap.render());        // compact text for the model
println!("{:?}", snap.stats());       // raw vs snapshot bytes, compression %, tokens~

let intents = parse_json(r#"[
    {"action": "fill", "ref": "@e13", "value": "headphones"},
    {"action": "click", "text": "Go"},
    {"action": "wait", "stable_ms": 300}
]"#).unwrap();
let plan = build_plan(&intents, Some(&snap)).unwrap();

let mut cache = SelectorCache::new(Some(PathBuf::from("cache.json")));
println!("{:?}", cache.resolve(&snap)); // hits = reuse selector, misses = changed/new
cache.remember(&snap, true);

// wait-for-stable: pure function an executor polls with mutation timestamps
let r = wait_for_stable(&[0.0, 120.0, 240.0], 400.0, 300.0, 10000.0).unwrap();
// -> stable=false, wait_ms=140, timed_out=false
```

## Files

| File | What |
|---|---|
| `src/lib.rs` | The tool: parser, snapshot, caches, plan builder, safety gate, wait logic, benchmark, CLI, JSON/SHA-256/mini-regex |
| `src/main.rs` | Binary entry point |
| `tests/fastnav.rs` | 36 tests, ported 1:1 from the Python suite (`cargo test`) |
| `examples/bench_v2.rs` | v2 benchmark: compact/diff/find sizes, observe/cache timing |
| `ARCHITECTURE.md` | Components, trust boundaries, data flow, failure modes, blast radius |
| `BENCHMARK-RUST.txt` | Rust vs Python, measured on the sample pages |
| `BENCHMARK.txt`, `BENCHMARK-V2.txt` | Original Python measurements |
| `samples/` | Three realistic large local pages: dashboard, shop, docs |

## Honest limits

- Benchmarks measure **local parsing + snapshot size** on local sample HTML.
  No live-browser speed is claimed — that needs a real executor wired to a
  browser, which is the next step.
- Selectors are best-effort (`#id`, `tag[name=…]`, `a[href=…]`,
  `tag:nth-of-type(n)`); a live executor should verify by signature before
  acting, since pages change between snapshot and click.
- Very dense pages still produce many elements — use `--limit` /
  `max_elements` to cap the snapshot the model sees.
- The mini regex engine covers literals, `. ^ $ [class] \d\w\s`, groups,
  alternation and `* + ? {m,n}` with m,n ≤ 1 expansions; exotic patterns
  return an error instead of guessing.

## v2 (2026-12-29, inspo: Skyvern/Stagehand/browser-use/Playwright MCP)
`render_compact`, `find_elements`/`render_find` (matches only),
`diff_snapshots`/`render_diff` (* = new), `observe()` ranked candidates,
`ActionCache` record/replay/self-heal. See INSPO-V2.md, BENCHMARK-V2.txt.
Tests: `cargo test --release` (36).
