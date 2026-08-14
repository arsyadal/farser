"""Parity checks — the tests that would catch a chunk-boundary bug.

Parallel scanning fails in a specific, nasty way: a line that sits across a
chunk boundary gets dropped or duplicated, and only for certain file sizes and
thread counts. Unit tests on small inputs will not find that. These will.

Two independent oracles are used: Python's own ``re`` module over the same file,
and a run of farser forced onto a single chunk.
"""

from __future__ import annotations

import pathlib
import re
import subprocess
import shutil
from typing import List

import pytest

import farser
from farser import _farser


def _python_reference(path: pathlib.Path, pattern: str) -> List[str]:
    """What the answer should be, computed the slow obvious way."""
    compiled = re.compile(pattern.encode())
    out = []
    with open(path, "rb") as handle:
        for raw in handle:
            line = raw.rstrip(b"\n").rstrip(b"\r")
            if compiled.search(line):
                out.append(line)
    return out


@pytest.fixture(scope="module")
def big_log(tmp_path_factory: pytest.TempPathFactory) -> pathlib.Path:
    """A file large enough to be split across many chunks.

    Line lengths vary so boundaries do not land at regular offsets, and matches
    are seeded densely enough that a dropped chunk edge shows up immediately.
    """
    path = tmp_path_factory.mktemp("parity") / "big.log"
    with open(path, "wb") as handle:
        for i in range(300_000):
            padding = "y" * (i % 37)
            tag = "MATCH" if i % 11 == 0 else "plain"
            handle.write(f"{i:07d} {tag} {padding}\n".encode())
    return path


@pytest.mark.parametrize("chunks", [0, 1, 2, 3, 5, 17, 64, 4096])
def test_chunk_count_never_changes_the_answer(big_log: pathlib.Path, chunks: int) -> None:
    """Same file, wildly different partitioning, identical output."""
    reference = _farser.scan(big_log, "MATCH", chunks=1, as_bytes=True)
    got = _farser.scan(big_log, "MATCH", chunks=chunks, as_bytes=True)
    assert got == reference
    assert _farser.count(big_log, "MATCH", chunks=chunks) == len(reference)


def test_matches_python_re_exactly(big_log: pathlib.Path) -> None:
    assert farser.scan(big_log, "MATCH", as_bytes=True) == _python_reference(big_log, "MATCH")


def test_line_numbers_match_python(big_log: pathlib.Path) -> None:
    numbered = farser.scan(big_log, "MATCH", line_numbers=True, limit=5000)
    expected = [i + 1 for i in range(300_000) if i % 11 == 0][:5000]
    assert [n for n, _ in numbered] == expected


def test_streaming_matches_batch(big_log: pathlib.Path) -> None:
    """The iterator uses a different chunking strategy; it must still agree."""
    batch = farser.scan(big_log, "MATCH", as_bytes=True)
    streamed = list(farser.iter_scan(big_log, "MATCH", as_bytes=True))
    assert streamed == batch


def test_streaming_line_numbers_match_batch(big_log: pathlib.Path) -> None:
    batch = farser.scan(big_log, "MATCH", line_numbers=True)
    streamed = list(farser.iter_scan(big_log, "MATCH", line_numbers=True))
    assert streamed == batch


@pytest.mark.parametrize(
    "size",
    # Sizes clustered around the internal 64 KiB mmap threshold and the 256 KiB
    # minimum chunk size, where off-by-one errors like to hide.
    [0, 1, 2, 1024, 65_535, 65_536, 65_537, 262_143, 262_144, 262_145, 1_000_003],
)
def test_awkward_file_sizes(tmp_path: pathlib.Path, size: int) -> None:
    path = tmp_path / f"sized_{size}.log"
    # Fill with a repeating 8-byte line, truncated to exactly `size` bytes, so
    # the final line is usually incomplete.
    body = (b"abcdefg\n" * (size // 8 + 1))[:size]
    path.write_bytes(body)

    expected = _python_reference(path, "abc")
    assert farser.scan(path, "abc", as_bytes=True) == expected
    assert farser.count(path, "abc") == len(expected)


@pytest.mark.skipif(shutil.which("grep") is None, reason="grep is not installed")
def test_agrees_with_grep(big_log: pathlib.Path) -> None:
    """Cross-check against a tool nobody suspects of being wrong."""
    result = subprocess.run(
        ["grep", "-a", "-c", "MATCH", str(big_log)],
        capture_output=True,
        text=True,
        check=True,
    )
    assert farser.count(big_log, "MATCH") == int(result.stdout.strip())
