#!/usr/bin/env python3
"""Benchmarks farser against the alternatives people actually reach for.

Four contestants, not one:

* **Python `re`** — the baseline farser replaces.
* **grep** — the reflex answer on any unix box.
* **ripgrep** — the honest ceiling. A parallel, mmap-based, SIMD regex scanner
  written in Rust, i.e. exactly what farser is, minus the Python API. Beating
  pure Python is easy and proves nothing; landing near ripgrep is the real
  claim.
* **farser** — this library.

Timings are the best of N runs, not the mean: the minimum is the measurement
least polluted by whatever else the machine was doing.

    python bench/generate_logs.py --size 2GB
    python bench/benchmark.py bench/data/access.log
"""

from __future__ import annotations

import argparse
import pathlib
import platform
import re
import shutil
import subprocess
import sys
import time
from typing import Callable, List, Optional, Tuple

import farser

DEFAULT_PATTERN = r'HTTP/1\.1" 5\d{2}'


def timed(fn: Callable[[], int], runs: int) -> Tuple[float, int]:
    """Runs `fn` `runs` times, returning (best seconds, its result)."""
    best = float("inf")
    result = 0
    for _ in range(runs):
        start = time.perf_counter()
        result = fn()
        best = min(best, time.perf_counter() - start)
    return best, result


def python_re(path: pathlib.Path, pattern: str) -> int:
    compiled = re.compile(pattern.encode())
    hits = 0
    with open(path, "rb") as handle:
        for line in handle:
            if compiled.search(line):
                hits += 1
    return hits


def external(tool: str, args: List[str]) -> Optional[Callable[[], int]]:
    """Wraps an external counting tool, or returns None if it is absent."""
    binary = shutil.which(tool)
    if binary is None:
        return None

    def run() -> int:
        proc = subprocess.run([binary, *args], capture_output=True, text=True)
        # Both grep and ripgrep exit 1 on "no matches", which is not a failure.
        if proc.returncode not in (0, 1):
            raise RuntimeError(f"{tool} failed: {proc.stderr.strip()}")
        return int(proc.stdout.strip() or 0)

    return run


def warm_the_page_cache(path: pathlib.Path) -> None:
    """Reads the file once so the first contestant is not penalised for I/O.

    Without this the benchmark mostly measures disk, and whichever tool runs
    first loses. Cold-cache numbers are a different, also valid, experiment —
    but they are not what this script claims to measure.
    """
    with open(path, "rb") as handle:
        while handle.read(64 << 20):
            pass


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Benchmark farser against grep, ripgrep, and re.")
    parser.add_argument(
        "path",
        nargs="?",
        type=pathlib.Path,
        default=pathlib.Path("bench/data/access.log"),
        help="file to scan",
    )
    parser.add_argument("-p", "--pattern", default=DEFAULT_PATTERN)
    parser.add_argument("-n", "--runs", type=int, default=3, help="runs per contestant")
    parser.add_argument("--skip-python", action="store_true", help="skip the slow baseline")
    parser.add_argument("--markdown", action="store_true", help="emit a Markdown table")
    args = parser.parse_args(argv)

    path: pathlib.Path = args.path
    if not path.exists():
        print(
            f"{path} does not exist — run:\n"
            f"  python bench/generate_logs.py --size 2GB --out {path}",
            file=sys.stderr,
        )
        return 2

    meta = farser.info(path)
    print(f"file      {path}", file=sys.stderr)
    print(f"size      {meta.size_bytes / 1024**3:.2f} GiB, {meta.lines:,} lines", file=sys.stderr)
    print(f"pattern   {args.pattern}", file=sys.stderr)
    print(f"machine   {platform.platform()} | {farser.threads()} threads", file=sys.stderr)
    print(f"python    {platform.python_version()} | farser {farser.__version__}", file=sys.stderr)
    print("warming the page cache…", file=sys.stderr)
    warm_the_page_cache(path)

    contestants: List[Tuple[str, Optional[Callable[[], int]]]] = []
    if not args.skip_python:
        contestants.append(("Python `re`", lambda: python_re(path, args.pattern)))
    contestants.append(("grep", external("grep", ["-a", "-c", "-E", args.pattern, str(path)])))
    contestants.append(("ripgrep", external("rg", ["-a", "-c", "--no-config", args.pattern, str(path)])))
    contestants.append(("farser", lambda: farser.count(path, args.pattern)))

    results: List[Tuple[str, float, int]] = []
    for name, fn in contestants:
        if fn is None:
            print(f"  {name:<12} not installed, skipped", file=sys.stderr)
            continue
        print(f"  {name:<12} running…", end="", flush=True, file=sys.stderr)
        seconds, hits = timed(fn, args.runs)
        print(f"\r  {name:<12} {seconds:7.3f}s  ({hits:,} matches)", file=sys.stderr)
        results.append((name, seconds, hits))

    if not results:
        return 1

    counts = {hits for _, _, hits in results}
    if len(counts) > 1:
        print(
            f"\nWARNING: contestants disagree on the match count {sorted(counts)}. "
            "Regex dialects differ subtly between tools; the timings are only "
            "comparable when the counts agree.",
            file=sys.stderr,
        )

    baseline = max(seconds for _, seconds, _ in results)
    gib = meta.size_bytes / 1024**3

    print()
    if args.markdown:
        print(f"Scanning a {gib:.1f} GiB nginx access log for `{args.pattern}`, "
              f"{meta.lines:,} lines, best of {args.runs} runs:\n")
        print("| Tool | Time | Throughput | Speedup |")
        print("|---|---|---|---|")
        for name, seconds, _ in results:
            print(
                f"| {name} | {seconds:.2f} s | {gib / seconds:.2f} GiB/s | "
                f"{baseline / seconds:.1f}× |"
            )
        print(f"\n<sub>{platform.platform()}, {farser.threads()} threads, "
              f"Python {platform.python_version()}, farser {farser.__version__}. "
              f"Page cache warm.</sub>")
    else:
        width = max(len(name) for name, _, _ in results)
        for name, seconds, _ in results:
            print(
                f"{name:<{width}}  {seconds:7.3f}s  {gib / seconds:6.2f} GiB/s  "
                f"{baseline / seconds:5.1f}x"
            )

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
