# farser — state of play and what is left

Written so work can resume on a different machine. Everything below reflects
the repository as committed.

## Where things stand

**Done and verified.**

| Area | Status |
|---|---|
| Rust core (`source`, `matcher`, `scan`, `agg`, `predicate`, `jsonl`, `csvfilter`) | 81 unit tests passing, no PyO3 dependency |
| PyO3 bindings, exceptions, streaming iterators (lines, JSONL, CSV) | working |
| Python layer, type stubs, `py.typed`, CLI | working |
| Test suite | 155 pytest tests passing |
| `cargo fmt` / `cargo clippy -D warnings` | clean |
| Docs: README, CHANGELOG, CONTRIBUTING | written |
| CI workflow | green on Ubuntu/macOS/Windows × Python 3.9/3.13, plus MSRV |
| Release workflow | written, **never executed** |
| Benchmark | run on 2 GiB; numbers are in `README.md` |
| Name availability: `farser` on PyPI and crates.io | both free as of 2026-08-14 |

**Not done.** See the numbered items below.

## Setting up on a new machine

```bash
git clone https://github.com/arsyadal/farser.git
cd farser
python -m venv .venv
.venv/Scripts/activate          # Windows;  source .venv/bin/activate elsewhere
pip install pytest mypy

cargo test --no-default-features --lib   # core, no Python needed
pip install -e .                         # builds the extension via maturin
pytest -q
```

Requires a Rust toolchain (1.83+, what pyo3 needs) and Python 3.9+. On Windows,
use the MSVC toolchain rather than mingw — see item 1.

---

## 1. Resolved: first-chance access violation in `iter_scan` (Windows)

**Closed 2026-08-14.** It was a toolchain artefact, not a defect in farser.

The machine that saw it built against `x86_64-pc-windows-gnu` while CPython is
MSVC-built. CI builds with MSVC, and there the regression guard
(`test_iter_scan_does_not_trip_faulthandler`, which runs `iter_scan` in a
subprocess under `-X faulthandler` and asserts stderr stays clean) **XPASSed on
both Python 3.9 and 3.13** — so the marker was removed and the test is now a
hard requirement on every platform.

Published wheels are MSVC-built, so no released artefact was ever affected. The
bisection notes below are kept only as a record of how it was chased.

### Symptom (historical)

Under `faulthandler` (which pytest enables by default), every call to
`farser.iter_scan()` prints to stderr on Windows:

```
Windows fatal exception: access violation
Current thread 0x...:
  File "farser/__init__.py", line 305 in iter_scan
```

### What is already known

Established by bisection — do not repeat this work:

| Experiment | Result |
|---|---|
| Does it affect correctness? | **No.** 300 consecutive `iter_scan` calls, 0 mismatches against `scan()`. Full 121-test suite passes. Process never dies. |
| Is it the thread *name*? | No — removing `.name("farser-stream")` changes nothing. |
| Is it the scanning work? | No — an **empty file**, where the producer never enters the thread pool and does essentially nothing, still faults. |
| Is it thread *exit*? | No — the fault lands strictly between "before spawn" and "spawn returned", on the calling thread. |
| Is it holding the GIL across `CreateThread`? | No — wrapping the spawn in `Python::detach` did not help. (The change was kept anyway; it is correct on its own merits.) |
| Do rayon's pool threads fault? | **No.** Building the 14-thread pool is clean. |
| Does a bare `std::thread::spawn(\|\| {}).join()` from the same extension fault? | **No — clean.** |

### The live lead

A bare thread spawn is clean, but `ScanIterator::spawn` faults. The difference
is the **closure and its captures**: `Source`, `LineFilter`, and the
crossbeam `Sender`. Next step is to bisect the captures — spawn a thread
capturing each one alone (`Source` only, then `LineFilter` only, then `Sender`
only) and find which one triggers it.

Re-add this temporary probe to `src/pybridge/mod.rs`, register it in the
`#[pymodule]` block, and call it from Python under `-X faulthandler`:

```rust
#[pyfunction]
fn _spawn_selftest() -> PyResult<()> {
    std::thread::spawn(|| {}).join().ok();   // known clean — vary the captures
    Ok(())
}
```

### How it was settled

The MSVC build was never testable on that machine (no MSVC linker libraries),
which is why this stayed open. CI answered it instead: the same code under an
MSVC toolchain does not fault. If it ever reappears, the untried next step was
to bisect the closure captures — spawn a thread capturing `Source` alone, then
`LineFilter` alone, then the `Sender` alone.

For anyone developing on Windows with mingw: the fault is cosmetic — 300
consecutive `iter_scan` calls produced 0 mismatches — but use the MSVC
toolchain to avoid the noise.

---

## 2. Performance: three defects fixed, one claim retracted, one deferred

### Fixed: the scan did not scale across cores

Sharing one `Regex` across rayon workers serialised the whole scan on the
regex crate's internal cache pool. Adding cores bought *nothing*. Each worker
now clones the filter (`LineFilter::per_worker`), and scaling is real:

| farser threads | before | after |
|---|---|---|
| 1 | 2.7 GiB/s | 2.7 GiB/s |
| 4 | ~1.6 GiB/s | 9.0 GiB/s |
| 8 | ~1.9 GiB/s | 8.8 GiB/s |

End to end on a 0.5 GiB log: `count` 4.99 → 11.88 GiB/s, `scan` 2.86 → 6.08
GiB/s.

### A warning about measuring this

The first diagnosis of this was **wrong**, and the way it went wrong is worth
not repeating:

- A 2 GiB fixture on a machine with 8 GiB of RAM measures the SSD. Every
  strategy looked identical at ~0.5 GiB/s, which made the real 3× difference
  invisible. Size fixtures to fit in RAM.
- A probe that calls a pure function in a loop and takes the minimum will have
  that function hoisted out by LLVM. One measurement came out at 95 GiB/s,
  which is faster than the machine's memory bus — that impossibility is the
  only reason it was caught. Use `std::hint::black_box`.

### Fixed: `count_by` scanned every line twice and allocated per match

`count_by` used to sit at 0.90 GiB/s while `count` ran at 11. The cause named
here previously — the owned `String` per matching line — was **not** the main
one. Measured on the 0.5 GiB fixture, best of 5, two alternating rounds:

| Build | Throughput |
|---|---|
| before | 0.89 – 0.94 GiB/s |
| byte keys alone | 0.80 GiB/s — *slower* |
| + `captures_read`, one pass | 2.74 GiB/s |
| + byte keys again | 2.78 – 3.89 GiB/s |

The spread on the last row is the machine, not the build: it widens whenever
something else has been competing for the page cache. Generating the JSONL and
CSV fixtures below is enough to do it, so delete them before re-measuring the
line scanner.

Three things were wrong, in descending order of cost:

1. **Every line was scanned twice.** The loop called `filter.accepts(line)` and
   then `re.captures(line)` — against the *same* compiled regex, because
   `count_by` takes its regex from the filter. The first pass answers a question
   the second one already answers.
2. **`captures()` allocates.** It returns a fresh capture-slot vector per call.
   `capture_locations()` + `captures_read()` reuse one buffer for the whole
   chunk.
3. **The `String` key.** Worth nothing on its own — it measured *slower* — and
   worth about 25 % once the two costs above were gone and it was no longer
   hidden behind them.

An inverted filter now returns an empty histogram without scanning at all: the
lines it accepts are the ones the pattern did not match, and those have no
capture to contribute. That was already the result; it just took a full pass
over the file to arrive at it.

The order matters more than the numbers. Optimising item 3 first, which is what
this file used to tell you to do, made the program slower and would have looked
like a dead end.

### Retracted: `PredicateSet` sharing a regex is not a defect in practice

This file previously claimed the shared `Op::Regex` in `jsonl.rs` and
`csvfilter.rs` was "exactly the defect fixed above". It was implemented,
measured, and reverted. Thread scaling on a 0.5 GiB JSONL fixture with a
`__regex` filter, best of 3:

| threads | shared | per-worker clone |
|---|---|---|
| 1 | 0.19 GiB/s | 0.19 GiB/s |
| 2 | 0.30 GiB/s | 0.32 GiB/s |
| 4 | 0.64 GiB/s | 0.63 GiB/s |
| 8 | 0.74 GiB/s | 0.75 GiB/s |

Identical, and already scaling ~3.9× across 8 cores. The contention the line
scanner suffers from is a per-call checkout from the regex crate's scratch
pool, and it dominates only when the calls are both frequent *and* individually
cheap — in the line scanner, `is_match` on a short line is the entire per-line
cost. Here every predicate evaluation is preceded by parsing the record, which
costs tens of times more, so the checkout is never the dominant term. On CSV the
`map_init` version measured slightly *slower* than a plain `filter`.

The lesson generalises: "same shape as a known defect" is a hypothesis, not a
finding. The fix was reverted rather than kept as harmless insurance, because it
required `Clone` on every `Op` — owned `Value`s and field paths — for no
measured gain.

### Fixed: `scan_csv` cloned every record's field map

Found while measuring the item above. Predicates evaluate against a `Value`, and
the filter built its wrapper with `Value::Object(fields.clone())` — a full copy
of every record's field map, discarded immediately afterwards. Batches now carry
the `Value` directly and unwrap it once, on the records that survive. On a
0.13 GiB CSV, 3.2 M records, best of 2:

| Filter | before | after |
|---|---|---|
| `region=ZZ` (equality) | 1.40 s | 1.06 s |
| `customer__regex` | 1.63 s | 1.24 s |

The fixtures for the two sections above are not in `bench/data` — that directory
is ignored, and leaving half a gigabyte of each behind is what skewed the line
scanner. Regenerate them when needed and delete them afterwards:

```bash
python bench/generate_logs.py --size 512MB --format jsonl --out bench/data/app.jsonl
python bench/generate_logs.py --size 128MB --format csv --out bench/data/sales_small.csv
```

The full-size CSV (`--size 512MB`, 12.6 M records) is too slow to iterate on:
`scan_csv` materialises every hit, so a single filter run takes minutes. 128 MiB
is enough to see the difference.

### Considered and not done: whole-buffer search

Searching the chunk and expanding hits to line boundaries measured ~2.5×
faster again than the per-line loop. It was not adopted because it changes
semantics: `^`/`$` mean something different against a whole buffer than against
one line, and the CRLF stripping in `lines()` has no equivalent. Worth doing,
but it needs an anchor-aware plan and a parity test against the current
behaviour, not a quick edit.

## 3. Exercise CI — done, keep it green

`.github/workflows/ci.yml` is green across Ubuntu/macOS/Windows on Python 3.9
and 3.13, plus the MSRV job. Three things had to be fixed and are worth not
regressing:

- `maturin develop` requires an activated virtualenv, which a CI runner does
  not have. The install step uses `pip install -e .`, which drives the same
  maturin PEP 517 backend.
- `rust-version` is 1.83, which is what pyo3 requires; rayon needs 1.80. It is
  no longer a guess.
- mypy no longer accepts `python_version = "3.9"`, so the config targets 3.10.
  The source is still 3.9-safe.

`.github/workflows/release.yml` has still never run.

## 4. Publishing

Not started. In order:

1. Create the PyPI project and configure **Trusted Publishing** (OIDC) for the
   `arsyadal/farser` repository, environments `testpypi` and `pypi`. No API
   token is stored anywhere.
2. Run the release workflow via `workflow_dispatch` with target `testpypi`.
3. Install from TestPyPI into a clean venv on at least Windows and Linux and
   run the smoke test.
4. Only then tag `v0.1.0` and push the tag, which publishes to PyPI and then
   crates.io.
5. crates.io needs `CARGO_REGISTRY_TOKEN` in the `crates-io` environment.

## 5. Smaller follow-ups

- **Done:** `farser top --asc` shows the rarest values first. Not implemented as
  `reversed(descending)`, which would also reverse the tie break and order keys
  backwards within a count; both directions break ties on the key ascending. The
  limit is applied after sorting, so `--asc -m 5` selects the five rarest rather
  than truncating the common ones.
- **Done:** `scan_csv` now has a streaming form, `iter_scan_csv`, and the
  `farser csv` command uses it. `scan_csv` is a thin wrapper over the same
  `stream_csv` driver, so the two cannot disagree about filtering, `limit`, or
  column projection. Reading all 3.2 M records of a 0.13 GiB CSV: peak RSS
  913 → 177 MiB, first record 16.4 s → 0.004 s, total 16.4 s → 1.8 s. The last
  figure only holds for a consumer that releases what it is given; see
  `CHANGELOG.md`. Two things came out of building it and are worth knowing:
  - The pool is entered per batch, inside `stream_csv`, rather than around the
    whole scan. The sink can block waiting for a slow consumer, and doing that
    on a rayon worker parks a thread the pool is counting on.
  - A mid-file parse error means something different when streaming: the records
    that already decoded have been handed over, so `ParseError` arrives on the
    `next()` that reaches the bad row instead of replacing the whole result.
    `tests/test_stream_csv.py` pins this.
- **Done:** `scan_json` now has a streaming form too, `iter_scan_json`, and
  `farser json` uses it. As predicted, the wave scheme in `ScanIterator` applied
  directly — JSONL is one record per line — so the per-chunk work was extracted
  from `scan_json` into `jsonl::scan_chunk` and both paths share it. Numbers and
  the honest caveat about the memory ceiling are in `CHANGELOG.md`. Two things
  that were not obvious going in:
  - The streaming memory ceiling scales with **core count**, not just batch size:
    a wave is `threads() × 4 MiB` of input expanded into `serde_json` values.
    Flat with respect to file size, which is the property that matters, but the
    constant is a few hundred MiB when the filter keeps everything. If that ever
    needs lowering, the knob is `STREAM_CHUNK_BYTES` or the wave width, and the
    cost is parallelism.
  - Under `strict`, a chunk is filtered in one pass, so its hits include lines
    *after* the malformed one. Those have to be withheld while the ones before it
    are delivered — the first version dropped the whole chunk, which meant a
    strict scan of a file smaller than one chunk returned nothing at all however
    much of it was valid. `tests/test_stream_json.py` pins both halves.
- The `chunks=` argument is exposed on the raw `_farser` module for tests but
  is deliberately absent from the public Python API. Keep it that way.
- Arrow / Polars zero-copy export is deferred to v1.1; see `CHANGELOG.md`.
