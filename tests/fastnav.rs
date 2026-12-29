//! Tests for FastNav (Rust) — port of test_fastnav.py + test_fastnav_v2.py.
//! Run: cargo test

use fastnav::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn page() -> String {
    let filler = "lorem ipsum dolor sit amet ".repeat(200);
    format!(
        r#"
<html><head><title>Demo Shop</title><style>.x{{color:red}}</style>
<script>var secret = 1;</script></head>
<body>
<nav><a href="/">Home</a><a href="/cart">Cart</a><a href="/">Home</a></nav>
<h1>Welcome to the demo shop with a very long heading that keeps going and going past eighty characters for sure</h1>
<form action="/search" method="get">
  <input type="text" name="q" placeholder="Search products">
  <input type="hidden" name="csrf" value="abc">
  <input type="submit" value="Search">
</form>
<button id="menu-btn" aria-label="Open menu"></button>
<button style="display:none">Invisible</button>
<a href="/hidden" aria-hidden="true">Ghost</a>
<select name="sort"><option>Price</option><option>Name</option></select>
<textarea name="notes" placeholder="Add a note"></textarea>
<a href="/checkout">Checkout</a>
<input type="password" name="pw" placeholder="Password">
<div class="filler">{filler}</div>
</body></html>
"#
    )
}

const HTML1: &str = "<html><head><title>Shop</title></head><body>\n\
<h1>Deals</h1><a href='/home'>Home</a><a href='/cart'>Cart</a>\n\
<input name='q' placeholder='Search products'><button>Go</button>\n\
<button>Checkout</button></body></html>";

fn html2() -> String {
    HTML1
        .replace("Cart", "Basket")
        .replace("</body>", "<a href='/sale'>Sale</a></body>")
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fastnav-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn labels(snap: &Snapshot) -> Vec<String> {
    snap.elements
        .iter()
        .map(|el| el.label().to_string())
        .collect()
}

fn intents(json: &str) -> Json {
    parse_json(json).unwrap()
}

// --- parse (11) ------------------------------------------------------------

#[test]
fn title_and_refs_sequential() {
    let snap = parse_html(&page(), None);
    assert_eq!(snap.title, "Demo Shop");
    let refs: Vec<String> = snap.elements.iter().map(|el| el.ref_.clone()).collect();
    let expected: Vec<String> = (0..refs.len()).map(|i| format!("@e{}", i + 1)).collect();
    assert_eq!(refs, expected);
}

#[test]
fn keeps_interactive_and_headings_only() {
    let snap = parse_html(&page(), None);
    for el in &snap.elements {
        assert!(
            ["a", "button", "input", "select", "textarea", "form", "h1"].contains(&el.tag.as_str()),
            "unexpected tag {}",
            el.tag
        );
    }
    let labels = labels(&snap);
    assert!(labels.contains(&"Home".to_string()));
    assert!(labels.contains(&"Search products".to_string())); // placeholder label
    assert!(labels.contains(&"Open menu".to_string())); // aria-label label
    assert!(labels.contains(&"Search".to_string())); // submit value label
}

#[test]
fn hidden_skipped() {
    let snap = parse_html(&page(), None);
    let labels = labels(&snap);
    assert!(!labels.contains(&"Invisible".to_string()));
    assert!(!labels.contains(&"Ghost".to_string()));
    assert!(snap.hidden_skipped >= 3); // + hidden input
}

#[test]
fn deduplication() {
    let snap = parse_html(&page(), None);
    assert_eq!(
        snap.elements
            .iter()
            .filter(|el| el.label() == "Home")
            .count(),
        1
    );
    assert_eq!(snap.duplicates_removed, 1);
}

#[test]
fn text_truncated() {
    let snap = parse_html(&page(), None);
    let h1 = snap.elements.iter().find(|el| el.tag == "h1").unwrap();
    assert!(h1.text.chars().count() <= 80);
    assert!(h1.text.ends_with('…'));
}

#[test]
fn attrs_filtered() {
    let snap = parse_html(&page(), None);
    for el in &snap.elements {
        for (k, _) in &el.attrs {
            assert!(
                ["href", "type", "name", "placeholder", "aria-label", "id"].contains(&k.as_str()),
                "unexpected attr {k}"
            );
        }
    }
}

#[test]
fn selectors_and_signatures() {
    let snap = parse_html(&page(), None);
    let menu = snap
        .elements
        .iter()
        .find(|el| el.label() == "Open menu")
        .unwrap();
    assert_eq!(menu.selector, "#menu-btn");
    let search = snap
        .elements
        .iter()
        .find(|el| el.attr("name") == Some("q"))
        .unwrap();
    assert_eq!(search.selector, "input[name=\"q\"]");
    let sigs: Vec<&str> = snap
        .elements
        .iter()
        .map(|el| el.signature.as_str())
        .collect();
    let mut unique = sigs.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(sigs.len(), unique.len());
    // signature stable across re-parse (refs may renumber, sig must not)
    let again = parse_html(&page(), None);
    assert_eq!(
        again
            .elements
            .iter()
            .map(|el| el.signature.as_str())
            .collect::<Vec<_>>(),
        sigs
    );
}

#[test]
fn stats_compression() {
    let snap = parse_html(&page(), None);
    let st = snap.stats();
    assert!(st.raw_bytes > st.snapshot_bytes);
    assert!(st.compression_pct > 50.0);
    assert!(st.est_tokens_snapshot < st.est_tokens_raw);
    assert_eq!(st.elements, snap.elements.len());
}

#[test]
fn render_compact_and_bytes_input() {
    let rendered = parse_html_bytes(page().as_bytes(), None).render();
    assert!(
        rendered.contains("@e1 [a] \"Home\" href=\"/\""),
        "{rendered}"
    );
    assert!(!rendered.contains("lorem"));
    assert!(!rendered.contains("secret"));
}

#[test]
fn max_elements_cap() {
    let snap = parse_html(&page(), Some(3));
    assert_eq!(snap.elements.len(), 3);
    assert_eq!(snap.elements.last().unwrap().ref_, "@e3");
    assert!(snap.stats().raw_bytes > snap.stats().snapshot_bytes);
}

#[test]
fn malformed_html_still_parses() {
    let snap = parse_html("<a href='/x'>Unclosed <button>Go", None);
    assert_eq!(labels(&snap), vec!["Unclosed Go", "Go"]);
}

// --- cache (2) -------------------------------------------------------------

#[test]
fn cache_remember_lookup_resolve_invalidate_persist() {
    let dir = temp_dir("cache");
    let path = dir.join("cache.json");
    let mut cache = SelectorCache::new(Some(path.clone()));
    let snap = parse_html(&page(), None);
    cache.remember(&snap, true);
    assert!(path.exists());

    let mut reloaded = SelectorCache::new(Some(path));
    let hit = reloaded.lookup_ref("@e1").unwrap();
    assert_eq!(
        hit.get("selector").and_then(|v| v.as_str()),
        Some("a[href=\"/\"]")
    );
    assert_eq!(reloaded.resolve(&snap).hit_rate_pct, 100.0);

    // changed page: new element is a miss, old ones still hit
    let snap2 = parse_html(&page().replace("Cart", "Basket"), None);
    assert_eq!(reloaded.resolve(&snap2).misses.len(), 1);

    assert!(reloaded.invalidate(Some("@e1"), None, true));
    assert!(reloaded.lookup_ref("@e1").is_none());
    assert!(!reloaded.invalidate(Some("@e999"), None, true));
}

#[test]
fn corrupt_cache_loads_empty() {
    let dir = temp_dir("corrupt");
    let path = dir.join("cache.json");
    fs::write(&path, "{not json").unwrap();
    assert!(SelectorCache::new(Some(path)).entries.is_empty());
}

// --- plan (3) --------------------------------------------------------------

#[test]
fn batched_plan_by_ref_and_text() {
    let snap = parse_html(&page(), None);
    let plan = build_plan(
        &intents(
            r#"[
              {"action": "fill", "text": "Search products", "value": "shoes"},
              {"action": "click", "text": "Search"},
              {"action": "wait", "stable_ms": 300},
              {"action": "extract", "ref": "@e1"},
              {"action": "extract", "text": "Cart"}
            ]"#,
        ),
        Some(&snap),
    )
    .unwrap();
    let summary = plan.get("summary").unwrap();
    assert_eq!(summary.get("actions").and_then(|v| v.as_f64()), Some(5.0));
    assert_eq!(
        summary.get("round_trips_saved").and_then(|v| v.as_f64()),
        Some(4.0)
    );
    // wait+extract+extract share one batch; click/fill are barriers
    let batches: Vec<f64> = plan
        .get("steps")
        .and_then(|v| v.as_array())
        .unwrap()
        .iter()
        .map(|s| s.get("batch").and_then(|v| v.as_f64()).unwrap())
        .collect();
    assert_eq!(batches, vec![1.0, 2.0, 3.0, 3.0, 3.0]);
    let first = &plan.get("steps").and_then(|v| v.as_array()).unwrap()[0];
    assert_eq!(
        first.get("selector").and_then(|v| v.as_str()),
        Some("input[name=\"q\"]")
    );
    parse_json(&plan.to_string_pretty()).unwrap(); // must be JSON-serialisable
}

#[test]
fn plan_validation_errors() {
    let snap = parse_html(&page(), None);
    assert!(build_plan(&intents("[]"), Some(&snap)).is_err());
    assert!(build_plan(
        &intents(r#"[{"action": "hover", "ref": "@e1"}]"#),
        Some(&snap)
    )
    .is_err());
    assert!(build_plan(
        &intents(r#"[{"action": "click", "ref": "@e999"}]"#),
        Some(&snap)
    )
    .is_err());
    assert!(build_plan(
        &intents(r#"[{"action": "click", "text": "Nope"}]"#),
        Some(&snap)
    )
    .is_err());
    // fill without value
    assert!(build_plan(
        &intents(r#"[{"action": "fill", "text": "Search products"}]"#),
        Some(&snap)
    )
    .is_err());
    // wait without ms
    assert!(build_plan(&intents(r#"[{"action": "wait"}]"#), Some(&snap)).is_err());
}

#[test]
fn ambiguous_text_rejected() {
    let snap = parse_html("<a href='/a'>Settings</a><a href='/b'>Settings</a>", None);
    assert!(build_plan(
        &intents(r#"[{"action": "click", "text": "Settings"}]"#),
        Some(&snap)
    )
    .is_err());
    let plan = build_plan(
        &intents(r#"[{"action": "click", "ref": "@e2"}]"#),
        Some(&snap),
    )
    .unwrap();
    let step = &plan.get("steps").and_then(|v| v.as_array()).unwrap()[0];
    assert_eq!(
        step.get("selector").and_then(|v| v.as_str()),
        Some("a[href=\"/b\"]")
    );
}

// --- safety gate (5) -------------------------------------------------------

#[test]
fn payment_click_blocked() {
    let snap = parse_html(&page(), None);
    let err = build_plan(
        &intents(r#"[{"action": "click", "text": "Checkout"}]"#),
        Some(&snap),
    );
    assert!(matches!(err, Err(Error::Safety(_))));
}

#[test]
fn password_field_blocked() {
    let snap = parse_html(&page(), None);
    let err = build_plan(
        &intents(r#"[{"action": "fill", "text": "Password", "value": "hunter2"}]"#),
        Some(&snap),
    );
    assert!(matches!(err, Err(Error::Safety(_))));
}

#[test]
fn signing_and_seed_blocked() {
    let snap = parse_html(
        "<button>Sign transaction</button>\
         <input name='seed' placeholder='Seed phrase'>\
         <button>Approve transaction</button>\
         <input name='pk' placeholder='Private key'>",
        None,
    );
    for text in [
        "Sign transaction",
        "Seed phrase",
        "Approve transaction",
        "Private key",
    ] {
        let err = build_plan(
            &intents(&format!(r#"[{{"action": "click", "text": "{text}"}}]"#)),
            Some(&snap),
        );
        assert!(matches!(err, Err(Error::Safety(_))), "{text}");
    }
}

#[test]
fn sign_in_navigation_allowed() {
    let snap = parse_html("<a href='/login'>Sign in</a>", None);
    let plan = build_plan(
        &intents(r#"[{"action": "click", "text": "Sign in"}]"#),
        Some(&snap),
    )
    .unwrap();
    let step = &plan.get("steps").and_then(|v| v.as_array()).unwrap()[0];
    assert_eq!(step.get("action").and_then(|v| v.as_str()), Some("click"));
}

#[test]
fn one_bad_step_fails_whole_plan() {
    let snap = parse_html(&page(), None);
    let err = build_plan(
        &intents(
            r#"[{"action": "click", "text": "Home"},
                {"action": "click", "text": "Checkout"}]"#,
        ),
        Some(&snap),
    );
    assert!(matches!(err, Err(Error::Safety(_))));
}

// --- wait-for-stable (4) ---------------------------------------------------

#[test]
fn wait_no_mutations_is_stable() {
    assert_eq!(
        wait_for_stable(&[], 1000.0, 300.0, 10000.0).unwrap(),
        WaitResult {
            stable: true,
            wait_ms: 0.0,
            timed_out: false
        }
    );
}

#[test]
fn wait_quiet_window() {
    let r = wait_for_stable(&[0.0, 100.0, 200.0], 350.0, 300.0, 10000.0).unwrap();
    assert!(!r.stable);
    assert_eq!(r.wait_ms, 150.0);
    let r = wait_for_stable(&[0.0, 100.0, 200.0], 500.0, 300.0, 10000.0).unwrap();
    assert!(r.stable);
}

#[test]
fn wait_timeout() {
    let r = wait_for_stable(&[0.0, 9000.0, 9900.0], 10000.0, 300.0, 10000.0).unwrap();
    assert!(r.timed_out);
    assert!(!r.stable);
}

#[test]
fn wait_bad_args() {
    assert!(wait_for_stable(&[0.0], 1.0, -1.0, 10000.0).is_err());
}

// --- benchmark + CLI (2) ---------------------------------------------------

#[test]
fn benchmark_file_works() {
    let dir = temp_dir("bench");
    let f = dir.join("page.html");
    fs::write(&f, page()).unwrap();
    let r = benchmark_file(&f, 3).unwrap();
    assert_eq!(r.stats.raw_bytes, page().len());
    assert!(r.stats.elements > 0);
    assert!(r.parse_ms_median >= 0.0);
}

#[test]
fn cli_snapshot_and_plan() {
    let dir = temp_dir("cli");
    let f = dir.join("page.html");
    fs::write(&f, page()).unwrap();
    let bin = env!("CARGO_BIN_EXE_fastnav");
    let out = Command::new(bin)
        .args(["snapshot", f.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("@e1"));

    let intents_path = dir.join("intents.json");
    fs::write(&intents_path, r#"[{"action": "click", "text": "Home"}]"#).unwrap();
    let out = Command::new(bin)
        .args(["plan", f.to_str().unwrap(), intents_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let plan = parse_json(&String::from_utf8_lossy(&out.stdout)).unwrap();
    assert_eq!(
        plan.get("summary")
            .and_then(|s| s.get("actions"))
            .and_then(|v| v.as_f64()),
        Some(1.0)
    );
}

// --- v2 (9) ----------------------------------------------------------------

#[test]
fn v2_find_only_matches() {
    let snap = parse_html(HTML1, None);
    let hits = find_elements(&snap, "cart", false, 20).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].label(), "Cart");
    assert!(render_find(&snap, "cart", false, 20).unwrap().len() < snap.render().len());
}

#[test]
fn v2_find_regex() {
    let snap = parse_html(HTML1, None);
    assert!(!find_elements(&snap, r"^(home|cart)$", true, 20)
        .unwrap()
        .is_empty());
}

#[test]
fn v2_diff() {
    let snap = parse_html(HTML1, None);
    let new = parse_html(&html2(), None);
    let d = diff_snapshots(&snap, &new);
    let added: Vec<&str> = d.added.iter().map(|el| el.label()).collect();
    assert!(added.contains(&"Sale"));
    assert!(added.contains(&"Basket"));
    assert!(d.removed.iter().any(|el| el.label() == "Cart"));
    assert!(render_diff(&snap, &new).contains("* "));
}

#[test]
fn v2_diff_unchanged_is_tiny() {
    let snap = parse_html(HTML1, None);
    let out = render_diff(&snap, &parse_html(HTML1, None));
    assert!(out.contains("+0 -0"), "{out}");
    assert!(out.len() < 60);
}

#[test]
fn v2_observe_ranks_and_confident() {
    let snap = parse_html(HTML1, None);
    let c = observe(&snap, "click Cart", 5);
    assert_eq!(c[0].label, "Cart");
    assert!(c[0].confident);
    assert!(!c[0].selector.is_empty());
}

#[test]
fn v2_observe_fill_prefers_input() {
    let snap = parse_html(HTML1, None);
    let c = observe(&snap, "fill Search products", 5);
    assert_eq!(c[0].tag, "input");
}

#[test]
fn v2_compact_smaller() {
    let snap = parse_html(HTML1, None);
    assert!(render_compact(&snap).len() < snap.render().len());
}

#[test]
fn v2_action_cache_replay_and_selfheal() {
    let snap = parse_html(HTML1, None);
    let plan = build_plan(
        &intents(
            r#"[{"action": "fill", "text": "Search products", "value": "shoes"},
                {"action": "click", "text": "Go"}]"#,
        ),
        Some(&snap),
    )
    .unwrap();
    let dir = temp_dir("action-cache");
    let mut cache = ActionCache::new(Some(dir.join("c.json")));
    cache
        .record("https://x.test/", "search shoes", &plan, true)
        .unwrap();
    let (got, why) = cache.replay("https://x.test/", "search shoes", &parse_html(HTML1, None));
    assert!(got.is_some());
    assert!(why.contains("0 model calls"), "{why}");
    let drifted = parse_html(&HTML1.replace("Go", "Submit now"), None);
    let (got2, why2) = cache.replay("https://x.test/", "search shoes", &drifted);
    assert!(got2.is_none());
    assert!(why2.contains("self-heal"), "{why2}");
    let (got3, _) = cache.replay("https://x.test/", "search shoes", &snap);
    assert!(got3.is_none()); // invalidated, must re-plan
}

#[test]
fn v2_action_cache_refuses_dangerous() {
    let mut cache = ActionCache::new(None);
    let plan = intents(r#"{"steps": [{"label": "Checkout", "signature": "x"}]}"#);
    let err = cache.record("u", "g", &plan, true);
    assert!(matches!(err, Err(Error::Safety(_))));
}
