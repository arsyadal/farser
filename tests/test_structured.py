"""JSON Lines and CSV filtering, and the predicate DSL they share."""

from __future__ import annotations

import pathlib

import pytest

import farser


# --------------------------------------------------------------------------
# JSON Lines
# --------------------------------------------------------------------------


def test_equality_filter(jsonl_file: pathlib.Path) -> None:
    got = farser.scan_json(jsonl_file, {"status": 500})
    assert [r["path"] for r in got] == ["/api/v1/pay", "/api/v2/pay"]
    assert got.line_numbers == [3, 4]


def test_no_filter_returns_everything(jsonl_file: pathlib.Path) -> None:
    assert len(farser.scan_json(jsonl_file)) == 4
    assert len(farser.scan_json(jsonl_file, {})) == 4


def test_clauses_are_combined_with_and(jsonl_file: pathlib.Path) -> None:
    got = farser.scan_json(jsonl_file, {"status": 500, "latency_ms__gt": 100})
    assert [r["path"] for r in got] == ["/api/v1/pay"]


@pytest.mark.parametrize(
    "where,expected",
    [
        ({"latency_ms__gt": 500}, ["/api/v1/pay"]),
        ({"latency_ms__gte": 812}, ["/api/v1/pay"]),
        ({"latency_ms__lt": 5}, ["/missing"]),
        ({"latency_ms__lte": 12}, ["/", "/missing"]),
        ({"level__ne": "INFO"}, ["/missing", "/api/v1/pay", "/api/v2/pay"]),
        ({"level__in": ["ERROR", "WARN"]}, ["/missing", "/api/v1/pay", "/api/v2/pay"]),
        ({"path__contains": "/api/"}, ["/api/v1/pay", "/api/v2/pay"]),
        ({"path__regex": r"^/api/v\d+"}, ["/api/v1/pay", "/api/v2/pay"]),
        ({"user__exists": True}, ["/api/v1/pay"]),
        ({"user.id": 7}, ["/api/v1/pay"]),
    ],
)
def test_every_operator(jsonl_file: pathlib.Path, where: dict, expected: list) -> None:
    assert [r["path"] for r in farser.scan_json(jsonl_file, where)] == expected


def test_absent_fields_do_not_satisfy_a_negative_filter(jsonl_file: pathlib.Path) -> None:
    """Absence is not evidence.

    Three of four records have no ``user`` key. ``user.id__ne: 99`` must not
    sweep them in just because they lack the field.
    """
    got = farser.scan_json(jsonl_file, {"user.id__ne": 99})
    assert [r["path"] for r in got] == ["/api/v1/pay"]


def test_malformed_lines_are_skipped_and_counted(make_file) -> None:
    path = make_file(
        ['{"a":1}', "this is not json", '{"a":2}', ""],
        name="mixed.jsonl",
    )
    got = farser.scan_json(path)
    assert len(got) == 2
    assert got.skipped == 1  # the blank line is not an error


def test_strict_mode_raises_with_the_offending_line_number(make_file) -> None:
    path = make_file(['{"a":1}', '{"a":2}', "broken"], name="mixed.jsonl")
    with pytest.raises(farser.ParseError) as excinfo:
        farser.scan_json(path, strict=True)
    assert "line 3" in str(excinfo.value)


def test_json_limit(jsonl_file: pathlib.Path) -> None:
    got = farser.scan_json(jsonl_file, limit=2)
    assert len(got) == 2
    assert got.line_numbers == [1, 2]


def test_recordset_is_a_real_list(jsonl_file: pathlib.Path) -> None:
    got = farser.scan_json(jsonl_file, {"status": 500})
    assert isinstance(got, list)
    assert got[0]["status"] == 500
    assert sorted(r["path"] for r in got) == ["/api/v1/pay", "/api/v2/pay"]


def test_json_types_survive_the_crossing(make_file) -> None:
    path = make_file(
        ['{"i":-3,"f":1.5,"b":true,"n":null,"s":"x","l":[1,"two"],"o":{"k":1}}'],
        name="types.jsonl",
    )
    record = farser.scan_json(path)[0]
    assert record == {
        "i": -3,
        "f": 1.5,
        "b": True,
        "n": None,
        "s": "x",
        "l": [1, "two"],
        "o": {"k": 1},
    }


def test_large_jsonl_across_chunks(tmp_path: pathlib.Path) -> None:
    path = tmp_path / "big.jsonl"
    with open(path, "wb") as handle:
        for i in range(120_000):
            handle.write(b'{"i":%d,"even":%s}\n' % (i, b"true" if i % 2 == 0 else b"false"))
    got = farser.scan_json(path, {"even": True, "i__gte": 119_990})
    assert [r["i"] for r in got] == [119_990, 119_992, 119_994, 119_996, 119_998]
    assert got.line_numbers == [119_991, 119_993, 119_995, 119_997, 119_999]


# --------------------------------------------------------------------------
# CSV
# --------------------------------------------------------------------------


def test_csv_filter_by_column(csv_file: pathlib.Path) -> None:
    got = farser.scan_csv(csv_file, {"region": "EU"})
    assert [r["name"] for r in got] == ["alpha", "gamma, ltd"]
    assert got.line_numbers == [1, 3]


def test_csv_compares_numeric_text_as_numbers(csv_file: pathlib.Path) -> None:
    assert [r["name"] for r in farser.scan_csv(csv_file, {"total__gt": 100})] == [
        "alpha",
        "beta",
    ]
    assert [r["name"] for r in farser.scan_csv(csv_file, {"total": 4300})] == ["beta"]


def test_quoted_delimiter_does_not_split_a_field(csv_file: pathlib.Path) -> None:
    got = farser.scan_csv(csv_file, {"name__contains": "gamma"})
    assert got[0]["name"] == "gamma, ltd"


def test_newline_inside_a_quoted_field(make_file) -> None:
    """The reason CSV is decoded sequentially rather than in parallel chunks."""
    path = make_file(b'name,note\nalpha,"line one\nline two"\nbeta,plain\n', name="q.csv")
    got = farser.scan_csv(path)
    assert len(got) == 2
    assert got[0]["note"] == "line one\nline two"


def test_csv_column_projection(csv_file: pathlib.Path) -> None:
    got = farser.scan_csv(csv_file, {"region": "EU"}, columns=["name"])
    assert got[0] == {"name": "alpha"}


def test_csv_unknown_projection_column_is_an_error(csv_file: pathlib.Path) -> None:
    with pytest.raises(farser.FilterError):
        farser.scan_csv(csv_file, columns=["nope"])


def test_csv_without_a_header_uses_positional_names(make_file) -> None:
    path = make_file(b"alpha,200\nbeta,500\n", name="raw.csv")
    got = farser.scan_csv(path, {"c1": 500}, has_header=False)
    assert got[0]["c0"] == "beta"


def test_csv_custom_delimiter(make_file) -> None:
    path = make_file(b"a\tb\n1\t2\n", name="tabs.tsv")
    assert farser.scan_csv(path, delimiter="\t")[0]["b"] == "2"


def test_csv_delimiter_must_be_one_character(csv_file: pathlib.Path) -> None:
    with pytest.raises(farser.FilterError):
        farser.scan_csv(csv_file, delimiter="||")


def test_csv_headers(csv_file: pathlib.Path) -> None:
    assert farser.csv_headers(csv_file) == ["name", "region", "total"]


def test_csv_header_only_file(make_file) -> None:
    path = make_file(b"a,b,c\n", name="empty.csv")
    assert list(farser.scan_csv(path)) == []


def test_csv_limit(csv_file: pathlib.Path) -> None:
    assert len(farser.scan_csv(csv_file, limit=1)) == 1


def test_csv_ordering_across_batches(tmp_path: pathlib.Path) -> None:
    path = tmp_path / "wide.csv"
    with open(path, "wb") as handle:
        handle.write(b"i\n")
        for i in range(25_000):
            handle.write(b"%d\n" % i)
    got = farser.scan_csv(path)
    assert [r["i"] for r in got] == [str(i) for i in range(25_000)]
    assert got.line_numbers == list(range(1, 25_001))
