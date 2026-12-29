#!/usr/bin/env python3
"""Tests for fastnav.py — run: python3 -m unittest test_fastnav -v"""

import json
import tempfile
import unittest
from pathlib import Path

import fastnav
from fastnav import (SafetyError, SelectorCache, build_plan, parse_html,
                     wait_for_stable)

PAGE = """
<html><head><title>Demo Shop</title><style>.x{color:red}</style>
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
<div class="filler">""" + ("lorem ipsum dolor sit amet " * 200) + """</div>
</body></html>
"""


class TestParse(unittest.TestCase):
    def setUp(self):
        self.snap = parse_html(PAGE)

    def test_title_and_refs_sequential(self):
        self.assertEqual(self.snap.title, "Demo Shop")
        refs = [el.ref for el in self.snap.elements]
        self.assertEqual(refs, [f"@e{i+1}" for i in range(len(refs))])

    def test_keeps_interactive_and_headings_only(self):
        tags = {el.tag for el in self.snap.elements}
        self.assertTrue(tags <= {"a", "button", "input", "select",
                                 "textarea", "form", "h1"})
        labels = [el.label() for el in self.snap.elements]
        self.assertIn("Home", labels)
        self.assertIn("Search products", labels)   # placeholder label
        self.assertIn("Open menu", labels)         # aria-label label
        self.assertIn("Search", labels)            # submit value label

    def test_hidden_skipped(self):
        labels = [el.label() for el in self.snap.elements]
        self.assertNotIn("Invisible", labels)
        self.assertNotIn("Ghost", labels)
        self.assertGreaterEqual(self.snap.hidden_skipped, 3)  # + hidden input

    def test_deduplication(self):
        homes = [el for el in self.snap.elements if el.label() == "Home"]
        self.assertEqual(len(homes), 1)
        self.assertEqual(self.snap.duplicates_removed, 1)

    def test_text_truncated(self):
        h1 = [el for el in self.snap.elements if el.tag == "h1"][0]
        self.assertLessEqual(len(h1.text), 80)
        self.assertTrue(h1.text.endswith("…"))

    def test_attrs_filtered(self):
        for el in self.snap.elements:
            self.assertTrue(set(el.attrs) <=
                            {"href", "type", "name", "placeholder",
                             "aria-label", "id"})

    def test_selectors_and_signatures(self):
        menu = [el for el in self.snap.elements if el.label() == "Open menu"][0]
        self.assertEqual(menu.selector, "#menu-btn")
        search = [el for el in self.snap.elements
                  if el.attrs.get("name") == "q"][0]
        self.assertEqual(search.selector, 'input[name="q"]')
        sigs = [el.signature for el in self.snap.elements]
        self.assertEqual(len(sigs), len(set(sigs)))
        # signature stable across re-parse (refs may renumber, sig must not)
        again = parse_html(PAGE)
        self.assertEqual([e.signature for e in again.elements], sigs)

    def test_stats_compression(self):
        st = self.snap.stats()
        self.assertGreater(st["raw_bytes"], st["snapshot_bytes"])
        self.assertGreater(st["compression_pct"], 50)
        self.assertLess(st["est_tokens_snapshot"], st["est_tokens_raw"])
        self.assertEqual(st["elements"], len(self.snap.elements))

    def test_render_compact_and_bytes_input(self):
        rendered = parse_html(PAGE.encode()).render()
        self.assertIn('@e1 [a] "Home" href="/"', rendered)
        self.assertNotIn("lorem", rendered)
        self.assertNotIn("secret", rendered)

    def test_max_elements_cap(self):
        snap = parse_html(PAGE, max_elements=3)
        self.assertEqual(len(snap.elements), 3)
        self.assertEqual(snap.elements[-1].ref, "@e3")
        self.assertGreater(snap.stats()["raw_bytes"],
                           snap.stats()["snapshot_bytes"])

    def test_malformed_html_still_parses(self):
        snap = parse_html("<a href='/x'>Unclosed <button>Go")
        self.assertEqual([el.label() for el in snap.elements],
                         ["Unclosed Go", "Go"])


class TestCache(unittest.TestCase):
    def test_remember_lookup_resolve_invalidate_persist(self):
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "cache.json"
            cache = SelectorCache(path)
            snap = parse_html(PAGE)
            cache.remember(snap)
            self.assertTrue(path.exists())

            reloaded = SelectorCache(path)
            hit = reloaded.lookup_ref("@e1")
            self.assertEqual(hit["selector"], 'a[href="/"]')
            self.assertEqual(reloaded.resolve(snap)["hit_rate_pct"], 100.0)

            # changed page: new element is a miss, old ones still hit
            snap2 = parse_html(PAGE.replace("Cart", "Basket"))
            res = reloaded.resolve(snap2)
            self.assertEqual(len(res["misses"]), 1)

            self.assertTrue(reloaded.invalidate(ref="@e1"))
            self.assertIsNone(reloaded.lookup_ref("@e1"))
            self.assertFalse(reloaded.invalidate(ref="@e999"))

    def test_corrupt_cache_loads_empty(self):
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "cache.json"
            path.write_text("{not json", encoding="utf-8")
            self.assertEqual(SelectorCache(path).entries, {})


class TestPlan(unittest.TestCase):
    def setUp(self):
        self.snap = parse_html(PAGE)

    def test_batched_plan_by_ref_and_text(self):
        plan = build_plan([
            {"action": "fill", "text": "Search products", "value": "shoes"},
            {"action": "click", "text": "Search"},
            {"action": "wait", "stable_ms": 300},
            {"action": "extract", "ref": "@e1"},
            {"action": "extract", "text": "Cart"},
        ], self.snap)
        self.assertEqual(plan["summary"]["actions"], 5)
        self.assertEqual(plan["summary"]["round_trips_saved"], 4)
        # wait+extract+extract share one batch; click/fill are barriers
        batches = [s["batch"] for s in plan["steps"]]
        self.assertEqual(batches, [1, 2, 3, 3, 3])
        self.assertEqual(plan["steps"][0]["selector"], 'input[name="q"]')
        json.dumps(plan)  # must be JSON-serialisable

    def test_validation_errors(self):
        with self.assertRaises(ValueError):
            build_plan([], self.snap)
        with self.assertRaises(ValueError):
            build_plan([{"action": "hover", "ref": "@e1"}], self.snap)
        with self.assertRaises(ValueError):
            build_plan([{"action": "click", "ref": "@e999"}], self.snap)
        with self.assertRaises(ValueError):
            build_plan([{"action": "click", "text": "Nope"}], self.snap)
        with self.assertRaises(ValueError):  # fill without value
            build_plan([{"action": "fill", "text": "Search products"}],
                       self.snap)
        with self.assertRaises(ValueError):  # wait without ms
            build_plan([{"action": "wait"}], self.snap)

    def test_ambiguous_text_rejected(self):
        snap = parse_html("<a href='/a'>Settings</a><a href='/b'>Settings</a>")
        with self.assertRaises(ValueError):
            build_plan([{"action": "click", "text": "Settings"}], snap)
        plan = build_plan([{"action": "click", "ref": "@e2"}], snap)
        self.assertEqual(plan["steps"][0]["selector"], 'a[href="/b"]')


class TestSafetyGate(unittest.TestCase):
    def setUp(self):
        self.snap = parse_html(PAGE)

    def test_payment_click_blocked(self):
        with self.assertRaises(SafetyError):
            build_plan([{"action": "click", "text": "Checkout"}], self.snap)

    def test_password_field_blocked(self):
        with self.assertRaises(SafetyError):
            build_plan([{"action": "fill", "text": "Password",
                         "value": "hunter2"}], self.snap)

    def test_signing_and_seed_blocked(self):
        snap = parse_html(
            "<button>Sign transaction</button>"
            "<input name='seed' placeholder='Seed phrase'>"
            "<button>Approve transaction</button>"
            "<input name='pk' placeholder='Private key'>")
        for text in ("Sign transaction", "Seed phrase",
                      "Approve transaction", "Private key"):
            with self.assertRaises(SafetyError, msg=text):
                build_plan([{"action": "click", "text": text}], snap)

    def test_sign_in_navigation_allowed(self):
        snap = parse_html("<a href='/login'>Sign in</a>")
        plan = build_plan([{"action": "click", "text": "Sign in"}], snap)
        self.assertEqual(plan["steps"][0]["action"], "click")

    def test_one_bad_step_fails_whole_plan(self):
        with self.assertRaises(SafetyError):
            build_plan([{"action": "click", "text": "Home"},
                        {"action": "click", "text": "Checkout"}], self.snap)


class TestWaitForStable(unittest.TestCase):
    def test_no_mutations_is_stable(self):
        self.assertEqual(wait_for_stable([], now=1000),
                         {"stable": True, "wait_ms": 0, "timed_out": False})

    def test_quiet_window(self):
        r = wait_for_stable([0, 100, 200], now=350, quiet_ms=300)
        self.assertFalse(r["stable"])
        self.assertEqual(r["wait_ms"], 150)
        r = wait_for_stable([0, 100, 200], now=500, quiet_ms=300)
        self.assertTrue(r["stable"])

    def test_timeout(self):
        r = wait_for_stable([0, 9000, 9900], now=10000,
                            quiet_ms=300, timeout_ms=10000)
        self.assertTrue(r["timed_out"])
        self.assertFalse(r["stable"])

    def test_bad_args(self):
        with self.assertRaises(ValueError):
            wait_for_stable([0], now=1, quiet_ms=-1)


class TestBenchmarkAndCli(unittest.TestCase):
    def test_benchmark_file(self):
        with tempfile.TemporaryDirectory() as td:
            f = Path(td) / "page.html"
            f.write_text(PAGE, encoding="utf-8")
            r = fastnav.benchmark_file(f, repeats=3)
            self.assertEqual(r["raw_bytes"], len(PAGE.encode()))
            self.assertGreater(r["elements"], 0)
            self.assertGreaterEqual(r["parse_ms_median"], 0)

    def test_cli_snapshot_and_plan(self):
        import contextlib, io
        with tempfile.TemporaryDirectory() as td:
            f = Path(td) / "page.html"
            f.write_text(PAGE, encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(fastnav.main(["snapshot", str(f)]), 0)
            self.assertIn("@e1", out.getvalue())

            intents = Path(td) / "intents.json"
            intents.write_text(json.dumps(
                [{"action": "click", "text": "Home"}]), encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(
                    fastnav.main(["plan", str(f), str(intents)]), 0)
            self.assertEqual(json.loads(out.getvalue())["summary"]
                             ["actions"], 1)


if __name__ == "__main__":
    unittest.main()
