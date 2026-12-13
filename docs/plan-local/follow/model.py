"""Small finite check for independent directory follow scheduling.

Run with Python 3.10 or newer.  The model deliberately has no persistent
worker claim.  A crashed attempt disappears and the directory remains due.
"""

from collections import deque
from typing import NamedTuple


class State(NamedTuple):
    tip: int = 1
    target: int = 1
    checked: int = 0
    base: int = 0
    lock: int = 0                 # free, held, released-but-not-rechecked
    waiting: bool = False
    local_change: bool = False
    latest: int = 0
    pending: int = 0
    observed: int = 0
    phase: str = "idle"           # idle, planned, busy, applied
    plan_target: int = 0
    plan_poke: int = 0
    crashed: bool = False


def poke(state):
    request = state.latest + 1
    return state._replace(
        latest=request,
        pending=request,
        waiting=False,
        local_change=True,
    )


def release_probe(state):
    if state.waiting and state.lock == 2:
        return state._replace(pending=max(state.pending, state.latest + 1), waiting=False)
    return state


def transitions(state, omit):
    if state.tip == 1:
        yield "advance without notification", state._replace(tip=2)
    if state.tip != state.target and omit != "read-main":
        yield "next command reads main", state._replace(target=state.tip)
    if not state.local_change:
        yield "local trigger", poke(state)
    if state.lock == 0:
        yield "take directory lock", state._replace(lock=1)
    if state.lock == 1:
        released = state._replace(lock=2)
        yield "holder exits", released if omit == "release-probe" else release_probe(released)
    if state.phase == "idle" and (state.checked < state.target or state.pending):
        yield "plan from snapshot", state._replace(
            phase="planned",
            plan_target=state.target,
            plan_poke=state.pending,
        )
    if state.phase == "planned":
        if state.lock != 1:
            yield "directory lock busy", state._replace(
                phase="busy",
                waiting=True,
                crashed=False,
            )
        else:
            yield "recheck and apply", state._replace(
                phase="applied",
                base=state.tip,
                observed=state.latest,
                crashed=False,
            )
    if state.phase == "busy":
        yield "record wait", state._replace(phase="idle")
    if state.phase == "applied":
        same_poke = state.plan_poke == state.pending or omit == "ack-condition"
        checked = max(state.checked, state.plan_target)
        yield "conditional settle", state._replace(
            checked=checked,
            pending=0 if same_poke else state.pending,
            waiting=False if same_poke else state.waiting,
            phase="idle",
            plan_target=0,
            plan_poke=0,
        )
    if not state.crashed and state.phase in ("planned", "busy", "applied"):
        yield "crash", state._replace(
            phase="idle",
            crashed=True,
            plan_target=0,
            plan_poke=0,
        )


def settled(state):
    return (
        state.tip == state.target == state.checked == state.base == 2
        and state.lock == 2
        and state.local_change
        and state.observed == state.latest
        and not state.pending
        and not state.waiting
        and state.phase == "idle"
    )


def check(omit):
    start = State()
    seen, todo = {start}, deque([(start, ())])
    edges = ends = 0
    while todo:
        state, path = todo.popleft()
        moves = list(transitions(state, omit))
        if not moves:
            ends += 1
            if not settled(state):
                return path, len(seen), edges, ends
        for label, nxt in moves:
            edges += 1
            if nxt.base < state.base or nxt.base > nxt.tip:
                raise AssertionError((state, label, nxt))
            if nxt not in seen:
                seen.add(nxt)
                todo.append((nxt, path + (label,)))
    if not ends:
        raise AssertionError("no terminal states")
    return None, len(seen), edges, ends


if __name__ == "__main__":
    failure, states, edges, ends = check(None)
    print(f"checked {states} states, {edges} transitions, {ends} terminal states")
    if failure is not None:
        raise SystemExit(f"unexpected counterexample: {' -> '.join(failure)}")
    for guard in ("read-main", "ack-condition"):
        failure, *_ = check(guard)
        if failure is None:
            raise SystemExit(f"missing negative control: {guard}")
        print(f"omit {guard}: {' -> '.join(failure)}")
