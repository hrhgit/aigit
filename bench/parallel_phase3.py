#!/usr/bin/env python3
"""第三阶段真实 aigit 基准：流式接收、批次对象包和分片状态视图。"""

from __future__ import annotations

import argparse
import json
import shutil
import statistics
import subprocess
import threading
import time
from pathlib import Path

from parallel_batch import (
    DEFAULT_AIGIT,
    HISTORY_TARGETS,
    REPO_ROOT,
    SIZES,
    make_repo,
    make_workers,
    measure_view,
    percentile,
    prepare_batch,
)


class StreamWorker:
    def __init__(self, command: list[str], env: dict[str, str]) -> None:
        self.process = subprocess.Popen(
            command,
            env=env,
            text=True,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=1,
        )

    def ready(self) -> dict[str, object]:
        assert self.process.stdout is not None
        line = self.process.stdout.readline()
        if not line:
            detail = self.process.stderr.read() if self.process.stderr else ""
            raise RuntimeError(f"流式接收进程未就绪：{detail[-1000:]}")
        return json.loads(line)

    def publish(self, resources: list[str]) -> dict[str, object]:
        if self.process.stdin is None or self.process.stdout is None:
            raise RuntimeError("流式接收进程管道不可用")
        self.process.stdin.write(json.dumps({"resources": resources}) + "\n")
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError("流式接收进程提前结束")
        return json.loads(line)

    def publish_many(self, requests: list[dict[str, object]]) -> tuple[list[dict[str, object]], list[float], float]:
        if self.process.stdin is None or self.process.stdout is None:
            raise RuntimeError("流式接收进程管道不可用")
        sent: dict[str, float] = {}
        begin = time.perf_counter()
        with threading.Lock():
            for index, request in enumerate(requests):
                request = dict(request)
                request["id"] = str(index)
                sent[str(index)] = time.perf_counter()
                self.process.stdin.write(json.dumps(request) + "\n")
            self.process.stdin.flush()
        records_by_id: dict[str, dict[str, object]] = {}
        latencies: list[float] = []
        for _ in requests:
            line = self.process.stdout.readline()
            if not line:
                raise RuntimeError("流式接收进程提前结束")
            response = json.loads(line)
            if response.get("result") is not None:
                record = response["result"]
            else:
                record = response
            if response.get("ok") is False:
                raise RuntimeError(f"流式批次失败：{response}")
            records_by_id[str(response["id"])] = record
            latencies.append((time.perf_counter() - sent[str(response["id"])]) * 1000)
        records = [records_by_id[str(index)] for index in range(len(requests))]
        return records, latencies, (time.perf_counter() - begin) * 1000

    def close(self) -> None:
        if self.process.stdin is not None:
            self.process.stdin.close()
        try:
            self.process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        if self.process.stderr is not None:
            detail = self.process.stderr.read()
            if detail:
                raise RuntimeError(f"流式接收进程报错：{detail[-1000:]}")


def start_streams(
    workers: list[tuple[Path, str]],
    aigit: Path,
    env: dict[str, str],
) -> tuple[list[StreamWorker], float]:
    streams: list[StreamWorker | None] = [None] * len(workers)
    failures: list[str] = []
    lock = threading.Lock()
    begin = time.perf_counter()

    def start(index: int, directory: Path, owner: str) -> None:
        command = [
            str(aigit),
            "-C",
            str(directory),
            "parallel",
            "publish-stream",
            "--owner",
            owner,
            "--json",
        ]
        try:
            stream = StreamWorker(command, env)
            ready = stream.ready()
            if ready.get("ready") is not True:
                raise RuntimeError(f"无效就绪响应：{ready}")
            streams[index] = stream
        except Exception as error:
            with lock:
                failures.append(f"worker={index}: {error}")

    threads = [
        threading.Thread(target=start, args=(index, directory, owner))
        for index, (directory, owner) in enumerate(workers)
    ]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    if failures:
        for stream in streams:
            if stream is not None:
                stream.close()
        raise RuntimeError(failures[0])
    return [stream for stream in streams if stream is not None], (time.perf_counter() - begin) * 1000


def publish_stream_wave(
    workers: list[tuple[Path, str]],
    streams: list[StreamWorker],
    wave: int,
    batch_size: int,
) -> dict[str, object]:
    requests = [
        prepare_batch(directory, index, wave, batch_size)
        for index, (directory, _) in enumerate(workers)
    ]
    if len(streams) == 1:
        requests = [
            {
                "cwd": str(directory),
                "owner": owner,
                "resources": paths,
            }
            for (directory, owner), paths in zip(workers, requests)
        ]
        records, latencies, wall_ms = streams[0].publish_many(requests)
        if len(records) != len(workers):
            raise RuntimeError(f"流式批量结果数量不对：{len(records)} != {len(workers)}")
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

    barrier = threading.Barrier(len(streams))
    latencies: list[float] = []
    failures: list[str] = []
    records: list[dict[str, object]] = []
    lock = threading.Lock()

    def invoke(index: int, stream: StreamWorker) -> None:
        barrier.wait()
        begin = time.perf_counter()
        try:
            record = stream.publish(requests[index])
            elapsed_ms = (time.perf_counter() - begin) * 1000
            with lock:
                latencies.append(elapsed_ms)
                records.append(record)
        except Exception as error:
            with lock:
                failures.append(f"worker={index}: {error}")

    begin = time.perf_counter()
    threads = [threading.Thread(target=invoke, args=(index, stream)) for index, stream in enumerate(streams)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    wall_ms = (time.perf_counter() - begin) * 1000
    if failures:
        raise RuntimeError(failures[0])
    if len(records) != len(streams):
        raise RuntimeError(f"流式批量结果数量不对：{len(records)} != {len(streams)}")
    return {
        "wave": wave,
        "batches": len(streams),
        "batch_size": batch_size,
        "resources": len(streams) * batch_size,
        "wall_ms": wall_ms,
        "batch_throughput": len(streams) / (wall_ms / 1000),
        "resource_throughput": len(streams) * batch_size / (wall_ms / 1000),
        "batch_p50_ms": statistics.median(latencies),
        "batch_p95_ms": percentile(latencies, 0.95),
        "batch_max_ms": max(latencies),
    }


def run_concurrency(size: int, rounds: int, batch_size: int, aigit: Path) -> list[dict[str, object]]:
    reports: list[dict[str, object]] = []
    for round_number in range(1, rounds + 1):
        root, repo, env = make_repo(f"aigit-parallel-phase3-{size}-", aigit)
        streams: list[StreamWorker] = []
        try:
            workers = make_workers(root, repo, env, size, aigit)
            streams, launch_ms = start_streams([(repo, "shared")], aigit, env)
            initial = publish_stream_wave(workers, streams, 0, batch_size)
            first_view_ms, first_view = measure_view(repo, aigit, env)
            incremental = publish_stream_wave(workers, streams, 1, batch_size)
            incremental_view_ms, incremental_view = measure_view(repo, aigit, env)
            report = {
                "size": size,
                "round": round_number,
                "batch_size": batch_size,
                "stream_launch_ms": launch_ms,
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
            reports.append(report)
            print(json.dumps(report, ensure_ascii=False), flush=True)
        finally:
            for stream in streams:
                stream.close()
            shutil.rmtree(root, ignore_errors=True)
    return reports


def run_history(batch_size: int, targets: tuple[int, ...], aigit: Path) -> list[dict[str, object]]:
    root, repo, env = make_repo("aigit-parallel-phase3-history-", aigit)
    stream: StreamWorker | None = None
    try:
        stream, launch_ms = start_streams([(repo, "history-owner")], aigit, env)
        one = stream[0]
        records: list[dict[str, object]] = []
        for frontier in range(1, max(targets) + 1):
            resources = prepare_batch(repo, 0, frontier, batch_size)
            one.publish(resources)
            if frontier not in targets:
                continue
            view_ms, view = measure_view(repo, aigit, env)
            steady_ms, steady = measure_view(repo, aigit, env)
            record = {
                "target_frontier": frontier,
                "frontier": len(view["frontier"]),
                "operations": frontier * batch_size,
                "resources": view["resources"],
                "view_ms": view_ms,
                "steady_view_ms": steady_ms,
                "steady_frontier": len(steady["frontier"]),
            }
            records.append(record)
            print(json.dumps({"history": record}, ensure_ascii=False), flush=True)
        return [{"stream_launch_ms": launch_ms, **record} for record in records]
    finally:
        if stream:
            stream[0].close()
        shutil.rmtree(root, ignore_errors=True)


def aggregate(reports: list[dict[str, object]]) -> dict[str, object]:
    initial = [report["initial"] for report in reports]
    incremental = [report["incremental"] for report in reports]
    return {
        "size": reports[0]["size"],
        "rounds": len(reports),
        "stream_launch_ms_median": statistics.median(report["stream_launch_ms"] for report in reports),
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
    parser.add_argument("--out", type=Path, default=Path("bench/parallel-phase3-results.json"))
    parser.add_argument("--aigit", type=Path, default=DEFAULT_AIGIT)
    args = parser.parse_args()
    if args.rounds < 1 or args.batch_size < 1:
        raise SystemExit("--rounds 和 --batch-size 必须大于 0")
    aigit = args.aigit if args.aigit.is_absolute() else (REPO_ROOT / args.aigit).resolve()
    if not aigit.exists():
        raise SystemExit(f"找不到 aigit：{aigit}")
    concurrency = {
        str(size): run_concurrency(size, args.rounds, args.batch_size, aigit) for size in SIZES
    }
    history = run_history(args.batch_size, HISTORY_TARGETS, aigit)
    result = {
        "schema": "parallel-phase3-v1",
        "aigit": str(aigit),
        "batch_size": args.batch_size,
        "rounds": args.rounds,
        "mode": "publish-stream",
        "concurrency": concurrency,
        "summary": [aggregate(reports) for reports in concurrency.values()],
        "history_growth": history,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps({"ok": True, "out": str(args.out), "history_points": len(history)}))


if __name__ == "__main__":
    main()
