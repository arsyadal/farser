# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **`farser top --asc`** — rarest values first. With `--limit` this selects the N
  rarest rather than truncating the N most common, since the limit is applied
  after sorting. Ties break on the key ascending in both directions, so the order
  is total and reproducible either way.
- **`iter_scan_json()`** — the streaming counterpart to `scan_json()`. Chunks are
  filtered in parallel and released in chunk order, so records arrive in file
  order at the cost of one wave of buffering rather than the whole result set.
  Pass `line_numbers=True` for `(line_no, record)` tuples. The iterator's
  `.skipped` attribute counts malformed lines passed over so far and is final
  once the iterator is exhausted — `RecordSet.skipped` can be complete on return
  only because the whole file has already been read. `farser json` streams too.

  Reading every record of a 0.13 GiB, 930 k-record JSONL, no filter:

  | | peak RSS | first record | total |
  |---|---|---|---|
  | `scan_json` | 1438 MiB | 3.21 s | 3.21 s |
  | `iter_scan_json` | 724 MiB | 0.070 s | 0.865 s |

  The bound is on the working set, not on the file: doubling the input to
  0.25 GiB and 1.86 M records moved the streaming peak to 830 MiB, a 15 % rise
  that is roughly the extra resident mmap pages.

  That constant is not small, though, and it is worth knowing why. A wave is
  `threads() × 4 MiB` of input expanded into `serde_json` values, with a couple
  of waves allowed in flight — so the ceiling scales with core count and with how
  much the filter keeps, not with the file. Under a selective filter the two
  calls are close: 22 k hits out of 1.86 M records cost 337 MiB collected against
  280 MiB streamed. Streaming earns its keep in proportion to how much survives
  the filter.

- **`iter_scan_csv()`** — the streaming counterpart to `scan_csv()`, which
  materialises every hit. A background thread decodes and filters ahead of the
  consumer behind a bounded queue, so memory stays flat on a permissive filter
  over a large export. Records arrive in file order, since CSV is decoded
  sequentially anyway. Pass `record_numbers=True` for `(record_no, record)`
  tuples. The `farser csv` CLI command now streams too.

  Reading every record of a 0.13 GiB, 3.2 M-record CSV:

  | | peak RSS | first record | total |
  |---|---|---|---|
  | `scan_csv` | 913 MiB | 16.4 s | 16.4 s |
  | `iter_scan_csv` | 177 MiB | 0.004 s | 1.8 s |

  The memory figure is the intended effect. The 9× on total time is a side
  effect of it, and only applies to a consumer that does not retain what it is
  given: 3.2 M dicts held at once cost far more to allocate than the same 3.2 M
  created and released one at a time. Code that collects the iterator into a
  list will see `scan_csv`'s numbers, as it should.

  A mid-file parse error behaves differently from the collecting call by
  necessity: records that already decoded cleanly have been handed over, so the
  `ParseError` surfaces on the `next()` that reaches the bad row rather than
  instead of any results.

### Fixed

- **`count_by()` is roughly 3.5× faster** (0.90 → 2.8–3.9 GiB/s on a 0.5 GiB
  log). It was scanning every line twice — once to test the filter, once to
  extract the capture — against the same compiled regex, and `captures()`
  allocated a fresh slot vector per call. It now makes one pass with a reused
  capture buffer. An inverted filter returns an empty histogram immediately
  instead of scanning the file to reach the same answer.
- **`scan_csv()` no longer copies every record it examines.** Building the value
  the predicates evaluate against cloned each record's whole field map. About
  25 % faster on a 3.2 M-record file.

### Planned

- **Zero-copy Apache Arrow export.** Returning results as an Arrow table would
  let Polars and pandas consume them without a per-row Python object. It is
  deliberately not in 0.1: it pulls in `arrow-rs` and the PyCapsule interface,
  and the payoff is only measurable once the core API has settled.
- **Multi-file and glob scanning**, with per-file attribution in the results.
- **`before`/`after` context lines**, the equivalent of `grep -A/-B`.

## [0.1.0] — 2026-08-14

First release.

### Added

- `scan()`, `count()`, `count_by()` — regex or literal line matching over
  memory-mapped files, parallel across all CPU cores, with the GIL released for
  the duration.
- `iter_scan()` — lazy, memory-bounded streaming that still returns results in
  file order.
- `scan_json()` — JSON Lines filtering with a compiled predicate DSL
  (`__gt`, `__in`, `__contains`, `__regex`, `__exists`, dotted paths for nested
  fields).
- `scan_csv()` and `csv_headers()` — CSV filtering with the same DSL, including
  correct handling of quoted fields containing newlines and delimiters.
- `info()`, `set_threads()`, `threads()` — introspection and thread control.
- `farser` command line tool with `scan`, `count`, `top`, `json`, `csv`, and
  `info` subcommands, and no dependencies beyond the standard library.
- Type stubs and a `py.typed` marker.
- Exception hierarchy rooted at `FarserError`; missing files and permission
  errors surface as the standard `FileNotFoundError` and `PermissionError`.

### Notes on design

- Matching happens on **raw bytes**. Lines containing invalid UTF-8 are matched
  like any other rather than being silently dropped, which is what a
  decode-per-line implementation does to real log files.
- Parallelism is **coarse**: newline-aligned chunks scanned sequentially inside
  and concurrently outside. A parallel iterator over individual lines makes
  every line a work-stealing task and spends more on scheduling than on
  matching.
- CSV is decoded **sequentially** because a quoted field may contain a newline;
  splitting on byte offsets would produce wrong records, not merely slow ones.
  Predicate evaluation is still parallel.

[Unreleased]: https://github.com/arsyadal/farser/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/arsyadal/farser/releases/tag/v0.1.0
