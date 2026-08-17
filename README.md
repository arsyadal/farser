# farser

**Parse further, faster.** A zero-copy, multi-threaded scanning engine for very
large text files — server logs, JSON Lines, CSV — written in Rust with Python
bindings.

```python
import farser

# How many 5xx responses are in this 5 GB access log?
farser.count("access.log", r'HTTP/1\.1" 5\d{2}')

# Stream them without loading them all into memory.
for line in farser.iter_scan("access.log", r'HTTP/1\.1" 5\d{2}'):
    handle(line)

# Structured filtering over JSON Lines.
slow = farser.scan_json("app.jsonl", {"level": "ERROR", "latency_ms__gt": 500})
```

---

## Why

Searching a multi-gigabyte log from Python is slow for three specific reasons,
and farser removes all three:

| Problem | What farser does |
|---|---|
| `open()` copies the file through Python buffers, allocating a `str` per line | Memory-maps the file; the kernel pages it in on demand and nothing is copied |
| The GIL pins the work to one core | Releases the GIL for the entire scan and runs on every core |
| `re` decodes UTF-8 before it can match | Matches on raw bytes — no decoding pass, and lines containing invalid bytes still match instead of being silently skipped |

## Install

```bash
pip install farser
```

Wheels are published for Linux (x86-64, aarch64, musl), macOS (Intel and Apple
Silicon), and Windows (x64). No Rust toolchain is needed to install, and farser
has **zero runtime dependencies**.

Requires Python 3.9 or newer.

## Quick start

```python
import farser

# Regex scan, first 20 hits, with line numbers
farser.scan("access.log", r"status=5\d\d", limit=20, line_numbers=True)

# Literal substring — skips the regex engine, noticeably faster
farser.count("access.log", "connection reset", regex=False)

# Frequency table from a capture group
farser.count_by("access.log", r'" (\d{3}) ')
# {'200': 981233, '404': 12004, '500': 87}

# Memory-flat streaming for open-ended queries
for line_no, line in farser.iter_scan("app.log", "ERROR", line_numbers=True):
    ...

# What am I about to scan?
farser.info("access.log")
# FileInfo(path='access.log', size_bytes=5_368_709_120, lines=41_233_901,
#          memory_mapped=True, threads=16)
```

### Structured filters

`scan_json` and `scan_csv` share one filter language. Keys are `field` or
`field__operator`, and every clause must hold:

```python
farser.scan_json("app.jsonl", {
    "status": 500,               # equal
    "latency_ms__gt": 500,       # gt, gte, lt, lte, ne
    "level__in": ["ERROR"],      # membership
    "msg__contains": "timeout",  # substring
    "path__regex": r"^/api/v\d", # regular expression
    "trace_id__exists": True,    # presence
    "user.id": 7,                # nested, dotted path
})
```

| Operator | Meaning |
|---|---|
| *(none)* | equal |
| `__ne` | not equal |
| `__gt` `__gte` `__lt` `__lte` | numeric comparison |
| `__in` | value is in the given list |
| `__contains` | substring, or membership for list fields |
| `__regex` | regular expression |
| `__exists` | field is present (`True`) or absent (`False`) |

A field that is **absent** satisfies nothing — including `__ne`. A record with
no `level` at all is not returned by `{"level__ne": "DEBUG"}`, because absence
is not evidence.

CSV cells are all text, but comparisons bridge the gap: `{"status": 404}`
matches the cell `"404"`, and `{"latency__gt": 100}` works on numeric strings.

The result is a `RecordSet` — a plain list of dicts that also carries
`.line_numbers` and `.skipped`:

```python
rows = farser.scan_json("app.jsonl", {"status": 500})
len(rows), rows.line_numbers[:3], rows.skipped
```

## Command line

```bash
farser scan access.log 'HTTP/1\.1" 5\d{2}' --limit 20 --line-numbers
farser count access.log 'connection reset' --literal
farser top access.log '" (\d{3}) '          # frequency table
farser json app.jsonl --where status=500 --where 'latency_ms__gt=250'
farser csv sales.csv --where 'region=EU' --columns id,total
farser info access.log
```

`count` exits non-zero when nothing matched, so it drops into shell scripts the
way `grep` does.

## Benchmarks

<!-- BENCHMARK:START -->
Scanning a 0.5 GiB nginx access log for `HTTP/1\.1" 5\d{2}`, 4,697,822 lines,
best of 5 runs:

| Tool | Time | Throughput | Speedup |
|---|---|---|---|
| Python `re` | 0.72 s | 0.69 GiB/s | 3.6× |
| grep | 2.59 s | 0.19 GiB/s | 1.0× |
| ripgrep | 0.09 s | 5.34 GiB/s | 27.7× |
| farser | 0.04 s | 11.90 GiB/s | 61.7× |

<sub>macOS 26.3, Apple silicon (4 performance + 4 efficiency cores), 8 GiB RAM,
Python 3.14.5, farser 0.1.0. Page cache warm. All four agree on 94,422
matches.</sub>

**Read that comparison carefully.** ripgrep does not use multiple threads for a
single file — it parallelises across files — so the table is farser on 8 cores
against ripgrep on one. Per core ripgrep is still roughly twice as fast:

| farser threads | Throughput |
|---|---|
| 1 | 2.74 GiB/s |
| 2 | 5.68 GiB/s |
| 4 | 9.00 GiB/s |
| 8 | 8.77 GiB/s |

Scaling is close to linear up to 4, then flattens because the remaining four
cores on this machine are efficiency cores. The honest summary: farser's
advantage over ripgrep here is that it uses the whole machine on one file, not
that its inner loop is faster.

The fixture is 0.5 GiB rather than something larger on purpose. This machine
has 8 GiB of RAM, and a file that does not fit in the page cache turns the
benchmark into a measurement of the SSD — a 2 GiB fixture varied by 35 %
between runs and ranked a *faster* build as slower. Size the fixture to your
RAM, not to how impressive the number sounds.

Reproduce on your own hardware:

```bash
python bench/generate_logs.py --size 512MB --out bench/data/small.log
python bench/benchmark.py bench/data/small.log --runs 5 --markdown
```
<!-- BENCHMARK:END -->

## API

| Function | Returns |
|---|---|
| `scan(path, pattern, **kw)` | `list[str]` (or `bytes`, or `(line_no, line)` tuples) |
| `count(path, pattern, **kw)` | `int` |
| `count_by(path, pattern, group=1, **kw)` | `dict[str, int]` |
| `iter_scan(path, pattern, **kw)` | lazy iterator |
| `scan_json(path, where=None, **kw)` | `RecordSet` |
| `iter_scan_json(path, where=None, **kw)` | lazy iterator |
| `scan_csv(path, where=None, **kw)` | `RecordSet` |
| `iter_scan_csv(path, where=None, **kw)` | lazy iterator |
| `csv_headers(path, delimiter=",")` | `list[str]` |
| `info(path)` | `FileInfo` |
| `set_threads(n)` / `threads()` | thread pool control |

Common keyword arguments: `regex`, `ignore_case`, `invert`, `limit`,
`as_bytes`, `line_numbers`, `mmap`.

Exceptions: `FarserError` is the base; `PatternError`, `FilterError`,
`ParseError`, and `FileError` derive from it. Missing files and permission
problems raise the standard `FileNotFoundError` and `PermissionError` instead,
so ordinary `except OSError` handling keeps working.

## How it works

```
farser.scan("app.log", "ERROR")
        │
        ▼   PyO3 boundary — the GIL is released here
   memory map the file (no copy, no read-ahead into Python)
        │
        ▼
   split into newline-aligned chunks, never mid-line
        │
        ├── worker 1 ── sequential memchr + regex over its chunk
        ├── worker 2 ── …
        └── worker N ── …
        │
        ▼
   flatten in chunk order → results always in file order
```

Chunks are scanned *sequentially inside* and *concurrently outside*. The
tempting alternative — a parallel iterator over individual lines — turns every
line into a work-stealing task, and the scheduling overhead then costs more
than the match itself.

## Limitations, stated plainly

- **Memory mapping assumes the file is stable.** If another process truncates or
  rewrites the file mid-scan, the kernel delivers SIGBUS, which no library can
  catch. Pass `mmap=False` when that is possible; the cost is a copying read.
- **On Windows a memory-mapped file cannot be modified by other processes.**
  Same fix: `mmap=False`.
- **CSV is decoded sequentially, not in parallel chunks.** A quoted field may
  legally contain a newline, so splitting on byte offsets would produce wrong
  records rather than merely slow ones. Predicate evaluation is still parallel,
  but expect CSV throughput to trail raw line scanning.
- **The batch calls materialise every match.** Use `limit`, or the streaming
  form — `iter_scan()`, `iter_scan_json()`, `iter_scan_csv()` — for open-ended
  queries against very large files.
- **A streaming call cannot retract what it has already yielded.** `scan_json`
  and `scan_csv` raise on a malformed record and the caller gets nothing; the
  iterators have already handed over everything valid that preceded it, so the
  `ParseError` arrives mid-iteration instead.
- **`set_threads()` must be called before the first scan.** The pool is built
  once and is immutable afterwards.

## Development

```bash
python -m venv .venv && .venv/bin/activate
pip install maturin pytest
cargo test --no-default-features     # pure-Rust core, no Python needed
maturin develop --release
pytest
```

The core engine (`src/source.rs`, `matcher.rs`, `scan.rs`, `agg.rs`,
`jsonl.rs`, `csvfilter.rs`, `predicate.rs`) contains no PyO3 at all, so it
builds and tests as an ordinary Rust crate. Everything Python-facing lives in
`src/pybridge/`.

## License

MIT or Apache-2.0, at your option.
