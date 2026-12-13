"""Finite design check. Run with Python 3.10+ from any directory."""

from collections import deque
from typing import NamedTuple


class State(NamedTuple):
    tip: int = 1            # second advance has no notification
    target: int = 1         # here each distinct main has one round
    checked: int = 0
    base: int = 0
    lock: int = 0           # held, released, release-side check finished
    waiting: bool = False
    local_change: bool = False
    latest: int = 0         # strictly fresh local request number
    pending: int = 0        # zero means absent
    observed: int = 0
    phase: str = "idle"
    claimed: tuple[int, int] = (0, 0)
    crashed: bool = False


def poke(s):
    return s._replace(latest=s.latest + 1, pending=s.latest + 1, waiting=False)


def probe(s):
    return poke(s) if s.waiting and s.lock else s


def transitions(s, omit):
    # One main advance, one other local trigger, one lock holder.
    if s.tip == 1:
        yield "advance without notification", s._replace(tip=2)
    if s.tip != s.target and omit != "refresh":
        yield "next command reads main", s._replace(target=s.tip)
    if not s.local_change:
        yield "local trigger", poke(s._replace(local_change=True))
    if s.lock == 0:
        yield "unlock", s._replace(lock=1)
    if s.lock == 1:
        unlocked = s._replace(lock=2)
        yield "holder exits", unlocked if omit == "exit" else probe(unlocked)

    if s.phase == "idle" and (s.checked < s.target or s.pending):
        yield "claim", s._replace(phase="claimed", claimed=(s.target, s.pending))
    if s.phase == "claimed":
        if not s.lock:
            yield "lock busy", s._replace(phase="busy")
        else:
            yield "inspect and apply", s._replace(
                phase="applied", base=s.tip, observed=s.latest
            )
    if s.phase in ("busy", "applied"):
        generation, ticket = s.claimed
        same = ticket == s.pending or omit == "ticket"
        yield "acknowledge", s._replace(
            checked=s.target if omit == "round" else generation,
            pending=0 if same else s.pending,
            waiting=(s.phase == "busy") if same else s.waiting,
            phase="probe" if s.phase == "busy" else "idle",
            claimed=(0, 0),
        )
    if s.phase == "probe":
        idle = s._replace(phase="idle")
        yield "worker rechecks", idle if omit == "probe" else probe(idle)
    if not s.crashed and s.phase in ("claimed", "busy", "applied"):
        yield "crash before ack", s._replace(phase="orphan", crashed=True)
    if s.phase == "orphan" and omit != "reclaim":
        yield "next command reclaims free slot", s._replace(
            phase="idle", claimed=(0, 0)
        )


def settled(s):
    return (
        s.tip == s.target == s.checked == s.base == 2
        and s.lock == 2 and s.local_change and s.observed == s.latest
        and not s.pending and not s.waiting and s.phase == "idle"
    )


def check(omit):
    start = State()
    seen, todo = {start}, deque([(start, ())])
    edges = ends = 0
    while todo:
        s, path = todo.popleft()
        moves = list(transitions(s, omit))
        if not moves:
            ends += 1
            if not settled(s):
                return path
        for label, nxt in moves:
            edges += 1
            if nxt.base < s.base or nxt.base > nxt.tip:
                raise AssertionError((s, label, nxt))
            if nxt not in seen:
                seen.add(nxt)
                todo.append((nxt, path + (label,)))
    if not ends:
        raise AssertionError("no terminal states")
    print(f"checked {len(seen)} states, {edges} transitions, {ends} terminal states")
    return None


if __name__ == "__main__":
    failure = check(None)
    if failure is not None:
        raise SystemExit(f"unexpected counterexample: {failure}")
    for guard in ("refresh", "ticket", "round", "probe", "exit", "reclaim"):
        counterexample = check(guard)
        if counterexample is None:
            raise SystemExit(f"missing negative control: {guard}")
        print(f"omit {guard}: {' -> '.join(counterexample)}")
