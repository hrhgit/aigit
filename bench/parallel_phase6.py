#!/usr/bin/env python3
"""第六阶段真实基准：一个中心波次一次接收多个目录批次。"""

from __future__ import annotations

import argparse
import json
import shutil
import statistics
import subprocess
import time
from pathlib import Path

from parallel_batch import (
    DEFAULT_AIGIT,
    HISTORY_TARGETS,
    REPO_ROOT,
    SIZES,
    make_repo,
    make_workers,
    prepare_batch,
)


class CenterStream:
    def __init__(self, repo: Path, aigit: Path, env: dict[str, str]) -> None:
        self.process = subprocess.Popen(
            [str(aigit), "-C", str(repo), "parallel", "publish-stream", "--json"],
            env=env,
            text=True,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=1,
        )
        assert self.process.stdout is not None
        ready = json.loads(self.process.stdout.readline())
        if ready.get("ready") is not True:
            raise RuntimeError(f"波次接收进程未就绪：{ready}")

    def publish_wave(self, batches: list[dict[str, object]]) -> tuple[dict[str, object], float]:
        if self.process.stdin is None or self.process.stdout is None:
            raise RuntimeError("波次接收管道不可用")
        begin = time.perf_counter()
        self.process.stdin.write(json.dumps({"batches": batches}) + "\n")
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        if not line:
            detail = self.process.stderr.read() if self.process.stderr else ""
            raise RuntimeError(f"波次接收进程提前结束：{detail[-1000:]}")
        response = json.loads(line)
        if response.get("result", {}).get("ok") is not True:
            raise RuntimeError(f"波次接收失败：{response}")
        return response["result"], (time.perf_counter() - begin) * 1000

    def close(self) -> None:
        if self.process.stdin is not None:
            self.process.stdin.close()
        self.process.wait(timeout=10)
        if self.process.stderr is not None:
            detail = self.process.stderr.read()
            if detail:
                raise RuntimeError(f"波次接收进程报错：{detail[-1000:]}")


class ViewStream:
    def __init__(self, repo: Path, aigit: Path, env: dict[str, str]) -> None:
        self.process = subprocess.Popen(
            [str(aigit), "-C", str(repo), "parallel", "view-stream", "--json"],
            env=env,
            text=True,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=1,
        )
        assert self.process.stdout is not None
        ready = json.loads(self.process.stdout.readline())
        if ready.get("ready") is not True:
            raise RuntimeError(f"视图进程未就绪：{ready}")

    def view(self) -> tuple[dict[str, object], float]:
        if self.process.stdin is None or self.process.stdout is None:
            raise RuntimeError("视图管道不可用")
        begin = time.perf_counter()
        self.process.stdin.write('{"id":"view"}\n')
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError("视图进程提前结束")
        response = json.loads(line)
        if response.get("result", {}).get("ok") is not True:
            raise RuntimeError(f"视图失败：{response}")
        return response["result"], (time.perf_counter() - begin) * 1000

    def close(self) -> None:
        if self.process.stdin is not None:
            self.process.stdin.close()
        self.process.wait(timeout=10)
        if self.process.stderr is not None:
            detail = self.process.stderr.read()
            if detail:
                raise RuntimeError(f"视图进程报错：{detail[-1000:]}")


def wave_batches(workers: list[tuple[Path, str]], wave: int, batch_size: int) -> list[dict[str, object]]:
    batches = []
    for index, (directory, owner) in enumerate(workers):
        batches.append(
            {
                "id": str(index),
                "cwd": str(directory),
                "owner": owner,
                "resources": prepare_batch(directory, index, wave, batch_size),
            }
        )
    return batches


def run_concurrency(size: int, rounds: int, batch_size: int, aigit: Path) -> list[dict[str, object]]:
    reports = []
    for round_number in range(1, rounds + 1):
        root, repo, env = make_repo(f"aigit-parallel-phase6-{size}-", aigit)
        stream: CenterStream | None = None
        views: ViewStream | None = None
        try:
            workers = make_workers(root, repo, env, size, aigit)
            begin = time.perf_counter()
            stream = CenterStream(repo, aigit, env)
            launch_ms = (time.perf_counter() - begin) * 1000
            initial, initial_ms = stream.publish_wave(wave_batches(workers, 0, batch_size))
            views = ViewStream(repo, aigit, env)
            first_view, first_view_ms = views.view()
            incremental, incremental_ms = stream.publish_wave(wave_batches(workers, 1, batch_size))
            incremental_view, incremental_view_ms = views.view()
            report = {
                "size": size,
                "round": round_number,
                "batch_size": batch_size,
                "stream_launch_ms": launch_ms,
                "initial": {
                    "batches": size,
                    "resources": size * batch_size,
                    "wall_ms": initial_ms,
                    "batch_throughput": size / (initial_ms / 1000),
                    "resource_throughput": size * batch_size / (initial_ms / 1000),
                    "batch_p95_ms": initial_ms,
                    "wave_completion_ms": initial_ms,
                    "changes": len(initial["changes"]),
                },
                "incremental": {
                    "batches": size,
                    "resources": size * batch_size,
                    "wall_ms": incremental_ms,
                    "batch_throughput": size / (incremental_ms / 1000),
                    "resource_throughput": size * batch_size / (incremental_ms / 1000),
                    "batch_p95_ms": incremental_ms,
                    "wave_completion_ms": incremental_ms,
                    "changes": len(incremental["changes"]),
                },
                "first_view_ms": first_view_ms,
                "first_view_frontier": len(first_view["frontier"]),
                "first_view_resources": first_view["resources"],
                "incremental_view_ms": incremental_view_ms,
                "incremental_view_frontier": len(incremental_view["frontier"]),
                "incremental_view_resources": incremental_view["resources"],
                "incremental_view_conflicts": len(incremental_view["conflicts"]),
            }
            reports.append(report)
            print(json.dumps(report, ensure_ascii=False), flush=True)
        finally:
            if views is not None:
                views.close()
            if stream is not None:
                stream.close()
            shutil.rmtree(root, ignore_errors=True)
    return reports


def run_history(batch_size: int, targets: tuple[int, ...], aigit: Path) -> list[dict[str, object]]:
    root, repo, env = make_repo("aigit-parallel-phase6-history-", aigit)
    stream: CenterStream | None = None
    views: ViewStream | None = None
    try:
        stream = CenterStream(repo, aigit, env)
        views = ViewStream(repo, aigit, env)
        records = []
        for frontier in range(1, max(targets) + 1):
            result, _ = stream.publish_wave(
                [{
                    "cwd": str(repo),
                    "owner": "history-owner",
                    "resources": prepare_batch(repo, 0, frontier, batch_size),
                }]
            )
            if frontier not in targets:
                continue
            view, view_ms = views.view()
            steady, steady_ms = views.view()
            records.append({
                "target_frontier": frontier,
                "frontier": len(view["frontier"]),
                "operations": frontier * batch_size,
                "resources": view["resources"],
                "view_ms": view_ms,
                "steady_view_ms": steady_ms,
                "steady_frontier": len(steady["frontier"]),
                "changes": len(result["changes"]),
            })
            print(json.dumps({"history": records[-1]}, ensure_ascii=False), flush=True)
        return records
    finally:
        if views is not None:
            views.close()
        if stream is not None:
            stream.close()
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
        "wave_completion_ms_median": statistics.median(item["wave_completion_ms"] for item in initial),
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
    parser.add_argument("--out", type=Path, default=Path("bench/parallel-phase6-results.json"))
    parser.add_argument("--aigit", type=Path, default=DEFAULT_AIGIT)
    args = parser.parse_args()
    aigit = args.aigit if args.aigit.is_absolute() else (REPO_ROOT / args.aigit).resolve()
    concurrency = {
        str(size): run_concurrency(size, args.rounds, args.batch_size, aigit) for size in SIZES
    }
    result = {
        "schema": "parallel-phase6-v1",
        "aigit": str(aigit),
        "batch_size": args.batch_size,
        "rounds": args.rounds,
        "mode": "center-wave",
        "concurrency": concurrency,
        "summary": [aggregate(reports) for reports in concurrency.values()],
        "history_growth": run_history(args.batch_size, HISTORY_TARGETS, aigit),
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps({"ok": True, "out": str(args.out)}))


if __name__ == "__main__":
    main()
