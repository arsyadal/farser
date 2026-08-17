"""Command line interface for farser.

Deliberately built on ``argparse`` alone: farser is a library, and a library
that drags a CLI framework into every install has made its users' dependency
problem worse to save its author a few lines.

    farser scan access.log 'HTTP/1\\.1" 5\\d{2}' --limit 20
    farser count access.log timeout --literal
    farser top access.log '" (\\d{3}) '
    farser json app.jsonl --where status=500 --where 'latency__gt=250'
    farser csv sales.csv --where 'region=EU' --columns id,total
    farser info access.log
"""

from __future__ import annotations

import argparse
import json
import sys
from typing import Any, Dict, List, Optional, Sequence

import farser


def _parse_where(pairs: Optional[Sequence[str]]) -> Dict[str, Any]:
    """Turns ``--where key=value`` arguments into a filter mapping.

    Values are decoded as JSON when possible so that ``status=500`` filters on
    the number 500 and ``level=ERROR`` on the string "ERROR". Wrap a value in
    quotes to force it to stay text: ``--where 'zip="01234"'``.
    """
    out: Dict[str, Any] = {}
    for pair in pairs or ():
        if "=" not in pair:
            raise SystemExit(f"farser: --where expects key=value, got {pair!r}")
        key, _, raw = pair.partition("=")
        key = key.strip()
        if not key:
            raise SystemExit(f"farser: --where has an empty key in {pair!r}")
        try:
            out[key] = json.loads(raw)
        except ValueError:
            out[key] = raw
    return out


def _write_line(text: str) -> None:
    """Writes one output line, tolerating a closed pipe.

    ``farser scan huge.log pattern | head`` closes stdout early; without this
    the process dies with a BrokenPipeError traceback, which is noise, not
    information.
    """
    try:
        sys.stdout.write(text + "\n")
    except BrokenPipeError:  # pragma: no cover - depends on the consumer
        sys.exit(0)


def _emit_json(obj: Any) -> None:
    _write_line(json.dumps(obj, ensure_ascii=False, default=str))


def cmd_scan(args: argparse.Namespace) -> int:
    stream = farser.iter_scan(
        args.path,
        args.pattern,
        regex=not args.literal,
        ignore_case=args.ignore_case,
        invert=args.invert,
        limit=args.limit,
        line_numbers=args.line_numbers,
        mmap=not args.no_mmap,
    )
    for item in stream:
        if args.line_numbers:
            line_no, text = item
            _write_line(f"{line_no}:{text}")
        else:
            _write_line(item)
    return 0


def cmd_count(args: argparse.Namespace) -> int:
    total = farser.count(
        args.path,
        args.pattern,
        regex=not args.literal,
        ignore_case=args.ignore_case,
        invert=args.invert,
        mmap=not args.no_mmap,
    )
    _write_line(str(total))
    # Mirror grep: nothing found is a non-zero exit, so shell scripts can branch
    # on it without parsing the number.
    return 0 if total else 1


def cmd_top(args: argparse.Namespace) -> int:
    counts = farser.count_by(
        args.path,
        args.pattern,
        group=args.group,
        ignore_case=args.ignore_case,
        mmap=not args.no_mmap,
    )
    # Ties break on the key either way, so the order is total and reproducible.
    # `--asc` is not `reversed(descending)`: that would also reverse the tie
    # break, putting keys in descending alphabetical order within a count.
    if args.asc:
        ranked = sorted(counts.items(), key=lambda kv: (kv[1], kv[0]))
    else:
        ranked = sorted(counts.items(), key=lambda kv: (-kv[1], kv[0]))
    if args.limit:
        # Applied after sorting, so with `--asc` this is the N rarest values —
        # which is the point of asking for them.
        ranked = ranked[: args.limit]
    if args.json:
        _emit_json(dict(ranked))
        return 0
    width = max((len(k) for k, _ in ranked), default=0)
    for key, n in ranked:
        _write_line(f"{key:<{width}}  {n}")
    return 0 if ranked else 1


def cmd_json(args: argparse.Namespace) -> int:
    # Streamed rather than collected, so the first records appear immediately and
    # piping a large result set does not buffer it all first.
    records = farser.iter_scan_json(
        args.path,
        _parse_where(args.where),
        limit=args.limit,
        strict=args.strict,
        mmap=not args.no_mmap,
    )
    found = False
    for record in records:
        found = True
        _emit_json(record)
    # `.skipped` counts as the producer goes and is only final once the iterator
    # is exhausted — which, having fallen out of the loop, it now is.
    if records.skipped and not args.quiet:
        print(
            f"farser: skipped {records.skipped} malformed line(s); "
            f"use --strict to fail instead",
            file=sys.stderr,
        )
    return 0 if found else 1


def cmd_csv(args: argparse.Namespace) -> int:
    columns: Optional[List[str]] = (
        [c.strip() for c in args.columns.split(",")] if args.columns else None
    )
    # Streamed rather than collected: piping a filtered export into another tool
    # should not require holding the whole result set in memory first, and the
    # first rows should appear straight away.
    found = False
    for record in farser.iter_scan_csv(
        args.path,
        _parse_where(args.where),
        limit=args.limit,
        has_header=not args.no_header,
        delimiter=args.delimiter,
        columns=columns,
        mmap=not args.no_mmap,
    ):
        found = True
        _emit_json(record)
    return 0 if found else 1


def cmd_info(args: argparse.Namespace) -> int:
    meta = farser.info(args.path, mmap=not args.no_mmap)
    if args.json:
        _emit_json(
            {
                "path": meta.path,
                "size_bytes": meta.size_bytes,
                "lines": meta.lines,
                "memory_mapped": meta.memory_mapped,
                "threads": meta.threads,
            }
        )
        return 0
    _write_line(f"path          {meta.path}")
    _write_line(f"size          {meta.size_bytes} bytes ({meta.size_mib:.1f} MiB)")
    _write_line(f"lines         {meta.lines}")
    _write_line(f"memory-mapped {meta.memory_mapped}")
    _write_line(f"threads       {meta.threads}")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="farser",
        description="Parse further, faster — scan and filter very large files.",
    )
    parser.add_argument("--version", action="version", version=f"farser {farser.__version__}")
    parser.add_argument(
        "-j",
        "--threads",
        type=int,
        metavar="N",
        help="number of worker threads (default: one per CPU core)",
    )
    subs = parser.add_subparsers(dest="command", required=True)

    def add_common(sub: argparse.ArgumentParser) -> None:
        sub.add_argument("path", help="file to scan")
        sub.add_argument(
            "--no-mmap",
            action="store_true",
            help="read the file instead of memory-mapping it",
        )

    p_scan = subs.add_parser("scan", help="print matching lines")
    add_common(p_scan)
    p_scan.add_argument("pattern", help="regular expression, or literal with --literal")
    p_scan.add_argument("-F", "--literal", action="store_true", help="match a plain substring")
    p_scan.add_argument("-i", "--ignore-case", action="store_true")
    p_scan.add_argument("-v", "--invert", action="store_true", help="print non-matching lines")
    p_scan.add_argument("-n", "--line-numbers", action="store_true")
    p_scan.add_argument("-m", "--limit", type=int, metavar="N", help="stop after N matches")
    p_scan.set_defaults(func=cmd_scan)

    p_count = subs.add_parser("count", help="count matching lines")
    add_common(p_count)
    p_count.add_argument("pattern")
    p_count.add_argument("-F", "--literal", action="store_true")
    p_count.add_argument("-i", "--ignore-case", action="store_true")
    p_count.add_argument("-v", "--invert", action="store_true")
    p_count.set_defaults(func=cmd_count)

    p_top = subs.add_parser("top", help="frequency table of a capture group")
    add_common(p_top)
    p_top.add_argument("pattern", help="regular expression with at least one group")
    p_top.add_argument("-g", "--group", type=int, default=1, help="capture group (default: 1)")
    p_top.add_argument("-i", "--ignore-case", action="store_true")
    p_top.add_argument("-m", "--limit", type=int, metavar="N", help="show only the top N")
    p_top.add_argument(
        "--asc",
        action="store_true",
        help="rarest first; with --limit, the N rarest rather than the N most common",
    )
    p_top.add_argument("--json", action="store_true", help="emit JSON instead of a table")
    p_top.set_defaults(func=cmd_top)

    p_json = subs.add_parser("json", help="filter a JSON Lines file")
    add_common(p_json)
    p_json.add_argument(
        "-w",
        "--where",
        action="append",
        metavar="KEY=VALUE",
        help="filter clause, repeatable (e.g. status=500, latency__gt=250)",
    )
    p_json.add_argument("-m", "--limit", type=int, metavar="N")
    p_json.add_argument("--strict", action="store_true", help="fail on a malformed line")
    p_json.add_argument("-q", "--quiet", action="store_true", help="do not report skipped lines")
    p_json.set_defaults(func=cmd_json)

    p_csv = subs.add_parser("csv", help="filter a CSV file")
    add_common(p_csv)
    p_csv.add_argument("-w", "--where", action="append", metavar="KEY=VALUE")
    p_csv.add_argument("-m", "--limit", type=int, metavar="N")
    p_csv.add_argument("--no-header", action="store_true", help="address columns as c0, c1, …")
    p_csv.add_argument("-d", "--delimiter", default=",", help="field separator (default: ,)")
    p_csv.add_argument("--columns", metavar="A,B,C", help="keep only these columns")
    p_csv.set_defaults(func=cmd_csv)

    p_info = subs.add_parser("info", help="show size, line count, and thread count")
    add_common(p_info)
    p_info.add_argument("--json", action="store_true")
    p_info.set_defaults(func=cmd_info)

    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = build_parser().parse_args(argv)

    if args.threads:
        try:
            farser.set_threads(args.threads)
        except (ValueError, farser.FarserError) as exc:
            print(f"farser: {exc}", file=sys.stderr)
            return 2

    try:
        return int(args.func(args))
    except farser.FarserError as exc:
        print(f"farser: {exc}", file=sys.stderr)
        return 2
    except OSError as exc:
        print(f"farser: {exc}", file=sys.stderr)
        return 2
    except KeyboardInterrupt:  # pragma: no cover
        return 130


if __name__ == "__main__":
    sys.exit(main())
