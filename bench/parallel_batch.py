#!/usr/bin/env python3
"""真实 aigit 的批量接收和增量视图基准。"""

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


REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_AIGIT = REPO_ROOT / "target" / "release" / "aigit"
SIZES = (1, 8, 16, 32, 64, 128)
HISTORY_TARGETS = (1, 8, 32, 128, 512)


def environment(aigit: Path) -> dict[str, str]:
    env = os.environ.copy()
    env["PATH"] = str(aigit.parent) + os.pathsep + env.get("PATH", "")
    env["GIT_TERMINAL_PROMPT"] = "0"
    return env


def run(
    command: list[str],
    env: dict[str, str],
    cwd: Path | None = None,
) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(
        command,
        cwd=cwd,
        env=env,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    if result.returncode:
        detail = result.stderr[-2000:] or result.stdout[-2000:]
        raise RuntimeError(f"{command} failed with {result.returncode}: {detail}")
    return result


def percentile(values: list[float], fraction: float) -> float:
    ordered = sorted(values)
    position = (len(ordered) - 1) * fraction
    low = int(position)
    high = min(low + 1, len(ordered) - 1)
    return ordered[low] + (ordered[high] - ordered[low]) * (position - low)


def make_repo(prefix: str, aigit: Path) -> tuple[Path, Path, dict[str, str]]:
    root = Path(tempfile.mkdtemp(prefix=prefix, dir="/tmp"))
    repo = root / "repo"
    repo.mkdir()
    env = environment(aigit)
    run(["git", "init", "-q", "-b", "main"], env, repo)
    (repo / "seed.txt").write_text("base\n")
    run(["git", "add", "seed.txt"], env, repo)
    run(
        [
            "git",
            "-c",
            "user.name=parallel-bench",
            "-c",
            "user.email=parallel-bench@example.invalid",
            "commit",
            "-qm",
            "base",
        ],
        env,
        repo,
    )
    run([str(aigit), "-C", str(repo), "init", "--json"], env)
    run([str(aigit), "-C", str(repo), "parallel", "init", "--json"], env)
    return root, repo, env


def make_workers(
    root: Path,
    repo: Path,
    env: dict[str, str],
    count: int,
    aigit: Path,
) -> list[tuple[Path, str]]:
    workers: list[tuple[Path, str]] = []
    for index in range(count):
        directory = root / f"w{index:03}"
        run(["git", "worktree", "add", "-q", "--detach", str(directory), "HEAD"], env, repo)
        workers.append((directory, f"owner-{index:03}"))
    return workers


def prepare_batch(directory: Path, worker: int, wave: int, batch_size: int) -> list[str]:
    paths: list[str] = []
    batch_directory = directory / "payload" / f"wave-{wave:04}"
    batch_directory.mkdir(parents=True, exist_ok=True)
    for index in range(batch_size):
        path = batch_directory / f"worker-{worker:03}-resource-{index:03}.txt"
        path.write_text(f"worker={worker}\nwave={wave}\nresource={index}\n")
        paths.append(str(path.relative_to(directory)))
    return paths


def publish_wave(
    workers: list[tuple[Path, str]],
    aigit: Path,
    env: dict[str, str],
    wave: int,
    batch_size: int,
) -> dict[str, object]:
    barrier = threading.Barrier(len(workers))
    latencies: list[float] = []
    failures: list[str] = []
    records: list[dict[str, object]] = []
    lock = threading.Lock()

    def invoke(worker: int, directory: Path, owner: str) -> None:
        resources = prepare_batch(directory, worker, wave, batch_size)
        command = [
            str(aigit),
            "-C",
            str(directory),
            "parallel",
            "publish-batch",
            *resources,
            "--owner",
            owner,
            "--json",
        ]
        barrier.wait()
        begin = time.perf_counter()
        result = subprocess.run(
            command,
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        elapsed_ms = (time.perf_counter() - begin) * 1000
        with lock:
            latencies.append(elapsed_ms)
            if result.returncode:
                failures.append(f"worker={worker}: {result.stderr[-2000:]}")
            else:
                records.append(json.loads(result.stdout))

    begin = time.perf_counter()
    threads = [
        threading.Thread(target=invoke, args=(index, directory, owner))
        for index, (directory, owner) in enumerate(workers)
    ]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    wall_ms = (time.perf_counter() - begin) * 1000
    if failures:
        raise RuntimeError(failures[0])
    if len(records) != len(workers):
        raise RuntimeError(f"批量接收结果数量不对：{len(records)} != {len(workers)}")
    return {
        "wave": wave,
        "batches": len(workers),
        "batch_size": batch_size,
        "resources": len(workers) * batch_size,
        "wall_ms": wall_ms,
        "batch_throughput": len(workers) / (wall_ms / 1000),
        "resource_throughput": len(workers) * batch_size / (wall_ms / 1000),
        "batch_p50_ms": statistics.median(latencies),
        "batch_p95_ms": percentile(latencies, 0.95),
        "batch_max_ms": max(latencies),
    }


def measure_view(repo: Path, aigit: Path, env: dict[str, str]) -> tuple[float, dict[str, object]]:
    begin = time.perf_counter()
    output = run([str(aigit), "-C", str(repo), "parallel", "view", "--json"], env)
    elapsed_ms = (time.perf_counter() - begin) * 1000
    return elapsed_ms, json.loads(output.stdout)


def run_concurrency(size: int, rounds: int, batch_size: int, aigit: Path) -> list[dict[str, object]]:
    reports: list[dict[str, object]] = []
    for round_number in range(1, rounds + 1):
        root, repo, env = make_repo(f"aigit-parallel-batch-{size}-", aigit)
        try:
            workers = make_workers(root, repo, env, size, aigit)
            initial = publish_wave(workers, aigit, env, 0, batch_size)
            first_view_ms, first_view = measure_view(repo, aigit, env)
            incremental = publish_wave(workers, aigit, env, 1, batch_size)
            incremental_view_ms, incremental_view = measure_view(repo, aigit, env)
            reports.append(
                {
                    "size": size,
                    "round": round_number,
                    "batch_size": batch_size,
                    "initial": initial,
                    "incremental": incremental,
                    "first_view_ms": first_view_ms,
                    "first_view_frontier": len(first_view["frontier"]),
                    "first_view_resources": first_view["resources"],
                    "incremental_view_ms": incremental_view_ms,
                    "incremental_view_frontier": len(incremental_view["frontier"]),
                    "incremental_view_resources": incremental_view["resources"],
                    "incremental_view_conflicts": len(incremental_view["conflicts"]),
                }
            )
            print(json.dumps(reports[-1], ensure_ascii=False), flush=True)
        finally:
            shutil.rmtree(root, ignore_errors=True)
    return reports


def run_history(batch_size: int, targets: tuple[int, ...], aigit: Path) -> list[dict[str, object]]:
    root, repo, env = make_repo("aigit-parallel-history-", aigit)
    try:
        owner = "history-owner"
        records: list[dict[str, object]] = []
        for frontier in range(1, max(targets) + 1):
            resources = prepare_batch(repo, 0, frontier, batch_size)
            run(
                [
                    str(aigit),
                    "-C",
                    str(repo),
                    "parallel",
                    "publish-batch",
                    *resources,
                    "--owner",
                    owner,
                    "--json",
                ],
                env,
            )
            if frontier not in targets:
                continue
            view_ms, view = measure_view(repo, aigit, env)
            steady_ms, steady = measure_view(repo, aigit, env)
            records.append(
                {
                    "target_frontier": frontier,
                    "frontier": len(view["frontier"]),
                    "operations": frontier * batch_size,
                    "resources": view["resources"],
                    "view_ms": view_ms,
                    "steady_view_ms": steady_ms,
                    "steady_frontier": len(steady["frontier"]),
                }
            )
            print(json.dumps({"history": records[-1]}, ensure_ascii=False), flush=True)
        return records
    finally:
        shutil.rmtree(root, ignore_errors=True)


def aggregate(reports: list[dict[str, object]]) -> dict[str, object]:
    initial = [report["initial"] for report in reports]
    incremental = [report["incremental"] for report in reports]
    return {
        "size": reports[0]["size"],
        "rounds": len(reports),
        "batch_throughput_median": statistics.median(item["batch_throughput"] for item in initial),
        "resource_throughput_median": statistics.median(item["resource_throughput"] for item in initial),
        "batch_p95_ms_median": statistics.median(item["batch_p95_ms"] for item in initial),
        "incremental_batch_throughput_median": statistics.median(
            item["batch_throughput"] for item in incremental
        ),
        "first_view_ms_median": statistics.median(report["first_view_ms"] for report in reports),
        "incremental_view_ms_median": statistics.median(
            report["incremental_view_ms"] for report in reports
        ),
    }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--batch-size", type=int, default=8)
    parser.add_argument("--out", type=Path, default=Path("bench/parallel-batch-results.json"))
    parser.add_argument("--aigit", type=Path, default=DEFAULT_AIGIT)
    args = parser.parse_args()
    if args.rounds < 1 or args.batch_size < 1:
        raise SystemExit("--rounds 和 --batch-size 必须大于 0")
    aigit = args.aigit if args.aigit.is_absolute() else (REPO_ROOT / args.aigit).resolve()
    if not aigit.exists():
        raise SystemExit(f"找不到 aigit：{aigit}")

    concurrency: dict[str, list[dict[str, object]]] = {}
    for size in SIZES:
        concurrency[str(size)] = run_concurrency(size, args.rounds, args.batch_size, aigit)
    history = run_history(args.batch_size, HISTORY_TARGETS, aigit)
    summary = [aggregate(reports) for reports in concurrency.values()]
    result = {
        "schema": "parallel-batch-v1",
        "aigit": str(aigit),
        "batch_size": args.batch_size,
        "rounds": args.rounds,
        "concurrency": concurrency,
        "summary": summary,
        "history_growth": history,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps({"ok": True, "out": str(args.out), "history_points": len(history)}))


if __name__ == "__main__":
    main()
