"""A similar expression in a different function needs a fresh review."""

import unittest

from rescan import classify, locations


class RescanTests(unittest.TestCase):
    def test_same_sites_can_move(self):
        before = locations(["a.rs:4:one@5,6", "b.rs:8:two@9"])
        now = {"a.rs:40:one": [41], "b.rs:70:two": [74]}
        self.assertEqual(classify({"rule": ("误报", before)}, "rule", now), "误报")

    def test_new_site_or_condition_needs_review(self):
        before = locations(["a.rs:4:one@5", "b.rs:8:two@9"])
        old = {"rule": ("误报", before)}
        now = {"a.rs:4:one": [5], "b.rs:8:two": [9]}
        self.assertEqual(classify(old, "other", now), "待复核")
        for site in ["b.rs:12:three", "c.rs:8:two"]:
            self.assertEqual(classify(old, "rule", {**now, site: [15]}), "待复核")
