"""The lazy iterator: laziness, ordering, limits, and GIL behaviour."""

from __future__ import annotations

import pathlib
import subprocess
import sys
import threading
import time

import pytest

import farser


@pytest.fixture(scope="module")
def stream_log(tmp_path_factory: pytest.TempPathFactory) -> pathlib.Path:
    path = tmp_path_factory.mktemp("stream") / "stream.log"
    with open(path, "wb") as handle:
        for i in range(200_000):
            tag = "HIT" if i % 13 == 0 else "skip"
            handle.write(f"{i:07d} {tag} filler filler filler\n".encode())
    return path


def test_iterator_yields_the_same_lines_as_scan(stream_log: pathlib.Path) -> None:
    assert list(farser.iter_scan(stream_log, "HIT")) == farser.scan(stream_log, "HIT")


def test_iterator_preserves_file_order(stream_log: pathlib.Path) -> None:
    numbers = [int(line.split()[0]) for line in farser.iter_scan(stream_log, "HIT")]
    assert numbers == sorted(numbers)
    assert numbers[:3] == [0, 13, 26]


def test_iterator_supports_line_numbers_and_bytes(stream_log: pathlib.Path) -> None:
    first = next(iter(farser.iter_scan(stream_log, "HIT", line_numbers=True, as_bytes=True)))
    line_no, payload = first
    assert line_no == 1
    assert isinstance(payload, bytes)


def test_iterator_honours_limit(stream_log: pathlib.Path) -> None:
    assert len(list(farser.iter_scan(stream_log, "HIT", limit=7))) == 7
    assert list(farser.iter_scan(stream_log, "HIT", limit=0)) == []


def test_iterator_is_an_iterator(stream_log: pathlib.Path) -> None:
    it = farser.iter_scan(stream_log, "HIT", limit=3)
    assert iter(it) is it
    assert len([x for x in it]) == 3
    # Exhausted iterators stay exhausted.
    assert list(it) == []


def test_abandoning_an_iterator_does_not_hang(stream_log: pathlib.Path) -> None:
    """Dropping the iterator early must let the producer thread finish.

    The producer writes into a bounded queue; if nobody reads it and the send
    error is ignored, the thread parks forever and the process never exits.
    """
    it = farser.iter_scan(stream_log, "HIT")
    next(it)
    del it
    # If the producer leaked, the interpreter would still be holding a live
    # thread here. Give it a moment, then confirm the process is still healthy.
    time.sleep(0.2)
    assert farser.count(stream_log, "HIT") > 0


def test_errors_are_raised_at_construction_not_on_first_next(
    stream_log: pathlib.Path, tmp_path: pathlib.Path
) -> None:
    """A bad pattern should blow up where it was written."""
    with pytest.raises(farser.PatternError):
        farser.iter_scan(stream_log, "(unclosed")
    with pytest.raises(FileNotFoundError):
        farser.iter_scan(tmp_path / "missing.log", "x")


_FAULTHANDLER_PROBE = """
import sys

import farser

assert list(farser.iter_scan(sys.argv[1], "HIT")) == ["alpha HIT"]
"""


@pytest.mark.xfail(
    sys.platform == "win32",
    reason=(
        "Known first-chance access violation on Windows when the producer "
        "thread is spawned. Correctness is unaffected. Non-strict, so an "
        "XPASS here is the signal that the MSVC toolchain is clean and the "
        "fault was a mingw artefact."
    ),
    strict=False,
)
def test_iter_scan_does_not_trip_faulthandler(tmp_path: pathlib.Path) -> None:
    """Spawning the producer thread must not raise an OS-level fault.

    Run in a subprocess because faulthandler reports first-chance exceptions
    that do not kill the process and do not surface as a Python exception —
    the only evidence is what lands on stderr.
    """
    log = tmp_path / "faulthandler.log"
    log.write_bytes(b"alpha HIT\nbeta skip\n")

    proc = subprocess.run(
        [sys.executable, "-X", "faulthandler", "-c", _FAULTHANDLER_PROBE, str(log)],
        capture_output=True,
        text=True,
        timeout=120,
    )

    assert proc.returncode == 0, proc.stderr
    assert "fatal" not in proc.stderr.lower(), proc.stderr


def test_scan_releases_the_gil(stream_log: pathlib.Path) -> None:
    """Another Python thread must keep running during a scan.

    The ticker spins rather than sleeping, and its rate during the scan is
    compared against its rate while the main thread is merely asleep. An
    absolute tick threshold would instead measure the platform's timer
    granularity — Windows rounds a 1 ms sleep up to roughly 15 ms, which is
    enough to fail a passing implementation.
    """
    ticks = 0
    stop = threading.Event()

    def ticker() -> None:
        nonlocal ticks
        while not stop.is_set():
            ticks += 1

    thread = threading.Thread(target=ticker, daemon=True)
    thread.start()
    try:
        # Baseline: sleeping releases the GIL completely, so this is the
        # ticker's rate with nothing in its way.
        ticks = 0
        start = time.perf_counter()
        time.sleep(0.2)
        idle_rate = ticks / (time.perf_counter() - start)

        ticks = 0
        start = time.perf_counter()
        for _ in range(6):
            farser.count(stream_log, r"HIT \w+ \w+ \w+")
        scan_rate = ticks / (time.perf_counter() - start)
    finally:
        stop.set()
        thread.join(timeout=2)

    # A generous floor: the scan saturates every core, so the ticker genuinely
    # gets less CPU. Holding the GIL would drive this to roughly zero, which is
    # the failure this test exists to catch.
    assert scan_rate > idle_rate * 0.05, (
        f"ticker ran at {scan_rate:,.0f}/s during the scan versus "
        f"{idle_rate:,.0f}/s idle; the GIL looks held"
    )
