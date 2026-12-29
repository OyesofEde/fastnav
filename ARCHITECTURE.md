# FastNav — Architecture

A local, zero-dependency Rust tool that makes browser/PC navigation faster
for an
AI agent the way Skyvern-style systems do (originally stdlib-only Python,
rewritten in Rust with identical output): **don't send the model a screenshot
or the full DOM — send it a tiny, indexed list of the things it can act on,
then batch its actions into one validated plan.**

No live browser, no signing, no payment, no installs. This layer sits *before*
whatever actually drives a browser; it only reads HTML text and produces data.

## The speed idea in one flow

```
full HTML / DOM dump  (100s of KB, mostly layout, scripts, styles)
        |
        v
  [1] parse + filter          html.parser, keep only interactive/heading nodes
        |
        v
  compact snapshot            @e1 [a] "Home" href=/   @e2 [button] "Search" ...
        |                     (a few KB — measured in BENCHMARK.txt)
        v
  AI picks refs (@e7, @e12)   instead of reasoning over pixels / raw DOM
        |
        v
  [2] action-plan batching    many intents -> ONE validated plan JSON
        |                     (one round-trip instead of one per action)
        v
  [3] safety gate             payment / signing / credential steps refused
        |
        v
  executor (NOT in this tool) a real browser driver, added later, runs the plan
```

Three independent speed wins, each measurable on its own:

1. **Smaller context** — snapshot bytes vs raw HTML bytes (compression %).
   Fewer tokens per step = faster model turns and lower cost.
2. **Fewer round-trips** — a batched plan replaces N observe-act cycles with
   one plan + one execution + one re-snapshot.
3. **Selector cache** — a ref seen before resolves to a known selector
   instantly, and a changed signature invalidates the stale entry instead of
   silently clicking the wrong thing.
4. **Wait-for-stable** — wait only until the page stops mutating for a quiet
   window, instead of fixed sleeps that are always too long or too short.

## Components

| Component | Responsibility | Key API |
|---|---|---|
| Parser | HTML → filtered, deduped, indexed elements | `parse_html(html) -> Snapshot` |
| Snapshot | Render compact text / JSON, size & token stats | `Snapshot::render()`, `.stats()`, `.to_json()` |
| Selector cache | Persist ref/signature → selector in JSON; reuse or invalidate | `SelectorCache::remember/lookup_ref/invalidate/resolve` |
| Plan builder | Intents (click/fill/wait/extract by ref or text) → validated batched plan | `build_plan(intents, snapshot)` |
| Safety gate | Refuse payment/signing/credential/seed/private-key steps | `check_safety(...)` returns `Error::Safety` |
| Wait logic | Pure function: stable yet? how long more to wait? | `wait_for_stable(timestamps, now, ...)` |
| Benchmark | Parse time + sizes over local HTML files | `benchmark_file(path)`, CLI `benchmark` |
| CLI | `snapshot`, `stats`, `plan`, `benchmark` subcommands | `fastnav ...` (cargo build --release) |

## Boundaries

- **In scope:** reading HTML text from local files / strings; producing
  snapshots, stats, cache files, and plan JSON; pure timing logic.
- **Out of scope (deliberately):** launching or driving a browser, network
  fetching, clicking, typing, screenshots, cookies/sessions, credentials.
  An executor can consume the plan JSON later; this tool never touches a
  live page, so it cannot leak a session or submit anything.
- **Dependencies:** none. HTML parsing, JSON, SHA-256 and the mini regex
  engine are implemented in `src/lib.rs` (Rust standard library only).
  Nothing to install, nothing to supply-chain-audit.

## Trust boundaries

```
UNTRUSTED                          TRUSTED (this tool)            HUMAN-GATED
page HTML (any site)  --------->   parser treats it as data,      payment /
intents (model output) ------->    never executes it;             signing /
                                   plan builder validates         credential
                                   every step; safety gate        actions:
                                   refuses dangerous steps        never in a
                                                                  plan at all
```

- Page HTML is **data, never code**: `html.parser` does not run scripts,
  fetch subresources, or follow links.
- Model intents are **untrusted input**: unknown actions, missing fields,
  ambiguous text matches, and unknown refs are validation errors, not
  best-effort guesses.
- The cache file is local JSON written atomically (temp file + rename);
  a corrupt cache loads as empty rather than crashing or being trusted.

## Data flow

1. `parse_html` streams tags through `html.parser`, keeps
   `a, button, input, select, textarea, form, h1–h6`, drops hidden nodes
   (`hidden`, `type=hidden`, `display:none`, `visibility:hidden`,
   `aria-hidden=true`), truncates text to 80 chars, keeps only
   `href/type/name/placeholder/aria-label/id` attributes, dedupes identical
   elements, and assigns stable refs `@e1, @e2, …` in document order.
2. Each element gets a **selector** (`#id`, `tag[name="…"]`, `a[href="…"]`,
   or `tag:nth-of-type(n)`) and a **signature** (SHA-256 of
   tag + text + filtered attrs, truncated) that survives ref renumbering.
3. `SelectorCache.remember(snapshot)` stores signature → selector/ref/text.
   On a later snapshot, `resolve()` reports hits (same signature, reuse the
   selector) vs misses (new/changed — re-resolve, don't trust the old ref).
4. `build_plan` resolves each intent's ref or text against the snapshot,
   runs the safety gate, groups consecutive non-mutating steps
   (extract/wait) into one batch, and emits plan JSON with a summary of
   round-trips saved vs one-action-at-a-time.
5. `wait_for_stable(mutation_timestamps, now)` is a pure function an
   executor can poll: stable once no mutation has occurred for `quiet_ms`,
   with a hard `timeout_ms` so it can never wait forever.

## Safety gates

A plan step is **refused** (whole plan fails, nothing partial is emitted) if:

- the action is not in the allowlist `click / fill / wait / extract`;
- its target text, field name, or label matches payment language
  (pay, checkout, purchase, buy now, transfer, card number, CVV, …);
- it involves signing (sign transaction/message, signature, approve
  transaction, …) — note "Sign in" navigation is *not* blocked;
- it touches credentials/secrets (password fields — including
  `type=password` — seed phrase, mnemonic, private/secret key, OTP/2FA,
  verification code, …).

Rationale: those actions belong to Piffer's own hands. The tool makes
ordinary navigation fast; it structurally cannot produce a plan that pays,
signs, or types a secret, even if the model asks.

## Failure modes

| Failure | Behaviour |
|---|---|
| Malformed HTML | `html.parser` is lenient; unclosed tags still yield their elements; never raises on page content |
| Duplicate elements (nav + footer links) | Deduped by tag+text+key attrs; count reported in stats |
| Ambiguous text intent ("Settings" ×3) | `ValueError` listing the matching refs — model must pick a ref |
| Unknown ref / missing value / bad wait | `ValueError`, no plan emitted |
| Dangerous step anywhere in intents | `SafetyError`, no plan emitted (fail-closed, all-or-nothing) |
| Corrupt/missing cache file | Loads as empty cache; rewritten on next `remember` |
| Page never stabilises | `wait_for_stable` returns `timed_out=True` after `timeout_ms` |
| Huge page | Streaming parse, text truncated, attrs filtered — snapshot stays small; parse time measured in benchmark |

## Blast radius

- Reads: local files/strings the caller passes in. Writes: only the cache
  JSON path the caller names, and stdout. No network, no subprocess, no
  browser, no environment/credential access.
- Worst case from a bug: a wrong snapshot or a refused plan — visible,
  local, and reversible. It cannot submit, pay, sign, or exfiltrate.
- The one future risk is the *executor* that consumes plans; the safety
  gate here is defence-in-depth, and any executor must re-check before
  acting on a live page (refs can go stale between snapshot and click —
  that is exactly what signature invalidation is for).

## What this does not claim

Benchmarks here measure **local parsing and snapshot size on local sample
HTML**. They do not measure live-browser speed, network time, or model
latency. The claim is narrower and provable: the model-facing payload
shrinks by the measured %, and N actions become 1 validated plan.
