#!/usr/bin/env python3
"""Small model check for sharded append and view materialization.

This is a model experiment. It does not measure the production aigit binary.
The delay represents work performed while a store partition is busy.
"""

from __future__ import annotations

import argparse
import json
import sys
import threading
import time
from dataclasses import dataclass
from pathlib import Path


SCRIPT_DIR = str(Path(__file__).resolve().parent)
if sys.path and sys.path[0] == SCRIPT_DIR:
    sys.path.pop(0)

from concurrent.futures import ThreadPoolExecutor


@dataclass(frozen=True)
class Operation:
    change: str
    resource: str
    value: str


class GlobalSerialStore:
    def __init__(self, delay_us: int) -> None:
        self._delay = delay_us / 1_000_000
        self._lock = threading.Lock()
        self.operations: list[Operation] = []

    def submit(self, operation: Operation) -> None:
        with self._lock:
            time.sleep(self._delay)
            self.operations.append(operation)


class ShardedStore:
    def __init__(self, shards: int, delay_us: int) -> None:
        self._delay = delay_us / 1_000_000
        self._locks = [threading.Lock() for _ in range(shards)]
        self._operations: list[list[Operation]] = [[] for _ in range(shards)]
        self._shards = shards

    def _shard(self, resource: str) -> int:
        return hash(resource) % self._shards

    def submit(self, operation: Operation) -> None:
        shard = self._shard(operation.resource)
        with self._locks[shard]:
            time.sleep(self._delay)
            self._operations[shard].append(operation)

    @property
    def operations(self) -> list[Operation]:
        return [operation for shard in self._operations for operation in shard]

    def materialize(self, workers: int) -> tuple[dict[str, str], list[str]]:
        def materialize_shard(operations: list[Operation]) -> tuple[dict[str, str], list[str]]:
            values: dict[str, set[str]] = {}
            for operation in operations:
                values.setdefault(operation.resource, set()).add(operation.value)
            view = {resource: next(iter(values)) for resource, values in values.items() if len(values) == 1}
            conflicts = [resource for resource, values in values.items() if len(values) > 1]
            return view, conflicts

        with ThreadPoolExecutor(max_workers=workers) as pool:
            parts = list(pool.map(materialize_shard, self._operations))
        view: dict[str, str] = {}
        conflicts: list[str] = []
        for part_view, part_conflicts in parts:
            view.update(part_view)
            conflicts.extend(part_conflicts)
        return view, sorted(conflicts)


def run_submission(store: object, count: int, rounds: int) -> float:
    start = time.perf_counter()
    for round_no in range(rounds):
        with ThreadPoolExecutor(max_workers=count) as pool:
            operations = [
                Operation(
                    change=f"c-{round_no}-{index}",
                    resource=f"file-{round_no}-{index}",
                    value=f"value-{round_no}-{index}",
                )
                for index in range(count)
            ]
            list(pool.map(store.submit, operations))
    return count * rounds / (time.perf_counter() - start)


def check_conflict_retention() -> dict[str, object]:
    store = ShardedStore(shards=8, delay_us=0)
    operations = [
        Operation("a", "same-file", "from-a"),
        Operation("b", "same-file", "from-b"),
    ]
    with ThreadPoolExecutor(max_workers=2) as pool:
        list(pool.map(store.submit, operations))
    view, conflicts = store.materialize(workers=8)
    return {
        "accepted": len(store.operations),
        "view": view,
        "conflicts": conflicts,
        "both_changes_present": len(store.operations) == 2,
    }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--counts", default="1,8,16,32,64,128")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--delay-us", type=int, default=250)
    args = parser.parse_args()
    rows = []
    for count in (int(item) for item in args.counts.split(",")):
        serial = run_submission(GlobalSerialStore(args.delay_us), count, args.rounds)
        sharded = ShardedStore(shards=max(8, count), delay_us=args.delay_us)
        parallel = run_submission(sharded, count, args.rounds)
        rows.append({"count": count, "global": serial, "sharded": parallel})
    print(json.dumps({"model": "sharded-append", "rows": rows, "conflict": check_conflict_retention()}, indent=2))


if __name__ == "__main__":
    main()
