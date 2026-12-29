# FastNav — faster browser/PC navigation for AI agents

Skyvern-style idea, built locally: instead of feeding the AI a screenshot or
the full page DOM every step, feed it a **tiny indexed list of actionable
elements** (`@e1`, `@e2`, …), then **batch its actions into one validated
plan**. Smaller context + fewer round-trips = faster navigation.

- **Stdlib-only Python 3** — nothing to install.
- **Local only** — reads HTML files/strings. No live browser, no network,
  no clicking, no signing, no payment. A browser executor can consume the
  plan JSON later; this tool is the fast "eyes + planner" layer.
- Design: [ARCHITECTURE.md](ARCHITECTURE.md) · Measured numbers:
  [BENCHMARK.txt](BENCHMARK.txt)

## Quick start

```bash
cd ~/workspace/proactivity/browser-speed-tool-dec29

# 1. See the compact snapshot the AI would read (instead of 131 KB of HTML)
python3 fastnav.py snapshot samples/shop.html --limit 15

# 2. Size / token stats: raw HTML vs snapshot
python3 fastnav.py stats samples/shop.html

# 3. Benchmark parse time + compression on all sample pages
python3 fastnav.py benchmark samples/dashboard.html samples/shop.html samples/docs.html

# 4. Run the tests
python3 -m unittest test_fastnav -v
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
python3 fastnav.py plan samples/shop.html /tmp/intents.json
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
python3 fastnav.py snapshot samples/dashboard.html --cache /tmp/cache.json --limit 5
python3 fastnav.py snapshot samples/dashboard.html --cache /tmp/cache.json --limit 5
# second run reports cache hits on stderr
```

## Use as a library

```python
from fastnav import parse_html, build_plan, SelectorCache, wait_for_stable

snap = parse_html(open("page.html", "rb").read(), max_elements=80)
print(snap.render())          # compact text for the model
print(snap.stats())           # raw vs snapshot bytes, compression %, tokens~

plan = build_plan([
    {"action": "fill", "ref": "@e13", "value": "headphones"},
    {"action": "click", "text": "Go"},
    {"action": "wait", "stable_ms": 300},
], snap)

cache = SelectorCache("cache.json")
print(cache.resolve(snap))    # hits = reuse selector, misses = changed/new
cache.remember(snap)

# wait-for-stable: pure function an executor polls with mutation timestamps
wait_for_stable([0, 120, 240], now=400, quiet_ms=300)
# -> {"stable": False, "wait_ms": 140, "timed_out": False}
```

## Files

| File | What |
|---|---|
| `fastnav.py` | The tool: parser, snapshot, cache, plan builder, safety gate, wait logic, benchmark, CLI |
| `test_fastnav.py` | 27 unit tests (`python3 -m unittest test_fastnav -v`) |
| `ARCHITECTURE.md` | Components, trust boundaries, data flow, failure modes, blast radius |
| `BENCHMARK.txt` | Real measured numbers on the sample pages |
| `samples/` | Three realistic large local pages: dashboard, shop, docs |

## Honest limits

- Benchmarks measure **local parsing + snapshot size** on local sample HTML.
  No live-browser speed is claimed — that needs a real executor wired to a
  browser, which is the next step if you want it.
- Selectors are best-effort (`#id`, `tag[name=…]`, `a[href=…]`,
  `tag:nth-of-type(n)`); a live executor should verify by signature before
  acting, since pages change between snapshot and click.
- Very dense pages still produce many elements — use `--limit` /
  `max_elements` to cap the snapshot the model sees.

## v2 (2026-12-29, inspo: Skyvern/Stagehand/browser-use/Playwright MCP)
`render_compact`, `find_elements/render_find` (matches only),
`diff_snapshots/render_diff` (* = new), `observe()` ranked candidates,
`ActionCache` record/replay/self-heal. See INSPO-V2.md, BENCHMARK-V2.txt.
Tests: `python3 -m unittest test_fastnav test_fastnav_v2` (36).
