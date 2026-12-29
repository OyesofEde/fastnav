# FastNav

Built for **Muse**.

Faster browser/PC navigation for AI agents. Instead of feeding the AI a screenshot or the full page DOM every step, FastNav feeds it a tiny indexed list of actionable elements (`@e1`, `@e2`, …), then batches its actions into one validated plan. Smaller context + fewer round-trips = faster navigation.

Rust, zero dependencies. Local only: reads HTML files/strings, no live browser, no network, no clicking, no signing, no payment. A browser executor can consume the plan JSON; FastNav is the fast "eyes + planner" layer.

## How it works

- **Snapshot:** HTML → compact indexed list. Only interactive elements + headings survive. Hidden elements, scripts, styles, layout markup and duplicates are dropped; text is truncated; attributes are filtered to `href/type/name/placeholder/aria-label/id`.
- **Compact / find / diff:** `render_compact` for a leaner snapshot, `find_elements`/`render_find` for matches only, `diff_snapshots`/`render_diff` for only what changed (`*` = new), `observe()` for ranked candidates without executing.
- **Batched plans:** intents (by `@ref` or visible text) → one validated plan JSON. Each step carries its ref, selector and signature; the summary reports round-trips saved (4 actions → 1 plan = 3 saved).
- **Safety gate:** any step touching payment, signing, or credentials/secrets (password fields, seed phrase, mnemonic, private key, OTP) refuses the whole plan. Ordinary navigation like "Sign in" is allowed.
- **Selector cache / ActionCache:** reuse known selectors, detect changed elements by signature mismatch, record a plan once and replay it with zero model calls; signature drift invalidates the cache.
- **Wait-for-stable:** poll mutation timestamps instead of fixed sleeps.

Design: [ARCHITECTURE.md](ARCHITECTURE.md) · Measured numbers: [BENCHMARK-RUST.txt](BENCHMARK-RUST.txt)

## Run

```bash
cargo build --release

# Compact snapshot the AI would read (instead of 131 KB of HTML)
./target/release/fastnav snapshot samples/shop.html --limit 15

# Size / token stats: raw HTML vs snapshot
./target/release/fastnav stats samples/shop.html

# Benchmark parse time + compression on all sample pages
./target/release/fastnav benchmark samples/dashboard.html samples/shop.html samples/docs.html

# Tests (36)
cargo test --release
```

Snapshot output:

```
# MegaStore - Electronics
@e1 [a] "Home" href="/"
@e11 [a] "Cart (2)" href="/cart"
@e13 [input] "Search 40,000 products" type="text" name="q"
@e14 [input] "Go" type="submit"
@e15 [h1] "Electronics deals"
```

Batched plan:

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

Selector cache:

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

let r = wait_for_stable(&[0.0, 120.0, 240.0], 400.0, 300.0, 10000.0).unwrap();
// -> stable=false, wait_ms=140, timed_out=false
```

## Files

| File | What |
|---|---|
| `src/lib.rs` | Parser, snapshot, caches, plan builder, safety gate, wait logic, benchmark, CLI, JSON/SHA-256/mini-regex |
| `src/main.rs` | Binary entry point |
| `tests/fastnav.rs` | 36 tests (`cargo test`) |
| `examples/bench_v2.rs` | Compact/diff/find sizes, observe/cache timing |
| `ARCHITECTURE.md` | Components, trust boundaries, data flow, failure modes |
| `BENCHMARK-RUST.txt` | Measured numbers on the sample pages |
| `samples/` | Three large local pages: dashboard, shop, docs |

## Limits

- Benchmarks measure local parsing + snapshot size on local sample HTML. No live-browser speed is claimed; that needs a real executor wired to a browser.
- Selectors are best-effort (`#id`, `tag[name=…]`, `a[href=…]`, `tag:nth-of-type(n)`); a live executor should verify by signature before acting.
- Very dense pages still produce many elements — use `--limit` / `max_elements` to cap the snapshot.
- The mini regex engine covers literals, `. ^ $ [class] \d\w\s`, groups, alternation and `* + ? {m,n}` with m,n ≤ 1 expansions; exotic patterns return an error instead of guessing.

## Tags

`ai` · `muse` · `skills` · `browser-agent` · `rust`
