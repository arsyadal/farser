"""The lazy JSONL iterator: parity with scan_json, ordering, limits, skipped."""

from __future__ import annotations

import json
import pathlib
import time

import pytest

import farser

RECORDS = 60_000


@pytest.fixture(scope="module")
def app_jsonl(tmp_path_factory: pytest.TempPathFactory) -> pathlib.Path:
    """Large enough to span several streaming chunks, so waves really wave."""
    path = tmp_path_factory.mktemp("stream_json") / "app.jsonl"
    with open(path, "w", encoding="utf-8") as handle:
        for i in range(RECORDS):
            handle.write(
                json.dumps(
                    {
                        "i": i,
                        "level": "ERROR" if i % 7 == 0 else "INFO",
                        "path": f"/api/v{i % 4}/x",
                        "latency_ms": i % 991,
                        "pad": "x" * 80,
                    }
                )
                + "\n"
            )
    return path


def test_iterator_yields_the_same_records_as_scan_json(app_jsonl: pathlib.Path) -> None:
    streamed = list(farser.iter_scan_json(app_jsonl, {"level": "ERROR"}))
    collected = farser.scan_json(app_jsonl, {"level": "ERROR"})
    assert streamed == list(collected)
    assert len(streamed) == len([i for i in range(RECORDS) if i % 7 == 0])


def test_iterator_preserves_file_order_across_waves(app_jsonl: pathlib.Path) -> None:
    """Chunks are filtered concurrently; the wave scheme is what re-orders them."""
    ids = [r["i"] for r in farser.iter_scan_json(app_jsonl, {"level": "ERROR"})]
    assert ids == sorted(ids)
    assert ids[:3] == [0, 7, 14]


def test_line_numbers_match_the_batch_api(app_jsonl: pathlib.Path) -> None:
    streamed = list(farser.iter_scan_json(app_jsonl, {"level": "ERROR"}, line_numbers=True))
    collected = farser.scan_json(app_jsonl, {"level": "ERROR"})
    assert [n for n, _ in streamed] == list(collected.line_numbers)
    assert streamed[0][0] == 1


def test_line_numbers_stay_absolute_past_the_first_chunk(app_jsonl: pathlib.Path) -> None:
    """The rebasing is per chunk, so a wrong base only shows up later in the file."""
    numbered = list(farser.iter_scan_json(app_jsonl, {"level": "ERROR"}, line_numbers=True))
    for line_no, record in numbered:
        assert line_no == record["i"] + 1


def test_limit_stops_early(app_jsonl: pathlib.Path) -> None:
    for want in (0, 1, 7, 5000):
        assert len(list(farser.iter_scan_json(app_jsonl, None, limit=want))) == want


def test_a_regex_predicate_agrees_with_the_batch_api(app_jsonl: pathlib.Path) -> None:
    where = {"path__regex": r"/api/v[13]/"}
    assert list(farser.iter_scan_json(app_jsonl, where)) == list(
        farser.scan_json(app_jsonl, where)
    )


def test_iterator_is_lazy(app_jsonl: pathlib.Path) -> None:
    """Taking one record must not require parsing the whole file.

    Compared against the collecting call rather than a clock: a ratio measures
    the property, an absolute threshold measures the machine.
    """
    start = time.perf_counter()
    next(iter(farser.iter_scan_json(app_jsonl, None)))
    lazy = time.perf_counter() - start

    start = time.perf_counter()
    farser.scan_json(app_jsonl, None)
    eager = time.perf_counter() - start

    assert lazy < eager, f"first record took {lazy:.4f}s, whole file took {eager:.4f}s"


def test_iterator_is_an_iterator(app_jsonl: pathlib.Path) -> None:
    it = farser.iter_scan_json(app_jsonl, None, limit=3)
    assert iter(it) is it
    assert len([x for x in it]) == 3
    assert list(it) == []


def test_abandoning_an_iterator_does_not_hang(app_jsonl: pathlib.Path) -> None:
    it = farser.iter_scan_json(app_jsonl, None)
    next(it)
    del it
    time.sleep(0.2)
    assert len(farser.scan_json(app_jsonl, None, limit=1)) == 1


def test_skipped_counts_malformed_lines_once_exhausted(tmp_path: pathlib.Path) -> None:
    """`.skipped` grows as the producer works, so it is only final at the end."""
    path = tmp_path / "ragged.jsonl"
    path.write_text('{"a":1}\nnot json\n{"a":2}\nalso not json\n', encoding="utf-8")

    it = farser.iter_scan_json(path, None)
    records = list(it)
    assert records == [{"a": 1}, {"a": 2}]
    assert it.skipped == 2
    # And it agrees with what the collecting call reports.
    assert farser.scan_json(path, None).skipped == 2


def test_blank_lines_are_not_counted_as_malformed(tmp_path: pathlib.Path) -> None:
    path = tmp_path / "blanks.jsonl"
    path.write_text('\n\n{"a":1}\n\n', encoding="utf-8")
    it = farser.iter_scan_json(path, None, line_numbers=True)
    assert list(it) == [(3, {"a": 1})]
    assert it.skipped == 0


def test_strict_raises_with_the_absolute_line_number(tmp_path: pathlib.Path) -> None:
    path = tmp_path / "strict.jsonl"
    path.write_text('{"a":1}\n{"a":2}\nbroken\n', encoding="utf-8")
    with pytest.raises(farser.ParseError) as caught:
        list(farser.iter_scan_json(path, None, strict=True))
    # The offending line is the third, and a chunk-local number would say 0 or 1.
    assert "3" in str(caught.value)


def test_a_late_strict_error_arrives_after_the_good_records(tmp_path: pathlib.Path) -> None:
    """Streaming cannot retract what it already handed over."""
    path = tmp_path / "late.jsonl"
    good = "".join(f'{{"i":{i}}}\n' for i in range(50_000))
    path.write_text(good + "broken\n", encoding="utf-8")

    seen = []
    with pytest.raises(farser.ParseError):
        for record in farser.iter_scan_json(path, None, strict=True):
            seen.append(record)
    assert seen, "raised without yielding anything valid"
    assert seen[0] == {"i": 0}

    # The collecting call raises with nothing in hand.
    with pytest.raises(farser.ParseError):
        farser.scan_json(path, None, strict=True)


def test_strict_withholds_records_after_the_bad_line(tmp_path: pathlib.Path) -> None:
    """Stopping at the first bad line has to mean stopping.

    A chunk is filtered in one pass, so its hits include lines *after* the
    offending one. Those must not be delivered even though they are sitting in
    the same batch, or ``strict`` would not stop anywhere.
    """
    path = tmp_path / "middle.jsonl"
    path.write_text('{"i":0}\n{"i":1}\nbroken\n{"i":3}\n', encoding="utf-8")

    seen = []
    with pytest.raises(farser.ParseError):
        for record in farser.iter_scan_json(path, None, strict=True):
            seen.append(record)
    assert seen == [{"i": 0}, {"i": 1}]


def test_errors_are_raised_at_construction_not_on_first_next(
    app_jsonl: pathlib.Path, tmp_path: pathlib.Path
) -> None:
    with pytest.raises(FileNotFoundError):
        farser.iter_scan_json(tmp_path / "missing.jsonl", None)
    with pytest.raises(farser.FilterError):
        farser.iter_scan_json(app_jsonl, {"level__contain": "ERROR"})


def test_an_empty_file_yields_nothing(tmp_path: pathlib.Path) -> None:
    path = tmp_path / "empty.jsonl"
    path.write_bytes(b"")
    assert list(farser.iter_scan_json(path, None)) == []


def test_a_bare_scalar_line_is_converted_like_the_batch_api(tmp_path: pathlib.Path) -> None:
    """Legal JSONL, if unusual: a line need not be an object."""
    path = tmp_path / "scalars.jsonl"
    path.write_text('42\n"text"\n[1,2]\n', encoding="utf-8")
    assert list(farser.iter_scan_json(path, None)) == list(farser.scan_json(path, None))
