import unittest

from scan import CORE, corpus, parse, scores


class ProbeTest(unittest.TestCase):
    def test_decisions_and_tests(self):
        src = b"""
        fn one(x: &mut Note) -> bool {
            // if x.fake { x.fiction = true; }
            let s = "if x.fake { x.fiction = true; }";
            x.pending = false;
            x.todo &&
                !x.finished()
        }
        #[cfg(test)]
        mod fixtures { #[test] fn fake() { one(); } }
        fn two(y: &Note) { if y.finished() || !y.todo { return; } }
        """
        a, test, b = parse("one.rs", src)
        self.assertTrue(test.test)
        self.assertFalse(b.test)
        self.assertEqual(a.guards, b.guards)
        self.assertIn(".todo", a.guards)
        self.assertEqual(a.writes, {".pending"})
        self.assertFalse(".fake" in a.reads)
        self.assertFalse(".pending" in a.reads)

    def test_graph_and_unrelated_shared_call(self):
        a, b, leaf = [
            parse(f, body)[0]
            for f, body in (
                ("a.rs", b"fn a(){ choose(); }"),
                ("b.rs", b"fn b(){ choose(); }"),
                ("lib.rs", b"fn choose(){}"),
            )
        ]
        for f in a, b:
            f.calls.add(leaf.key)
        self.assertGreater(scores(a, b, {})["graph"], 0)
        self.assertEqual(scores(a, b, {})["combined"], 0)

    def test_snapshot(self):
        rows, info = corpus("958b6feb", CORE)
        by_name = {f.name: f for f in rows}
        self.assertIn(by_name["pick_handover"].key, by_name["hand_over"].calls)
        self.assertIn(by_name["pick_handover"].key, by_name["pick_todos"].calls)
        self.assertNotIn(
            "stale_session_gen_pending_does_not_block_current_session_delivery", by_name
        )
        self.assertGreater(info["test_roots"], 0)


class ConditionTest(unittest.TestCase):
    def test_conditions_stay_together(self):
        src = b"""
            fn check(w: &Note) -> bool {
                w.todo && !w.finished() && !policy::blocked(w)
            }
            fn skip(note: &Note) {
                if note.finished() || policy::blocked(note) || note.access.is_some() { return; }
            }
            fn separate(n: &Note) {
                if n.finished() { return; }
                if policy::blocked(n) { return; }
            }
            fn inverse(n: &Note) -> bool { n.finished() && policy::blocked(n) }
        """
        a, b, c, d = parse("rules.rs", src)
        self.assertGreater(scores(a, b, {})["predicate"], 0)
        self.assertEqual(scores(a, c, {})["predicate"], 0)
        self.assertEqual(scores(a, d, {})["predicate"], 0)

    def test_constants_and_precedence(self):
        src = b"""
            fn a(e: &Entry) -> bool { e.kind == "land" && e.is_active() }
            fn b(x: &Entry) -> bool { x.kind == "revert" && x.is_active() }
            fn c(y: &Entry) -> bool { y.kind == "land" || (y.is_active() && y.ready) }
            fn d(y: &Entry) -> bool { y.is_active() && y.kind == "land" }
        """
        a, b, c, d = parse("entry.rs", src)
        self.assertEqual(scores(a, b, {})["predicate"], 0)
        self.assertEqual(scores(a, c, {})["predicate"], 0)
        self.assertGreater(scores(a, d, {})["predicate"], 0)


if __name__ == "__main__":
    unittest.main()
