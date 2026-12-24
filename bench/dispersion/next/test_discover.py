import unittest
from collections import defaultdict

from audit import audit, overlap
from discover import REV, collect, results, scan


def find(*src):
    paths = {}
    runs, updates = defaultdict(list), defaultdict(list)
    for n, s in enumerate(src):
        path = str(n) + ".rs"
        paths[path] = str(n)
        collect(path, s.encode(), runs, updates)
    return results(runs, "runs", paths)[1], results(updates, "updates", paths)[1]


class DiscoveryTests(unittest.TestCase):
    def test_change_of_names_preserves_aliasing(self):
        a = "fn a(x: S) { run(x); save(x); }"
        b = "fn b(y: S) { run(y); /* skip */ save(y); }"
        c = "fn c(y: S, z:S) { run(y); save(z); }"
        runs, _ = find(a, b)
        self.assertEqual([r["scope"] for r in runs], ["cross"])
        self.assertFalse(find(a, c)[0])
        self.assertFalse(find(a, b.replace("S", "T"))[0])
        self.assertFalse(find(a, b.replace("save", "clear"))[0])

    def test_same_file_reordered_field_updates(self):
        runs, updates = find("""
            fn f(x:&mut State) { x.a = false; refresh(x); x.b.clear(); }
            fn g(y:&mut State) { y.b.clear(); y.a = false; }
        """)
        self.assertFalse(runs)
        self.assertEqual(len(updates), 1)
        self.assertEqual(updates[0]["scope"], "file")

    def test_no_cross_receiver_or_literal_mismatch(self):
        a = "fn a(x:S) { x.a=false; x.b=Some(4); }"
        b = "fn b(y:S,z:S) { y.a=false; z.b=Some(4); }"
        c = "fn c(y:S) { y.a=true; y.b=Some(4); }"
        self.assertEqual(find(a, b, c), ([], []))

    def test_skip_tests_and_cross_block_updates(self):
        a = "fn a(x:S) { x.a=false; x.b.clear(); }"
        b = "fn b(x:S) { x.a=false; { x.b.clear(); } }"
        c = "#[cfg(test)] mod mock { fn other(x:S) { x.a=false; x.b.clear(); } }"
        d = "fn d(x:S) { #[cfg(test)] x.a=false; x.b.clear(); }"
        self.assertEqual(find(a, b, c, d), ([], []))

    def test_same_object_repeated_write_breaks_pair(self):
        a = "fn a(x:S) { x.a=false; x.a=true; x.b.clear(); }"
        b = "fn b(y:S) { y.a=false; y.b.clear(); }"
        self.assertEqual(find(a, b), ([], []))

    def test_nested_runs_reported_once(self):
        src = "fn a(x:S) {\n let y = load(x);\n if ok(y){\n start(y);\n stop(y);\n }\n finish(y);\n}"
        runs, _ = find(src, src)
        self.assertEqual(len(runs), 1)
        self.assertEqual(len(runs[0]["sites"]), 2)
        self.assertIn("finish", runs[0]["signature"])

    def test_merged_updates_keep_evidence(self):
        src = "fn a(x:S) {\n x.a=false;\n x.b=None;\n x.c.clear();\n}"
        runs, updates = find(src, src)
        self.assertEqual(len(updates), 1)
        self.assertEqual(len(updates[0]["evidence"]), 3)
        self.assertEqual(overlap(runs, updates), 1)

    def test_frozen_sample_coverage(self):
        data = scan(REV)
        labels, reviewed = audit(data)
        self.assertEqual(len(data["packages"]), 26)
        self.assertNotIn("aigit-upstream", data["packages"])
        self.assertEqual(len(reviewed), 78)
        self.assertEqual(len(data["flow"]), 57)
        self.assertEqual(sum(labels["previous"].values()), 34)
        self.assertEqual(data["raw"], {"runs": 446, "updates": 55})
        self.assertGreater(data["runs"][19]["tokens"], data["runs"][20]["tokens"])


if __name__ == "__main__":
    unittest.main()
