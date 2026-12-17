#!/usr/bin/env python3
"""Real aigit parallel-engine benchmark on independent Git worktrees."""
from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import subprocess
import tempfile
import threading
import time
from pathlib import Path

AIGIT = os.environ.get("AIGIT", "target/release/aigit")
SIZES = (1, 8, 16, 32, 64, 128)


def run(command: list[str], cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(command, cwd=cwd, env=environment(), text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if result.returncode:
        raise RuntimeError(f"{command} failed with {result.returncode}: {result.stderr[-1000:]}")
    return result


def environment() -> dict[str, str]:
    env = os.environ.copy()
    binary_dir = str(Path(AIGIT).resolve().parent)
    env["PATH"] = binary_dir + os.pathsep + env.get("PATH", "")
    return env


def phase(workers: list[tuple[Path, str, str]], action: str) -> tuple[float, list[float]]:
    barrier = threading.Barrier(len(workers))
    latency: list[float] = []
    failures: list[str] = []
    lock = threading.Lock()

    def invoke(item: tuple[Path, str, str]) -> None:
        directory, resource, owner = item
        barrier.wait()
        begin = time.perf_counter()
        command = [AIGIT, "-C", str(directory), "parallel", action, resource,
                   "--owner", owner, "--json"]
        result = subprocess.run(command, env=environment(), text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        end = time.perf_counter()
        with lock:
            latency.append((end - begin) * 1000)
            if result.returncode:
                failures.append(f"{directory} {result.stderr}")

    begin = time.perf_counter()
    threads = [threading.Thread(target=invoke, args=(item,)) for item in workers]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    wall_ms = (time.perf_counter() - begin) * 1000
    if failures:
        raise RuntimeError(failures[0])
    return wall_ms, latency


def one(size: int) -> dict[str, object]:
    root = Path(tempfile.mkdtemp(prefix=f"aigit-parallel-real-{size}-", dir="/tmp"))
    repo = root / "repo"
    repo.mkdir()
    run(["git", "init", "-q", "-b", "main"], repo)
    (repo / "seed.txt").write_text("base\n")
    run(["git", "add", "seed.txt"], repo)
    run(["git", "-c", "user.name=bench", "-c", "user.email=bench@example.invalid",
         "commit", "-qm", "base"], repo)
    run([AIGIT, "-C", str(repo), "init", "--json"])
    run([AIGIT, "-C", str(repo), "parallel", "init", "--json"])
    workers = []
    for index in range(size):
        directory = root / f"w{index:03}"
        run(["git", "worktree", "add", "-q", "--detach", str(directory), "HEAD"], repo)
        resource = f"resource-{index:03}.txt"
        (directory / resource).write_text(f"worker {index}\n")
        workers.append((directory, resource, f"owner-{index:03}"))
    claim_wall, claim_latency = phase(workers, "claim")
    publish_wall, publish_latency = phase(workers, "publish")
    view_begin = time.perf_counter()
    view = json.loads(run([AIGIT, "-C", str(repo), "parallel", "view", "--json"]).stdout)
    view_ms = (time.perf_counter() - view_begin) * 1000
    shutil.rmtree(root, ignore_errors=True)
    return {
        "size": size,
        "claim_wall_ms": claim_wall,
        "claim_throughput": size / (claim_wall / 1000),
        "claim_p50_ms": statistics.median(claim_latency),
        "claim_p95_ms": percentile(claim_latency, 0.95),
        "publish_wall_ms": publish_wall,
        "publish_throughput": size / (publish_wall / 1000),
        "publish_p50_ms": statistics.median(publish_latency),
        "publish_p95_ms": percentile(publish_latency, 0.95),
        "view_ms": view_ms,
        "resources": view["resources"],
        "owners": view["owners"],
        "conflicts": len(view["conflicts"]),
        "frontier": len(view["frontier"]),
    }


def percentile(values: list[float], fraction: float) -> float:
    values = sorted(values)
    position = (len(values) - 1) * fraction
    low = int(position)
    high = min(low + 1, len(values) - 1)
    return values[low] + (values[high] - values[low]) * (position - low)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--out", type=Path, default=Path("bench/parallel-real-results.json"))
    args = parser.parse_args()
    reports = []
    for size in SIZES:
        for round_number in range(args.rounds):
            report = one(size)
            report["round"] = round_number + 1
            reports.append(report)
            print(json.dumps(report), flush=True)
    args.out.write_text(json.dumps(reports, indent=2) + "\n")


if __name__ == "__main__":
    main()
