#!/usr/bin/env python3
"""Generates synthetic log fixtures for benchmarking.

Seeded, so two runs on two machines produce byte-identical files and the
numbers are actually comparable.

    python bench/generate_logs.py --size 2GB
    python bench/generate_logs.py --size 500MB --format jsonl --out bench/data/app.jsonl
"""

from __future__ import annotations

import argparse
import pathlib
import random
import sys
from typing import Callable

# Weighted so 5xx responses are rare — a few per thousand — which is what makes
# the benchmark realistic. A pattern that matches half the file measures string
# allocation, not scanning.
STATUS_WEIGHTS = [(200, 890), (301, 30), (404, 60), (500, 12), (502, 5), (503, 3)]
METHODS = ["GET", "GET", "GET", "POST", "PUT", "DELETE"]
PATHS = [
    "/",
    "/health",
    "/static/app.js",
    "/static/style.css",
    "/api/v1/users",
    "/api/v1/orders",
    "/api/v2/payments",
    "/search?q=widgets",
    "/admin/dashboard",
]
LEVELS = [("INFO", 900), ("WARN", 70), ("ERROR", 28), ("FATAL", 2)]
REGIONS = ["EU", "US", "APAC"]


def parse_size(text: str) -> int:
    """Turns '2GB', '500MB', '1024' into a byte count."""
    text = text.strip().upper().replace("IB", "B")
    units = {"B": 1, "KB": 1024, "MB": 1024**2, "GB": 1024**3}
    for suffix in ("GB", "MB", "KB", "B"):
        if text.endswith(suffix):
            number = text[: -len(suffix)].strip()
            try:
                return int(float(number) * units[suffix])
            except ValueError:
                break
    try:
        return int(text)
    except ValueError:
        raise argparse.ArgumentTypeError(f"cannot read {text!r} as a size") from None


def weighted(rng: random.Random, pairs: list) -> object:
    total = sum(w for _, w in pairs)
    roll = rng.randrange(total)
    for value, weight in pairs:
        roll -= weight
        if roll < 0:
            return value
    return pairs[-1][0]


def nginx_line(rng: random.Random, i: int) -> bytes:
    ip = f"{rng.randrange(1, 224)}.{rng.randrange(256)}.{rng.randrange(256)}.{rng.randrange(1, 255)}"
    status = weighted(rng, STATUS_WEIGHTS)
    size = rng.randrange(64, 90_000)
    latency = rng.randrange(1, 4000)
    return (
        f'{ip} - - [12/Aug/2026:{i % 24:02d}:{i % 60:02d}:{(i * 7) % 60:02d} +0000] '
        f'"{rng.choice(METHODS)} {rng.choice(PATHS)} HTTP/1.1" {status} {size} '
        f'"-" "Mozilla/5.0" rt={latency}ms\n'
    ).encode()


def jsonl_line(rng: random.Random, i: int) -> bytes:
    status = weighted(rng, STATUS_WEIGHTS)
    level = weighted(rng, LEVELS)
    return (
        f'{{"ts":"2026-08-12T{i % 24:02d}:{i % 60:02d}:00Z","level":"{level}",'
        f'"status":{status},"path":"{rng.choice(PATHS)}",'
        f'"latency_ms":{rng.randrange(1, 4000)},"user":{{"id":{rng.randrange(1, 50000)}}},'
        f'"msg":"request completed"}}\n'
    ).encode()


def csv_line(rng: random.Random, i: int) -> bytes:
    return (
        f"{i},{rng.choice(REGIONS)},{rng.randrange(1, 100000)},"
        f'"customer {rng.randrange(1, 9999)}, inc",{weighted(rng, STATUS_WEIGHTS)}\n'
    ).encode()


GENERATORS: dict = {
    "nginx": (nginx_line, None),
    "jsonl": (jsonl_line, None),
    "csv": (csv_line, b"id,region,total,customer,status\n"),
}


def generate(path: pathlib.Path, target_bytes: int, kind: str, seed: int) -> None:
    make_line, header = GENERATORS[kind]
    rng = random.Random(seed)
    path.parent.mkdir(parents=True, exist_ok=True)

    written = 0
    next_report = 0
    i = 0
    with open(path, "wb", buffering=1 << 20) as handle:
        if header:
            handle.write(header)
            written += len(header)
        # Batch the writes: one syscall per line would make generating a 5 GB
        # fixture take longer than every benchmark it feeds.
        batch = []
        batch_bytes = 0
        while written < target_bytes:
            line = make_line(rng, i)
            batch.append(line)
            batch_bytes += len(line)
            i += 1
            if batch_bytes >= 4 << 20:
                handle.write(b"".join(batch))
                written += batch_bytes
                batch, batch_bytes = [], 0
                if written >= next_report:
                    pct = 100 * written / target_bytes
                    print(f"\r  {written / 1024**3:.2f} GiB ({pct:.0f}%)", end="", file=sys.stderr)
                    next_report = written + (target_bytes // 20)
        if batch:
            handle.write(b"".join(batch))
            written += batch_bytes

    print(
        f"\r  wrote {written / 1024**3:.2f} GiB in {i:,} lines -> {path}",
        file=sys.stderr,
    )


def main(argv: list | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate benchmark fixtures for farser.")
    parser.add_argument("--size", type=parse_size, default="1GB", help="target size, e.g. 2GB")
    parser.add_argument(
        "--format", choices=sorted(GENERATORS), default="nginx", help="fixture format"
    )
    parser.add_argument("--out", type=pathlib.Path, help="output path")
    parser.add_argument("--seed", type=int, default=20260812, help="RNG seed for reproducibility")
    args = parser.parse_args(argv)

    suffix = {"nginx": "access.log", "jsonl": "app.jsonl", "csv": "sales.csv"}[args.format]
    out = args.out or pathlib.Path("bench/data") / suffix

    print(f"generating {args.format} fixture, target {args.size / 1024**3:.2f} GiB", file=sys.stderr)
    generate(out, args.size, args.format, args.seed)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
