"""The command line interface."""

from __future__ import annotations

import json
import pathlib

import pytest

from farser.__main__ import main


def run(capsys: pytest.CaptureFixture, *argv: str) -> tuple[int, str, str]:
    code = main(list(argv))
    captured = capsys.readouterr()
    return code, captured.out, captured.err


def test_scan_prints_matching_lines(capsys, access_log: pathlib.Path) -> None:
    # Anchored on the quote and space so response *sizes* like "512" do not
    # count as status codes.
    code, out, _ = run(capsys, "scan", str(access_log), r"\" 5\d{2} ")
    assert code == 0
    assert out.splitlines() == [
        'POST /api/v1/pay HTTP/1.1" 500 64',
        'POST /api/v2/pay HTTP/1.1" 503 64',
    ]


def test_scan_with_line_numbers(capsys, access_log: pathlib.Path) -> None:
    _, out, _ = run(capsys, "scan", str(access_log), "500", "--line-numbers")
    assert out.startswith("3:POST /api/v1/pay")


def test_scan_literal_and_limit(capsys, access_log: pathlib.Path) -> None:
    _, out, _ = run(capsys, "scan", str(access_log), "HTTP/1.1", "-F", "-m", "2")
    assert len(out.splitlines()) == 2


def test_count_exit_code_signals_no_match(capsys, access_log: pathlib.Path) -> None:
    """Mirrors grep, so shell scripts can branch on the exit status."""
    code, out, _ = run(capsys, "count", str(access_log), "500")
    assert (code, out.strip()) == (0, "1")

    code, out, _ = run(capsys, "count", str(access_log), "nothing-here")
    assert (code, out.strip()) == (1, "0")


def test_top_renders_a_table(capsys, access_log: pathlib.Path) -> None:
    code, out, _ = run(capsys, "top", str(access_log), r"\" (\d{3}) ")
    assert code == 0
    # Sorted by descending count, then by key.
    assert out.splitlines()[0].startswith("200")


def test_top_asc_shows_the_rarest_first(capsys, access_log: pathlib.Path) -> None:
    """`--asc` is not the descending order reversed.

    Ties break on the key in both directions, so the rarest counts (404, 500,
    503 — one each) come out in ascending key order, not descending. Reversing
    the whole list would put 503 first.
    """
    code, out, _ = run(capsys, "top", str(access_log), r"\" (\d{3}) ", "--asc")
    assert code == 0
    keys = [line.split()[0] for line in out.splitlines()]
    assert keys == ["404", "500", "503", "200"]


def test_top_asc_with_limit_takes_the_rarest(capsys, access_log: pathlib.Path) -> None:
    """The limit applies after sorting, so it selects rather than truncates."""
    _, out, _ = run(capsys, "top", str(access_log), r"\" (\d{3}) ", "--asc", "-m", "1")
    assert [line.split()[0] for line in out.splitlines()] == ["404"]


def test_top_json_output(capsys, access_log: pathlib.Path) -> None:
    _, out, _ = run(capsys, "top", str(access_log), r"\" (\d{3}) ", "--json")
    assert json.loads(out) == {"200": 2, "404": 1, "500": 1, "503": 1}


def test_json_where_values_are_typed(capsys, jsonl_file: pathlib.Path) -> None:
    """``status=500`` must filter on the number, not the string."""
    code, out, _ = run(capsys, "json", str(jsonl_file), "--where", "status=500")
    assert code == 0
    rows = [json.loads(line) for line in out.splitlines()]
    assert [r["path"] for r in rows] == ["/api/v1/pay", "/api/v2/pay"]


def test_json_multiple_where_clauses(capsys, jsonl_file: pathlib.Path) -> None:
    _, out, _ = run(
        capsys,
        "json",
        str(jsonl_file),
        "--where",
        "status=500",
        "--where",
        "latency_ms__gt=100",
    )
    assert len(out.splitlines()) == 1


def test_json_reports_skipped_lines_on_stderr(capsys, make_file) -> None:
    path = make_file(['{"a":1}', "broken"], name="mixed.jsonl")
    _, out, err = run(capsys, "json", str(path))
    assert len(out.splitlines()) == 1
    assert "skipped 1" in err


def test_json_quiet_suppresses_the_notice(capsys, make_file) -> None:
    path = make_file(['{"a":1}', "broken"], name="mixed.jsonl")
    _, _, err = run(capsys, "json", str(path), "--quiet")
    assert err == ""


def test_csv_columns_and_where(capsys, csv_file: pathlib.Path) -> None:
    _, out, _ = run(
        capsys, "csv", str(csv_file), "--where", "region=EU", "--columns", "name"
    )
    assert [json.loads(line) for line in out.splitlines()] == [
        {"name": "alpha"},
        {"name": "gamma, ltd"},
    ]


def test_info_text_and_json(capsys, access_log: pathlib.Path) -> None:
    code, out, _ = run(capsys, "info", str(access_log))
    assert code == 0
    assert "lines" in out

    _, out, _ = run(capsys, "info", str(access_log), "--json")
    payload = json.loads(out)
    assert payload["lines"] == 5
    assert payload["size_bytes"] > 0


def test_missing_file_is_a_clean_error_not_a_traceback(capsys, tmp_path) -> None:
    code, _, err = run(capsys, "count", str(tmp_path / "nope.log"), "x")
    assert code == 2
    assert err.startswith("farser:")
    assert "Traceback" not in err


def test_bad_pattern_is_a_clean_error(capsys, access_log: pathlib.Path) -> None:
    code, _, err = run(capsys, "scan", str(access_log), "(unclosed")
    assert code == 2
    assert err.startswith("farser:")


def test_malformed_where_argument(capsys, jsonl_file: pathlib.Path) -> None:
    with pytest.raises(SystemExit):
        main(["json", str(jsonl_file), "--where", "no-equals-sign"])


def test_version_flag(capsys) -> None:
    with pytest.raises(SystemExit) as excinfo:
        main(["--version"])
    assert excinfo.value.code == 0
    assert "farser" in capsys.readouterr().out
