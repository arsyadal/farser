"""Shared fixtures.

Everything is written in binary mode on purpose: these tests care about exact
bytes, and Python's text mode would rewrite ``\\n`` as ``\\r\\n`` on Windows and
quietly change what is being tested.
"""

from __future__ import annotations

import pathlib
from typing import Callable, Iterable

import pytest


def _write(path: pathlib.Path, data: bytes) -> pathlib.Path:
    path.write_bytes(data)
    return path


@pytest.fixture
def make_file(tmp_path: pathlib.Path) -> Callable[..., pathlib.Path]:
    """Writes bytes (or lines) to a temp file and returns its path."""

    def factory(content: "bytes | str | Iterable[str]", name: str = "input.log") -> pathlib.Path:
        if isinstance(content, bytes):
            data = content
        elif isinstance(content, str):
            data = content.encode("utf-8")
        else:
            data = "".join(line + "\n" for line in content).encode("utf-8")
        return _write(tmp_path / name, data)

    return factory


@pytest.fixture
def access_log(make_file: Callable[..., pathlib.Path]) -> pathlib.Path:
    return make_file(
        [
            'GET / HTTP/1.1" 200 512',
            'GET /missing HTTP/1.1" 404 128',
            'POST /api/v1/pay HTTP/1.1" 500 64',
            'GET /health HTTP/1.1" 200 12',
            'POST /api/v2/pay HTTP/1.1" 503 64',
        ]
    )


@pytest.fixture
def jsonl_file(make_file: Callable[..., pathlib.Path]) -> pathlib.Path:
    return make_file(
        [
            '{"status":200,"path":"/","latency_ms":12,"level":"INFO"}',
            '{"status":404,"path":"/missing","latency_ms":3,"level":"WARN"}',
            '{"status":500,"path":"/api/v1/pay","latency_ms":812,"level":"ERROR",'
            '"user":{"id":7}}',
            '{"status":500,"path":"/api/v2/pay","latency_ms":45,"level":"ERROR"}',
        ],
        name="app.jsonl",
    )


@pytest.fixture
def csv_file(make_file: Callable[..., pathlib.Path]) -> pathlib.Path:
    return make_file(
        b'name,region,total\nalpha,EU,120\nbeta,US,4300\n"gamma, ltd",EU,77\n',
        name="sales.csv",
    )
