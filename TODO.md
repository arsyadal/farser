# farser — state of play and what is left

Written so work can resume on a different machine. Everything below reflects
the repository as committed.

## Where things stand

**Done and verified.**

| Area | Status |
|---|---|
| Rust core (`source`, `matcher`, `scan`, `agg`, `predicate`, `jsonl`, `csvfilter`) | 71 unit tests passing, no PyO3 dependency |
| PyO3 bindings, exceptions, streaming iterator | working |
| Python layer, type stubs, `py.typed`, CLI | working |
| Test suite | 122 pytest tests passing |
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

## 2. Performance: one defect fixed, two still open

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

### Still open: `count_by` allocates per match

`count_by` barely moved (0.62 → 0.90 GiB/s) because it builds an owned `String`
per matching line and inserts it into a `HashMap`. Interning the capture bytes,
or keying the map on `&[u8]` and only converting at the end, is the fix.

### Still open: `PredicateSet` shares a regex the same way

`Op::Regex` in `predicate.rs` is shared across the parallel loops in
`jsonl.rs` and `csvfilter.rs`, which is exactly the defect fixed above. It only
bites when a `__regex` filter is used, which is why it was not caught by the
line-scanning benchmark.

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

- `farser top` sorts by descending count then key; there is no `--asc`.
- `scan_csv` has no streaming equivalent of `iter_scan`; a large CSV result set
  still materialises fully.
- The `chunks=` argument is exposed on the raw `_farser` module for tests but
  is deliberately absent from the public Python API. Keep it that way.
- Arrow / Polars zero-copy export is deferred to v1.1; see `CHANGELOG.md`.
