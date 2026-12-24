"""Checks for follow-up methods and a historical change with known callers."""

import unittest

from scan import CORE, corpus, graph_edges, parse, scores


class FollowUpTests(unittest.TestCase):
    def test_alias_scope_timing_and_early_returns(self):
        a, b, c, d, e, f = parse(
            "rules.rs",
            b"""
            fn one(o: &State) {
                let blocked = o.conflict.is_some();
                for n in notes { let hide = blocked && rejected(n); }
            }
            fn two(s: &State) -> bool { s.conflict.is_some() && rejected(s) }
            fn three(s: &State) {
                let before = held(s);
                update(s);
                let released = before && !held(s);
            }
            fn four(s: &State) {
                let previous = held(s);
                change(s);
                if previous && !held(s) { fire(); }
            }
            fn five(e: &Event) {
                let seen = e.turn.as_ref().is_some_and(|t| t.seen);
                if seen || !e.replies.allows(&answer) { return; }
            }
            fn six(e: &Event) {
                if e.turn.as_ref().is_some_and(|x| x.seen) { return; }
                let answer = get();
                if !e.replies.allows(&answer) { return; }
            }
        """,
        )
        for x, y in [(a, b), (c, d), (e, f)]:
            self.assertEqual(scores(x, y, {})["predicate"], 0)
            self.assertEqual(scores(x, y, {})["flow"], 2)
        self.assertEqual(scores(a, c, {})["flow"], 0)

    def test_shadowed_or_mutable_values_are_not_inlined(self):
        a, b, c = parse(
            "rules.rs",
            b"""
            fn a(s: &State) -> bool { s.enabled && s.flag }
            fn b(s: &State) {
                let ok = s.enabled;
                { let ok = other(); if ok && s.flag { go(); } }
            }
            fn c(s: &State) { let mut ok = s.enabled; ok = false; if ok && s.flag { go(); } }
        """,
        )
        self.assertFalse(scores(a, b, {})["flow"])
        self.assertFalse(scores(a, c, {})["flow"])

    def test_filtered_graph(self):
        data = {
            p: parse(p, src)
            for p, src in (
                ("x.rs", b"fn a(t: &Thing) { t.len(); }"),
                ("y.rs", b"fn b(t: &Other) { t.len(); }"),
                ("z.rs", b"impl Thing { fn len(&self) -> usize { 0 } }"),
            )
        }
        graph_edges(
            data,
            [
                {
                    "path": p,
                    "status": "ok",
                    "refs": [
                        {"name": "len", "form": "method", "kind": "call", "lines": [1]}
                    ],
                }
                for p in ["x.rs", "y.rs"]
            ],
        )
        s = scores(data["x.rs"][0], data["y.rs"][0], {})
        self.assertEqual(s["graph"], 1)
        self.assertEqual(s["filtered"], 0)

    def test_different_same_named_calls(self):
        data = {
            p: parse(p, src)
            for p, src in (
                (
                    "x.rs",
                    b"fn check(s: &State) -> bool { s.flag && valid(s) }\nfn valid(t: &Thing) -> bool { true }",
                ),
                (
                    "y.rs",
                    b"fn test(s: &State) -> bool { s.flag && valid(s) }\nfn valid(t: &Other) -> bool { false }",
                ),
                ("z.rs", b"fn run(s: &State) -> bool { s.flag && x::valid(s) }"),
            )
        }
        graph_edges(data, [])
        x, y, z = [row[0] for row in data.values()]
        self.assertFalse(scores(x, y, {})["flow"])
        self.assertTrue(scores(x, z, {})["flow"])


class HistoryTests(unittest.TestCase):
    def test_delivery_extraction(self):
        after = "94db5738521e2971f7f93ecac53a96dade63cd23"
        before, _ = corpus(after + "^", CORE)
        later, _ = corpus(after, CORE)
        required = {
            "!.finished()",
            "!.in_flight()",
            "!is_suppressed_by_main_conflict()",
        }

        def matching(functions):
            return [
                (f.file, f.name)
                for f in functions
                if any(required <= rule for rule, _ in f.chains)
            ]

        self.assertCountEqual(
            matching(before),
            [
                ("deliver.rs", "say_read"),
                ("deliver_notes.rs", "say_visitor"),
                ("handover.rs", "pick"),
            ],
        )
        self.assertEqual(matching(later), [])
        (selector,) = [f for f in later if f.name == "is_deliverable"]
        self.assertTrue(
            any(
                {"!.finished()", "!is_in_flight()", "!is_suppressed_by_main_conflict()"}
                <= r
                for r, _ in selector.chains
            )
        )
        self.assertTrue(
            {"say_read", "say_visitor", "pick_todos"}
            <= {f.name for f in later if selector.key in f.calls}
        )
        for rule in [
            {".awaits()", ".is_unconfirmed()"},
            {"!.todo", ".from==CORE", ".paths.is_empty()"},
        ]:

            def count_sites(rows, rule=rule):
                return len(
                    {f.file for f in rows if any(rule <= r for r, _ in f.chains)}
                )

            self.assertGreaterEqual(count_sites(before), 2)
            self.assertLess(count_sites(later), 2)


if __name__ == "__main__":
    unittest.main()
