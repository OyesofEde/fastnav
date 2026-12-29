//! v2 benchmark: compact/diff/find token sizes + observe/cache timing.
//! Run: cargo run --release --example bench_v2

use fastnav::*;
use std::time::Instant;

fn tokens(s: &str) -> usize {
    s.chars().count().div_ceil(4)
}

fn main() {
    for name in ["dashboard", "shop", "docs"] {
        let path = format!("samples/{name}.html");
        let html = std::fs::read_to_string(&path).unwrap();
        let snap = parse_html(&html, None);
        let full = snap.render();
        let compact = render_compact(&snap);
        // one element added next step
        let html2 = html.replace("</body>", "<a href='/new-thing'>New thing</a></body>");
        let diff = render_diff(&snap, &parse_html(&html2, None));
        let find = render_find(&snap, "cart", false, 20).unwrap();
        let before = tokens(&full) * 10;
        let after = tokens(&compact) + tokens(&diff) * 9;
        println!(
            "{name}: raw {}B, full snap {}B/{}tok, compact {}B/{}tok ({:.1}%), \
             diff {}B/{}tok, find {}B/{}tok, 10-step tokens {} -> {} ({:.1}%)",
            snap.raw_bytes,
            full.len(),
            tokens(&full),
            compact.len(),
            tokens(&compact),
            -100.0 * (1.0 - tokens(&compact) as f64 / tokens(&full) as f64),
            diff.len(),
            tokens(&diff),
            find.len(),
            tokens(&find),
            before,
            after,
            -100.0 * (1.0 - after as f64 / before as f64),
        );
    }

    // observe() timing on shop (381 elements)
    let html = std::fs::read_to_string("samples/shop.html").unwrap();
    let snap = parse_html(&html, None);
    let n = 2000;
    let start = Instant::now();
    for _ in 0..n {
        std::hint::black_box(observe(&snap, "click Cart", 5));
    }
    println!(
        "observe(): {:.3}ms/call (shop, {} elems, {n} calls)",
        start.elapsed().as_secs_f64() * 1000.0 / n as f64,
        snap.elements.len()
    );

    // ActionCache replay timing (in-memory, no file)
    let plan = build_plan(
        &parse_json(r#"[{"action":"click","ref":"@e1"}]"#).unwrap(),
        Some(&snap),
    )
    .unwrap();
    let mut cache = ActionCache::new(None);
    cache
        .record("https://x.test/", "go home", &plan, false)
        .unwrap();
    let start = Instant::now();
    for _ in 0..n {
        std::hint::black_box(cache.replay("https://x.test/", "go home", &snap));
    }
    println!(
        "ActionCache replay: {:.3}ms/call, 0 model calls on hit ({n} calls)",
        start.elapsed().as_secs_f64() * 1000.0 / n as f64
    );
}
