"""Finite BFS for one reachable directory with stable identity and configuration.

One worker competes with one cooperating lock holder. There is one silent
advance, one local request and at most one worker crash. A later command
can read main and restart the worker. Each main corresponds to one round.
The two lock passes are reduced to the final acquire and recheck. Applying
is atomic here. Git, write recovery, SQLite durability and callbacks are out
of scope. Run with Python 3.10 or newer.
"""

from collections import deque
from graphlib import TopologicalSorter
from typing import NamedTuple


class Plan(NamedTuple):
    round: int
    poke: int


class State(NamedTuple):
    tip: int = 1
    target: int = 1
    checked: int = 0
    base: int = 0
    waiting: bool = False
    latest: int = 0
    pending: int = 0
    observed: int = 0
    local_change: bool = False
    holder: str = "before"
    phase: str = "idle"
    plan: Plan | None = None
    calibrated: bool = False

    @property
    def free(self):
        return self.holder != "holding" and self.phase not in ("locked", "applied")

    @property
    def snapshot(self):
        return Plan(self.target, self.pending)

    def read_main(self):
        if self.target == self.tip:
            return self
        return self._replace(target=self.tip, waiting=False)

    def poke(self):
        request = self.latest + 1
        return self._replace(latest=request, pending=request, waiting=False)

    def probe(self):
        return self.poke() if self.waiting and self.free else self

    def idle(self):
        return self._replace(phase="idle", plan=None)


def transitions(state, omit):
    if state.tip == 1:
        yield "advance without notification", state._replace(tip=2)
    if state.tip != state.target and omit != "read-main":
        yield "next command reads main", state.read_main()
    if not state.local_change:
        yield "local poke", state.poke()._replace(local_change=True)

    if state.holder == "before" and state.free:
        yield "holder acquires", state._replace(holder="holding")
    elif state.holder == "holding":
        yield "holder releases", state._replace(holder="released")
    elif state.holder == "released":
        done = state._replace(holder="done")
        if omit == "release-probe":
            yield "holder exits", done
        else:
            yield "release probe", done.probe()

    if state.phase == "idle":
        if not state.waiting and (state.checked < state.target or state.pending):
            yield "plan", state._replace(phase="planned", plan=state.snapshot)
        return
    if state.phase == "interrupted":
        yield "next command calibrates", state.read_main().idle()._replace(
            waiting=False, calibrated=True
        )
        return
    if not state.calibrated:
        yield f"crash while {state.phase}", state._replace(phase="interrupted", plan=None)

    if state.phase == "planned":
        if state.free:
            yield "worker acquires", state._replace(phase="locked")
        else:
            yield "worker sees busy", state._replace(phase="busy")
    elif state.phase == "busy":
        if state.plan != state.snapshot:
            yield "discard stale wait", state.idle()
        else:
            yield "register wait", state._replace(phase="registered", waiting=True, plan=None)
    elif state.phase == "registered":
        if omit == "worker-probe":
            yield "worker exits", state.idle()
        else:
            yield "worker probe", state.idle().probe()
    elif state.phase == "locked":
        current = state.read_main()
        if state.plan != current.snapshot and omit != "plan-recheck":
            yield "discard stale plan and unlock", current.idle()
        else:
            yield "apply", current._replace(
                phase="applied", base=state.plan.round, observed=state.latest
            )
    elif state.phase == "applied":
        yield "worker releases", state._replace(phase="released")
    elif state.phase == "released":
        same_round = state.plan.round == state.target or omit == "round-condition"
        same_poke = state.plan.poke == state.pending or omit == "ack-condition"
        if same_round and same_poke:
            yield "ack", state.idle()._replace(checked=state.target, pending=0)
        else:
            yield "reject stale ack", state.idle()
    else:
        raise AssertionError(state)


def violation(state, nxt):
    if nxt.holder == "holding" and nxt.phase in ("locked", "applied"):
        return "two lock owners"
    if nxt.phase == "interrupted" and state.phase in ("locked", "applied") and not nxt.free:
        return "worker lock survived crash"
    if not state.base <= nxt.base <= nxt.tip or nxt.checked < state.checked:
        return "invalid progress"
    if nxt.base != state.base and state.phase != "locked":
        return "write without lock"
    if state.phase == "locked" and nxt.phase == "applied" and state.plan != nxt.snapshot:
        return "stale plan applied"
    if nxt.checked > nxt.base:
        return "unapplied round acknowledged"
    if not nxt.pending and nxt.observed != nxt.latest:
        return "unseen poke cleared"


def unfinished(state):
    if state.target != state.tip:
        return "main advance missed"
    if state.waiting and state.free:
        return "lost wakeup"
    if not (
        state.tip == state.checked == state.base == 2
        and state.holder == "done"
        and state.local_change
        and state.observed == state.latest
        and not state.pending
        and not state.waiting
        and state.phase == "idle"
    ):
        return "incomplete directory"


def check(omit=None):
    """Explore all interleavings. With bounded inputs any cycle is a bug.

    TopologicalSorter.prepare rejects even a retry loop with an exit, so
    checking every terminal state suffices without assuming fair scheduling.
    """
    start = State()
    seen, todo = {start}, deque([(start, ())])
    graph = TopologicalSorter()
    crash_points = set()
    completions = set()
    edges = ends = 0
    while todo:
        state, path = todo.popleft()
        moves = list(transitions(state, omit))
        if not moves:
            ends += 1
            if error := unfinished(state):
                return path + (error,), len(seen), edges, ends
            completions.add(state.calibrated)
        for label, nxt in moves:
            edges += 1
            if error := violation(state, nxt):
                return path + (label, error), len(seen), edges, ends
            if nxt.phase == "interrupted" and state.phase != "interrupted":
                crash_points.add(state.phase)
            graph.add(nxt, state)
            if nxt not in seen:
                seen.add(nxt)
                todo.append((nxt, path + (label,)))
    graph.prepare()
    if completions != {False, True} or not {"locked", "applied"} <= crash_points:
        raise AssertionError(("missing completion or crash recovery", completions, crash_points))
    return None, len(seen), edges, ends


if __name__ == "__main__":
    failure, states, edges, ends = check()
    if failure is not None:
        raise SystemExit(f"unexpected counterexample: {' -> '.join(failure)}")
    print(f"checked {states} states, {edges} transitions, {ends} terminal states")
    controls = {
        "read-main": "main advance missed",
        "release-probe": "lost wakeup",
        "worker-probe": "lost wakeup",
        "ack-condition": "unseen poke cleared",
        "round-condition": "unapplied round acknowledged",
        "plan-recheck": "stale plan applied",
    }
    for guard, expected in controls.items():
        failure, *_ = check(guard)
        if failure is None or failure[-1] != expected:
            raise SystemExit(f"expected {expected} without {guard}, got {failure}")
        print(f"omit {guard}: {' -> '.join(failure)}")
