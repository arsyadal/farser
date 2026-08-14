"""Line scanning: matching, ordering, limits, and the awkward file shapes."""

from __future__ import annotations

import pathlib

import pytest

import farser


def test_scan_returns_matches_in_file_order(access_log: pathlib.Path) -> None:
    got = farser.scan(access_log, r"HTTP/1\.1\" 5\d{2}")
    assert got == [
        'POST /api/v1/pay HTTP/1.1" 500 64',
        'POST /api/v2/pay HTTP/1.1" 503 64',
    ]


def test_scan_accepts_str_bytes_and_pathlike(access_log: pathlib.Path) -> None:
    expected = farser.count(access_log, "200")
    assert farser.count(str(access_log), "200") == expected
    assert farser.count(str(access_log).encode(), "200") == expected


def test_line_numbers_are_one_based(access_log: pathlib.Path) -> None:
    assert farser.scan(access_log, "500", line_numbers=True) == [
        (3, 'POST /api/v1/pay HTTP/1.1" 500 64')
    ]


def test_as_bytes_returns_exact_bytes(make_file) -> None:
    path = make_file(b"clean ERROR line\ndirty \xff\xfe ERROR line\n")
    got = farser.scan(path, "ERROR", as_bytes=True)
    assert got == [b"clean ERROR line", b"dirty \xff\xfe ERROR line"]


def test_invalid_utf8_lines_are_matched_not_skipped(make_file) -> None:
    """The failure mode this library was designed around.

    Decoding line-by-line and dropping what fails to decode loses real log
    entries without a word of warning.
    """
    path = make_file(b"ok\n\xff\xfe ERROR here\nok2\n")
    assert farser.count(path, "ERROR") == 1
    assert farser.scan(path, "ERROR")[0].endswith("ERROR here")


def test_literal_mode_treats_metacharacters_literally(make_file) -> None:
    path = make_file(["a.c", "abc"])
    assert farser.scan(path, "a.c", regex=False) == ["a.c"]
    assert sorted(farser.scan(path, "a.c", regex=True)) == ["a.c", "abc"]


def test_ignore_case(access_log: pathlib.Path) -> None:
    assert farser.count(access_log, "get", ignore_case=True) == 3
    assert farser.count(access_log, "get") == 0
    assert farser.count(access_log, "get", regex=False, ignore_case=True) == 3


def test_invert_returns_the_complement(access_log: pathlib.Path) -> None:
    total = farser.count(access_log, "", regex=False)
    matched = farser.count(access_log, "200")
    assert farser.count(access_log, "200", invert=True) == total - matched


@pytest.mark.parametrize("limit", [0, 1, 2, 3, 100])
def test_limit_takes_the_first_matches(make_file, limit: int) -> None:
    path = make_file([f"MATCH {i}" for i in range(50)])
    got = farser.scan(path, "MATCH", limit=limit)
    assert got == [f"MATCH {i}" for i in range(min(limit, 50))]


def test_scan_and_count_agree(make_file) -> None:
    path = make_file([f"row {i} {'hit' if i % 5 == 0 else 'miss'}" for i in range(1000)])
    assert len(farser.scan(path, "hit")) == farser.count(path, "hit")


def test_empty_file(make_file) -> None:
    path = make_file(b"")
    assert farser.scan(path, "anything") == []
    assert farser.count(path, "anything") == 0
    assert farser.info(path).lines == 0


def test_single_byte_file(make_file) -> None:
    path = make_file(b"x")
    assert farser.scan(path, "x") == ["x"]
    assert farser.info(path).lines == 1


def test_final_line_without_a_trailing_newline(make_file) -> None:
    path = make_file(b"alpha\nbeta")
    assert farser.scan(path, "beta", line_numbers=True) == [(2, "beta")]
    assert farser.info(path).lines == 2


def test_crlf_endings_are_stripped(make_file) -> None:
    path = make_file(b"alpha\r\nbeta\r\n")
    assert farser.scan(path, "beta") == ["beta"]


def test_blank_lines_are_preserved_but_not_invented(make_file) -> None:
    path = make_file(b"a\n\nb\n")
    assert farser.info(path).lines == 3
    assert farser.count(path, "", regex=False) == 3


def test_a_very_long_single_line(make_file) -> None:
    path = make_file(b"x" * (8 * 1024 * 1024) + b"NEEDLE\n")
    assert farser.scan(path, "NEEDLE", line_numbers=True)[0][0] == 1


def test_file_larger_than_the_mmap_threshold_is_mapped(make_file) -> None:
    """Exercises the memory-mapped path, not just the small-file read path."""
    path = make_file([f"row {i} payload payload payload" for i in range(20_000)])
    assert farser.info(path).memory_mapped is True
    assert farser.count(path, r"row 19999\b") == 1


def test_mmap_false_produces_identical_results(make_file) -> None:
    path = make_file([f"row {i} {'hit' if i % 3 == 0 else 'x'}" for i in range(20_000)])
    assert farser.scan(path, "hit", mmap=False) == farser.scan(path, "hit", mmap=True)
    assert farser.info(path, mmap=False).memory_mapped is False


def test_unicode_path(tmp_path: pathlib.Path) -> None:
    path = tmp_path / "日本語 café.log"
    path.write_bytes(b"ERROR here\n")
    assert farser.count(path, "ERROR") == 1


def test_unicode_content_round_trips(make_file) -> None:
    path = make_file("café ERROR\nsushi 寿司 ERROR\n")
    assert farser.scan(path, "ERROR") == ["café ERROR", "sushi 寿司 ERROR"]


def test_count_by_builds_a_histogram(access_log: pathlib.Path) -> None:
    assert farser.count_by(access_log, r"\" (\d{3}) ") == {"200": 2, "404": 1, "500": 1, "503": 1}


def test_count_by_group_zero_is_the_whole_match(make_file) -> None:
    path = make_file(["a=1", "a=1", "a=2"])
    assert farser.count_by(path, r"a=\d", group=0) == {"a=1": 2, "a=2": 1}
