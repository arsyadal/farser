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
| Test suite | 121 pytest tests passing |
| `cargo fmt` / `cargo clippy -D warnings` | clean |
| Docs: README, CHANGELOG, CONTRIBUTING | written |
| CI + release workflows | written, **never executed** |
| Name availability: `farser` on PyPI and crates.io | both free as of 2026-08-14 |

**Not done.** See the numbered items below.

## Setting up on a new machine

```bash
git clone https://github.com/arsyadal/farser.git
cd farser
python -m venv .venv
.venv/Scripts/activate          # Windows;  source .venv/bin/activate elsewhere
pip install maturin pytest mypy

cargo test --no-default-features --lib   # core, no Python needed
maturin develop --release
pytest -q
```

Requires a Rust toolchain (1.74+) and Python 3.9+.

---

## 1. Unresolved: first-chance access violation in `iter_scan` (Windows)

**Priority: highest.** This is the only known open defect.

### Symptom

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

### Also worth checking

This machine's host toolchain was `x86_64-pc-windows-gnu` while CPython is
MSVC-built — a mix known to be fragile. The MSVC toolchain was installed but
unusable locally (no MSVC linker libraries), so **the MSVC build was never
tested**. Release wheels are built with MSVC in CI, so reproducing there is the
other half of the answer. Try first on a machine with Visual Studio Build
Tools:

```bash
RUSTUP_TOOLCHAIN=stable-x86_64-pc-windows-msvc maturin develop --release
```

If MSVC is clean, the fault is a mingw artifact and the fix is documentation,
not code. If MSVC also faults, keep bisecting the captures.

### Regression guard to add once understood

A test that runs `iter_scan` in a subprocess with `-X faulthandler` and asserts
stderr contains no `fatal exception`. It should be a hard requirement on
Linux/macOS and, until this is resolved, a non-strict xfail on Windows.

---

## 2. Run the benchmark and fill in the README table

`README.md` has a `<!-- BENCHMARK:START -->` placeholder that still needs real
numbers.

```bash
python bench/generate_logs.py --size 2GB
python bench/benchmark.py --markdown
```

Install ripgrep first (`winget install BurntSushi.ripgrep.MSVC`, `brew install
ripgrep`, `apt install ripgrep`). The harness compares Python `re`, grep,
ripgrep, and farser. Paste the emitted Markdown between the placeholder
comments, keeping the machine-spec footnote.

## 3. Exercise CI

Neither workflow has ever run. Push and watch:

- `.github/workflows/ci.yml` — fmt, clippy, core tests without Python, then
  build + pytest + mypy across Ubuntu/macOS/Windows on Python 3.9 and 3.13,
  plus an MSRV check.
- Expect first-run breakage in the MSRV job (`rust-version = "1.74"` in
  `Cargo.toml` is an estimate — `div_ceil` and `is_some_and` are used, both
  1.70+, but the dependency tree may demand more). Raise it to whatever
  actually compiles.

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
