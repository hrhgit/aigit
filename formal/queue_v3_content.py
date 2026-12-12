"""File inputs and three-way merges for the independent QueueV3 replay."""

from typing import Any

Tree = dict[str, int | tuple[int, ...]]


class Files:
    def __init__(self, rules: list[dict[str, Any]], file: str | None, empty_change: int | None) -> None:
        if file not in (None, "f") or (file and rules):
            raise ValueError(f"unsupported file fixture: {file}, {rules}")
        self.rules = rules
        self.shared = file == "f"
        self.empty_change = empty_change
        self.union = False
        self.initial: Tree = {"f": (0,)} if self.shared else {}
        for r in rules:
            if r["outcome"] == "conflict" and r["kind"] == "land":
                self.initial[f"conflict:{r['change']}"] = 1 if r["main"] is None else 0

    def version(self, ch: int, ver: int) -> tuple[Tree, Tree]:
        base = dict(self.initial)
        if self.shared:
            return base, {"f": () if self.empty_change == ch else (ver,)}
        ours = {**base, f"c:{ch}": ver}
        for r in self.rules:
            if r["kind"] == "land" and r["change"] == ch and r["version"] == ver:
                if r["outcome"] == "conflict":
                    if r["main"] is None:
                        base[f"conflict:{ch}"] = 0
                    ours[f"conflict:{ch}"] = 2
                if r["outcome"] == "noop":
                    return base, dict(base)
                break
        return base, ours

    def external(self, parent: Tree, eid: int) -> Tree:
        t = {**parent, f"ext:{eid}": eid}
        for r in self.rules:
            if r["outcome"] == "conflict" and r["kind"] == "land" and r["main"] == f"ext:{eid}":
                t[f"conflict:{r['change']}"] = 1
        return t

    def merge(self, base: Tree, ours: Tree, theirs: Tree) -> Tree | None:
        out: Tree = {}
        for path in set(base) | set(ours) | set(theirs):
            b, o, t = base.get(path), ours.get(path), theirs.get(path)
            if o == b:
                value = t
            elif t == b or o == t:
                value = o
            elif self.union and path == "f" and isinstance(o, tuple) and isinstance(t, tuple):
                value = o + t
            else:
                return None
            if value is not None:
                out[path] = value
        return out
