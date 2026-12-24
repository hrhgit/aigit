"""Graph and report checks for the offline experiment."""

import unittest
from itertools import combinations

from evaluate import measures
from predicates import groups
from scan import candidate_pairs, graph_context, parse, scores


class GraphTests(unittest.TestCase):
    def test_two_steps_and_common_parent(self):
        a, b, c, d, e, root = [
            parse(name + ".rs", ("fn " + name + "(){}").encode())[0]
            for name in "abcdef"
        ]
        for f, children in [(a, [c]), (b, [d]), (c, [e]), (d, [e]), (root, [a, b])]:
            f.useful = {k.key for k in children}
        graph_context([a, b, c, d, e, root])
        result = scores(a, b, {})
        self.assertEqual(result["filtered"], 0)
        self.assertEqual(result["callers"], 1)
        self.assertGreater(result["two_hops"], 0)
        self.assertNotIn(a.key, e.nearby)

    def test_groups_match_exhaustive_pairs(self):
        fs = [
            parse(
                x + ".rs",
                ("fn " + x + "(s:S)->bool {s.ok && s.ready && s.free}").encode(),
            )[0]
            for x in "abc"
        ]
        fs += parse("b.rs", b"fn d(n: N)->bool { n.free && n.ok }")
        fs += parse(
            "e.rs", b"fn skip(n: N) { if !n.free {return;} if !n.ok {return;} }"
        )
        all_pairs = [
            (a, b, scores(a, b, {})) for a, b in combinations(fs, 2) if a.file != b.file
        ]
        for method in ["predicate", "flow"]:
            self.assertEqual(
                groups(all_pairs, method), groups(candidate_pairs(fs, method), method)
            )

    def test_shared_calls_must_support_the_rule(self):
        from predicates import shared_targets

        a, b = [
            parse(p, b"fn check(n: N){ if n.ok && enabled(n){ save(); } }")[0]
            for p in ("one.rs", "two.rs")
        ]
        for f in (a, b):
            for name in ("enabled", "save"):
                key = f"lib.rs:1:{name}"
                f.useful.add(key)
                f.evidence[key].add(1)
        by_key = {f.key: f for f in (a, b)}
        sites = {a.key: [1], b.key: [1]}
        atoms = [".ok", "enabled()"]
        self.assertEqual(shared_targets(atoms, sites, by_key), ["lib.rs:1:enabled"])
        sites[b.key] = [2]
        self.assertEqual(shared_targets(atoms, sites, by_key), [])

    def test_denominators(self):
        m = measures(4, 3, 7, 14)
        self.assertAlmostEqual(m["precision"], 4 / 7)
        self.assertAlmostEqual(m["recall"], 4 / 7)
        self.assertAlmostEqual(m["fpr"], 3 / 14)
        self.assertIsNone(measures(0, 0, 7, 14)["precision"])

    def test_inline_test_block_is_ignored(self):
        (f,) = parse(
            "source.rs", b"fn sample(s: S) { #[cfg(test)] if s.a && s.b { log(); } }"
        )
        self.assertFalse(f.flow)
        self.assertFalse(f.chains)


if __name__ == "__main__":
    unittest.main()
