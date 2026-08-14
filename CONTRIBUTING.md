# Contributing to farser

## Getting set up

```bash
python -m venv .venv
source .venv/bin/activate        # Windows: .venv\Scripts\activate
pip install maturin pytest mypy
maturin develop --release        # --release matters; debug builds are ~20x slower
```

## The layering rule

The one structural constraint in this codebase:

> Everything under `src/` **except** `src/pybridge/` must not import PyO3.

That is what lets the engine be tested as a plain Rust library:

```bash
cargo test --no-default-features --lib   # no Python interpreter involved
```

CI enforces it with a job that has no Python installed. If you find yourself
wanting a `Python<'_>` inside `scan.rs`, the logic belongs in `pybridge`
instead.

## Before opening a pull request

```bash
cargo fmt --all
cargo clippy --all-targets --all-features -- -D warnings
cargo test --no-default-features --lib
maturin develop --release
pytest
mypy
```

## Testing expectations

Parallel scanning fails in a particular way: a line straddling a chunk boundary
gets dropped or duplicated, and only at certain file sizes with certain thread
counts. Ordinary unit tests on five-line fixtures will never see it.

So any change to chunking, line splitting, or result ordering needs a
**parity test** — see `tests/test_parity.py`, which checks farser against
Python's `re`, against grep, and against itself at eight different chunk counts.
The internal `chunks=` argument exists purely so tests can force partitioning
that would never occur naturally:

```python
from farser import _farser
reference = _farser.scan(path, pattern, chunks=1)
for chunks in (2, 3, 17, 4096):
    assert _farser.scan(path, pattern, chunks=chunks) == reference
```

New edge cases belong in both places: a Rust unit test next to the code, and a
pytest that exercises the same thing through the public API.

## Performance changes

Claims need numbers:

```bash
python bench/generate_logs.py --size 2GB
python bench/benchmark.py --markdown
```

The benchmark includes ripgrep on purpose. Beating pure Python proves nothing —
that comparison is against an interpreter loop. Landing near ripgrep is the
claim actually worth making, and if a change moves farser away from it, that
belongs in the pull request description.

## Commit and release

- Conventional-ish commit subjects (`fix:`, `feat:`, `perf:`, `docs:`) are
  appreciated but not enforced.
- Update `CHANGELOG.md` under `[Unreleased]` in the same pull request.
- Releases: bump the version in `Cargo.toml`, move the changelog section, tag
  `vX.Y.Z`, and push. The release workflow builds wheels for every platform,
  smoke-tests them, and publishes via PyPI Trusted Publishing.
- Publish to TestPyPI first (`workflow_dispatch` → `testpypi`) and install from
  there into a clean environment before tagging a real release.

## Reporting bugs

A wrong *answer* is a far more serious bug than a slow one. If farser returns
different results from `grep -a` on the same input, that is a correctness bug —
please include the file size, the pattern, and `farser.info(path)` output, since
those determine how the file was partitioned.
