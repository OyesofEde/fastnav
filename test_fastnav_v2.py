import tempfile, unittest
from pathlib import Path
from fastnav import parse_html, find_elements, render_find, diff_snapshots, render_diff, observe, ActionCache, render_compact, build_plan, SafetyError

HTML1 = """<html><head><title>Shop</title></head><body>
<h1>Deals</h1><a href='/home'>Home</a><a href='/cart'>Cart</a>
<input name='q' placeholder='Search products'><button>Go</button>
<button>Checkout</button></body></html>"""
HTML2 = HTML1.replace("Cart", "Basket").replace("</body>", "<a href='/sale'>Sale</a></body>")

class V2(unittest.TestCase):
    def setUp(self): self.snap = parse_html(HTML1)
    def test_find_only_matches(self):
        hits = find_elements(self.snap, "cart")
        self.assertEqual(len(hits), 1); self.assertEqual(hits[0].label(), "Cart")
        self.assertLess(len(render_find(self.snap, "cart")), len(self.snap.render()))
    def test_find_regex(self):
        self.assertTrue(find_elements(self.snap, r"^(home|cart)$", regex=True))
    def test_diff(self):
        d = diff_snapshots(self.snap, parse_html(HTML2))
        labels = [e.label() for e in d["added"]]
        self.assertIn("Sale", labels); self.assertIn("Basket", labels)
        self.assertTrue(any(e.label()=="Cart" for e in d["removed"]))
        self.assertIn("* ", render_diff(self.snap, parse_html(HTML2)))
    def test_diff_unchanged_is_tiny(self):
        out = render_diff(self.snap, parse_html(HTML1))
        self.assertIn("+0 -0", out); self.assertLess(len(out), 60)
    def test_observe_ranks_and_confident(self):
        c = observe(self.snap, "click Cart")
        self.assertEqual(c[0]["label"], "Cart"); self.assertTrue(c[0]["confident"])
        self.assertTrue(c[0]["selector"])
    def test_observe_fill_prefers_input(self):
        c = observe(self.snap, "fill Search products")
        self.assertEqual(c[0]["tag"], "input")
    def test_compact_smaller(self):
        self.assertLess(len(render_compact(self.snap)), len(self.snap.render()))
    def test_action_cache_replay_and_selfheal(self):
        plan = build_plan([{"action":"fill","text":"Search products","value":"shoes"},
                           {"action":"click","text":"Go"}], self.snap)
        with tempfile.TemporaryDirectory() as td:
            cache = ActionCache(Path(td)/"c.json")
            cache.record("https://x.test/", "search shoes", plan)
            got, why = cache.replay("https://x.test/", "search shoes", parse_html(HTML1))
            self.assertIsNotNone(got); self.assertIn("0 model calls", why)
            drifted = parse_html(HTML1.replace("Go", "Submit now"))
            got2, why2 = cache.replay("https://x.test/", "search shoes", drifted)
            self.assertIsNone(got2); self.assertIn("self-heal", why2)
            got3, _ = cache.replay("https://x.test/", "search shoes", self.snap)
            self.assertIsNone(got3)  # invalidated, must re-plan
    def test_action_cache_refuses_dangerous(self):
        cache = ActionCache()
        with self.assertRaises(SafetyError):
            cache.record("u", "g", {"steps":[{"label":"Checkout","signature":"x"}]})

if __name__ == "__main__":
    unittest.main()
