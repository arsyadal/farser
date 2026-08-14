"""Error behaviour: what farser raises, and that it raises rather than lies."""

from __future__ import annotations

import pathlib

import pytest

import farser


def test_missing_file_raises_the_standard_exception(tmp_path: pathlib.Path) -> None:
    """A missing file should be catchable without knowing farser exists."""
    with pytest.raises(FileNotFoundError):
        farser.scan(tmp_path / "nope.log", "x")


def test_directory_instead_of_a_file(tmp_path: pathlib.Path) -> None:
    with pytest.raises(OSError):
        farser.scan(tmp_path, "x")


def test_invalid_regex_raises_pattern_error(access_log: pathlib.Path) -> None:
    with pytest.raises(farser.PatternError):
        farser.scan(access_log, "(unclosed")


def test_pattern_error_message_names_the_pattern(access_log: pathlib.Path) -> None:
    with pytest.raises(farser.PatternError) as excinfo:
        farser.scan(access_log, "a{99999999}{9999999}")
    assert "a{99999999}" in str(excinfo.value)


def test_invalid_regex_inside_a_filter_raises(jsonl_file: pathlib.Path) -> None:
    with pytest.raises(farser.PatternError):
        farser.scan_json(jsonl_file, {"path__regex": "(unclosed"})


def test_every_error_shares_one_base_class() -> None:
    for exc in (
        farser.PatternError,
        farser.FilterError,
        farser.ParseError,
        farser.FileError,
    ):
        assert issubclass(exc, farser.FarserError)
    assert issubclass(farser.FarserError, Exception)


def test_operator_typos_are_reported_with_a_suggestion(jsonl_file: pathlib.Path) -> None:
    with pytest.raises(farser.FilterError) as excinfo:
        farser.scan_json(jsonl_file, {"latency_ms__gte_": 1})
    assert "did you mean" in str(excinfo.value)


def test_operator_value_types_are_validated(jsonl_file: pathlib.Path) -> None:
    with pytest.raises(farser.FilterError):
        farser.scan_json(jsonl_file, {"latency_ms__gt": "not a number"})
    with pytest.raises(farser.FilterError):
        farser.scan_json(jsonl_file, {"level__in": "ERROR"})
    with pytest.raises(farser.FilterError):
        farser.scan_json(jsonl_file, {"level__exists": 1})


def test_count_by_needs_a_group_that_exists(access_log: pathlib.Path) -> None:
    with pytest.raises(farser.FilterError):
        farser.count_by(access_log, r"(\d{3})", group=9)


def test_argument_types_are_checked_before_the_scan(access_log: pathlib.Path) -> None:
    with pytest.raises(TypeError):
        farser.scan(access_log, 123)  # type: ignore[arg-type]
    with pytest.raises(TypeError):
        farser.scan(None, "x")  # type: ignore[arg-type]
    with pytest.raises(TypeError):
        farser.scan(access_log, "x", limit="10")  # type: ignore[arg-type]
    with pytest.raises(TypeError):
        farser.scan_json(access_log, where=["not", "a", "mapping"])  # type: ignore[arg-type]


def test_negative_limit_is_rejected(access_log: pathlib.Path) -> None:
    with pytest.raises(ValueError):
        farser.scan(access_log, "x", limit=-1)


def test_non_serialisable_filter_values_are_reported_clearly(
    jsonl_file: pathlib.Path,
) -> None:
    with pytest.raises(farser.FilterError) as excinfo:
        farser.scan_json(jsonl_file, {"when": object()})
    assert "JSON-compatible" in str(excinfo.value)


def test_set_threads_validates_its_argument() -> None:
    with pytest.raises(ValueError):
        farser.set_threads(0)
    with pytest.raises(TypeError):
        farser.set_threads("4")  # type: ignore[arg-type]


def test_set_threads_after_first_use_is_refused(access_log: pathlib.Path) -> None:
    """The pool is built once; pretending otherwise would silently do nothing."""
    farser.count(access_log, "x")  # force the pool into existence
    with pytest.raises(farser.FarserError):
        farser.set_threads(2)
