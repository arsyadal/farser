"""The lazy CSV iterator: parity with scan_csv, laziness, limits, errors."""

from __future__ import annotations

import pathlib
import time
from typing import Callable

import pytest

import farser

# Comfortably more than one internal batch (8192 records), so the tests below
# actually exercise the batch boundary rather than a single hand-off.
RECORDS = 20_000


@pytest.fixture(scope="module")
def sales_csv(tmp_path_factory: pytest.TempPathFactory) -> pathlib.Path:
    path = tmp_path_factory.mktemp("stream_csv") / "sales.csv"
    # Binary, like every other fixture in this suite: text mode would rewrite
    # every \n as \r\n on Windows and the fixture would not be the same file on
    # all three platforms.
    rows = ["id,region,total"]
    rows += [f"{i},{'EU' if i % 3 == 0 else 'US'},{i % 977}" for i in range(RECORDS)]
    path.write_bytes(("\n".join(rows) + "\n").encode("utf-8"))
    return path


def test_iterator_yields_the_same_records_as_scan_csv(sales_csv: pathlib.Path) -> None:
    streamed = list(farser.iter_scan_csv(sales_csv, {"region": "EU"}))
    collected = farser.scan_csv(sales_csv, {"region": "EU"})
    assert streamed == list(collected)
    assert len(streamed) == len([i for i in range(RECORDS) if i % 3 == 0])


def test_iterator_preserves_file_order_across_batches(sales_csv: pathlib.Path) -> None:
    ids = [int(r["id"]) for r in farser.iter_scan_csv(sales_csv, {"region": "EU"})]
    assert ids == sorted(ids)
    assert ids[:3] == [0, 3, 6]


def test_record_numbers_match_the_batch_api(sales_csv: pathlib.Path) -> None:
    streamed = list(farser.iter_scan_csv(sales_csv, {"region": "EU"}, record_numbers=True))
    collected = farser.scan_csv(sales_csv, {"region": "EU"})
    assert [n for n, _ in streamed] == list(collected.line_numbers)
    # 1-based, and the header does not count.
    assert streamed[0][0] == 1


def test_limit_is_counted_across_batches(sales_csv: pathlib.Path) -> None:
    """A limit larger than one batch is where a per-batch counter would break."""
    for want in (0, 1, 7, 8192, 8193, 9000):
        got = list(farser.iter_scan_csv(sales_csv, None, limit=want))
        assert len(got) == want, f"limit={want}"


def test_columns_are_projected(sales_csv: pathlib.Path) -> None:
    first = next(iter(farser.iter_scan_csv(sales_csv, None, columns=["id", "total"])))
    assert set(first) == {"id", "total"}


def test_iterator_is_lazy(sales_csv: pathlib.Path) -> None:
    """Taking one record must not require decoding the whole file.

    Compared against the collecting call rather than against a clock: an
    absolute threshold measures the machine, while the ratio measures the
    property under test.
    """
    start = time.perf_counter()
    next(iter(farser.iter_scan_csv(sales_csv, None)))
    lazy = time.perf_counter() - start

    start = time.perf_counter()
    farser.scan_csv(sales_csv, None)
    eager = time.perf_counter() - start

    assert lazy < eager, f"first record took {lazy:.4f}s, whole file took {eager:.4f}s"


def test_iterator_is_an_iterator(sales_csv: pathlib.Path) -> None:
    it = farser.iter_scan_csv(sales_csv, None, limit=3)
    assert iter(it) is it
    assert len([x for x in it]) == 3
    # Exhausted iterators stay exhausted.
    assert list(it) == []


def test_abandoning_an_iterator_does_not_hang(sales_csv: pathlib.Path) -> None:
    """Dropping the iterator early must let the producer thread finish.

    The producer writes into a bounded queue. If nobody drains it and the send
    error is ignored, the thread parks forever and the process never exits.
    """
    it = farser.iter_scan_csv(sales_csv, None)
    next(it)
    del it
    time.sleep(0.2)
    assert len(farser.scan_csv(sales_csv, None, limit=1)) == 1


def test_errors_are_raised_at_construction_not_on_first_next(
    sales_csv: pathlib.Path, tmp_path: pathlib.Path
) -> None:
    """Everything knowable up front should blow up where it was written."""
    with pytest.raises(FileNotFoundError):
        farser.iter_scan_csv(tmp_path / "missing.csv", None)
    # A near-miss on an operator name. `total__grt` would *not* qualify: "grt"
    # is more than one edit from every operator of three characters or more, so
    # it is taken as a plain field name on purpose.
    with pytest.raises(farser.FilterError):
        farser.iter_scan_csv(sales_csv, {"region__contain": "EU"})
    # A column that is not in the header is knowable from the header alone, so
    # it must not wait for the first record.
    with pytest.raises(farser.FilterError):
        farser.iter_scan_csv(sales_csv, None, columns=["nope"])


def test_a_headerless_file_uses_positional_names(
    make_file: Callable[..., pathlib.Path]
) -> None:
    path = make_file("1,EU\n2,US\n", name="headerless.csv")
    got = list(farser.iter_scan_csv(path, {"c1": "EU"}, has_header=False))
    assert got == [{"c0": "1", "c1": "EU"}]


def test_a_custom_delimiter_is_honoured(make_file: Callable[..., pathlib.Path]) -> None:
    path = make_file("a\tb\n1\t2\n", name="tabs.csv")
    assert list(farser.iter_scan_csv(path, None, delimiter="\t")) == [{"a": "1", "b": "2"}]


def test_a_quoted_newline_does_not_split_the_record(
    make_file: Callable[..., pathlib.Path]
) -> None:
    # This newline is *inside* a quoted field. Written in text mode on Windows it
    # would become \r\n, farser would faithfully return the \r\n the file really
    # contains, and the assertion would be about the test's own encoding rather
    # than about record splitting. Hence `make_file`, which writes bytes.
    path = make_file(b'a,b\n"one\ntwo",3\n', name="quoted.csv")
    assert list(farser.iter_scan_csv(path, None)) == [{"a": "one\ntwo", "b": "3"}]


def test_a_late_parse_error_arrives_after_the_good_records(
    make_file: Callable[..., pathlib.Path]
) -> None:
    """Streaming changes what a mid-file error means, and that is worth pinning.

    ``scan_csv`` raises and the caller gets nothing. The iterator has already
    handed over everything that decoded cleanly, so the error can only surface on
    the ``next()`` that reaches the bad row — records are not retracted.
    """
    path = make_file(
        b"a,b\n" + b"".join(f"{i},ok\n".encode() for i in range(9000)) + b"\xff\xfe,bad\n",
        name="late.csv",
    )

    seen = []
    with pytest.raises(farser.ParseError):
        for record in farser.iter_scan_csv(path, None):
            seen.append(record)
    assert seen, "the iterator raised without yielding anything decodable"
    assert seen[0] == {"a": "0", "b": "ok"}

    # The collecting call sees the same failure, just with nothing in hand.
    with pytest.raises(farser.ParseError):
        farser.scan_csv(path, None)


def test_an_empty_file_yields_nothing(make_file: Callable[..., pathlib.Path]) -> None:
    path = make_file(b"", name="empty.csv")
    assert list(farser.iter_scan_csv(path, None)) == []
