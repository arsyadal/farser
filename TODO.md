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

## 2. Close the throughput gap to ripgrep

**Priority: high.** The benchmark has been run and the numbers are in
`README.md`. They are worse than the project's own stated claim — "landing near
ripgrep is the real claim" — and the cause is now known.

On a 2 GiB nginx log, 8 threads:

| | Throughput |
|---|---|
| ripgrep | 1.86 GiB/s |
| farser, regex `HTTP/1\.1" 5\d{2}` | 0.70 GiB/s |
| farser, plain literal `HTTP/1.1"` | 0.67 GiB/s |

The literal case is the diagnosis: dropping the regex entirely buys almost
nothing, so the regex engine is not the bottleneck. What costs is the shape of
the scan — `lines()` splits every one of the 18.8 M lines and `accepts()` is
called on each. ripgrep instead searches the whole chunk for candidate matches
and only resolves line boundaries around the hits it finds, so non-matching
regions are skipped by SIMD rather than walked line by line.

The fix is to invert that inner loop in `agg::count` and `scan::scan`: search
the chunk buffer, then expand each hit outwards to its surrounding newlines.
`memchr::memrchr`/`memchr` give both boundaries directly. `invert=True` still
needs the line-by-line path, since it has to enumerate every line by
definition.

Expect this to matter most for selective patterns — the benchmark's 5xx filter
matches 2 % of lines, so 98 % of the work is currently pure overhead.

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
