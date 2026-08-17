"""farser — parse further, faster.

A zero-copy, multi-threaded scanning engine for very large text files, with the
heavy lifting done in Rust.

    >>> import farser
    >>> farser.count("access.log", r'HTTP/1\\.1" 5\\d{2}')
    1843
    >>> for line in farser.iter_scan("access.log", "timeout", regex=False):
    ...     handle(line)

Why it is fast, in one paragraph: the file is memory-mapped rather than read
into Python buffers, it is cut into newline-aligned chunks that are scanned in
parallel across every CPU core, matching happens on raw bytes so no UTF-8
decoding pass is needed, and the GIL is released for the whole scan so other
Python threads keep running.

Every public function accepts ``str``, ``bytes`` or ``os.PathLike`` paths.
"""

from __future__ import annotations

import json
import os
from dataclasses import dataclass
from typing import (
    Any,
    Dict,
    Iterator,
    List,
    Mapping,
    Optional,
    Sequence,
    Tuple,
    Union,
)

from . import _farser
from ._farser import (
    CsvIterator,
    FarserError,
    FileError,
    FilterError,
    JsonIterator,
    ParseError,
    PatternError,
    ScanIterator,
)

__version__: str = _farser.__version__

__all__ = [
    "scan",
    "count",
    "count_by",
    "iter_scan",
    "scan_json",
    "iter_scan_json",
    "scan_csv",
    "iter_scan_csv",
    "csv_headers",
    "info",
    "set_threads",
    "threads",
    "FileInfo",
    "RecordSet",
    "ScanIterator",
    "CsvIterator",
    "JsonIterator",
    "FarserError",
    "PatternError",
    "FilterError",
    "ParseError",
    "FileError",
    "__version__",
]

StrPath = Union[str, bytes, "os.PathLike[str]", "os.PathLike[bytes]"]


@dataclass(frozen=True)
class FileInfo:
    """What farser knows about a file before scanning it."""

    path: str
    size_bytes: int
    lines: int
    memory_mapped: bool
    threads: int

    @property
    def size_mib(self) -> float:
        return self.size_bytes / (1024 * 1024)


class RecordSet(List[Dict[str, Any]]):
    """A list of records that also remembers where they came from.

    Behaves exactly like ``list``; the extra attributes are there when you need
    them and invisible when you do not.

    Attributes:
        line_numbers: 1-based source line (JSONL) or record number (CSV) for
            each returned record, in the same order.
        skipped: how many lines could not be parsed and were ignored. Always
            ``0`` when ``strict=True``, since that raises instead.
    """

    __slots__ = ("line_numbers", "skipped")

    def __init__(
        self,
        records: Sequence[Dict[str, Any]],
        line_numbers: Sequence[int],
        skipped: int,
    ) -> None:
        super().__init__(records)
        self.line_numbers: List[int] = list(line_numbers)
        self.skipped: int = skipped


def _check_path(path: StrPath) -> str:
    """Normalises any accepted path form to ``str``.

    ``os.fsdecode`` is what makes ``bytes`` paths work everywhere: on Windows
    the Rust side has no portable way to build a path from raw bytes, so the
    decoding has to happen here, using the same filesystem encoding the rest of
    Python uses.
    """
    if isinstance(path, (str, bytes, os.PathLike)):
        return os.fsdecode(path)
    raise TypeError(
        f"path must be a string, bytes, or os.PathLike, not {type(path).__name__}"
    )


def _check_pattern(pattern: str) -> str:
    if not isinstance(pattern, str):
        raise TypeError(f"pattern must be a string, not {type(pattern).__name__}")
    return pattern


def _check_limit(limit: Optional[int]) -> Optional[int]:
    if limit is None:
        return None
    if isinstance(limit, bool) or not isinstance(limit, int):
        raise TypeError(f"limit must be an int or None, not {type(limit).__name__}")
    if limit < 0:
        raise ValueError(f"limit must not be negative, got {limit}")
    return limit


def _encode_filter(where: Optional[Mapping[str, Any]]) -> str:
    """Serialises a filter mapping for the Rust side.

    JSON is the wire format because it is the one representation both sides
    already agree on, and filters are tiny — a handful of scalars — so the
    encoding cost is irrelevant next to the scan.
    """
    if where is None:
        return "{}"
    if not isinstance(where, Mapping):
        raise TypeError(
            f"where must be a mapping of field -> value, not {type(where).__name__}"
        )
    for key in where:
        if not isinstance(key, str):
            raise TypeError(f"filter keys must be strings, got {type(key).__name__}")
    try:
        return json.dumps(dict(where))
    except (TypeError, ValueError) as exc:
        raise FilterError(
            f"filter values must be JSON-compatible (str, int, float, bool, None, "
            f"or lists of those): {exc}"
        ) from exc


def scan(
    path: StrPath,
    pattern: str,
    *,
    regex: bool = True,
    ignore_case: bool = False,
    invert: bool = False,
    limit: Optional[int] = None,
    as_bytes: bool = False,
    line_numbers: bool = False,
    mmap: bool = True,
) -> Union[List[str], List[bytes], List[Tuple[int, str]], List[Tuple[int, bytes]]]:
    """Returns every line of ``path`` that matches ``pattern``, in file order.

    Args:
        path: File to scan.
        pattern: A regular expression, or a plain substring when ``regex=False``
            — the literal path uses SIMD substring search and is noticeably
            faster, so prefer it when you do not need a regex.
        regex: Interpret ``pattern`` as a regular expression.
        ignore_case: Case-insensitive matching.
        invert: Return the lines that do *not* match.
        limit: Stop after this many matches. Strongly recommended for
            open-ended queries against very large files — without it, a loose
            pattern can return tens of millions of strings at once. Use
            :func:`iter_scan` when you want everything but not all at once.
        as_bytes: Return ``bytes`` instead of ``str``. Lines are decoded with
            ``errors="replace"`` by default; pass ``True`` when the exact bytes
            matter.
        line_numbers: Return ``(line_number, line)`` tuples, 1-based.
        mmap: Memory-map the file. Set ``False`` if another process may rewrite
            or truncate it while the scan runs, or on Windows if the file must
            stay writable during the scan.

    Raises:
        PatternError: ``pattern`` is not a valid regular expression.
        FileNotFoundError: ``path`` does not exist.

    Returns:
        Matching lines, or ``(line_number, line)`` tuples when
        ``line_numbers=True``.
    """
    return _farser.scan(
        _check_path(path),
        _check_pattern(pattern),
        regex=bool(regex),
        ignore_case=bool(ignore_case),
        invert=bool(invert),
        limit=_check_limit(limit),
        as_bytes=bool(as_bytes),
        line_numbers=bool(line_numbers),
        mmap=bool(mmap),
    )


def count(
    path: StrPath,
    pattern: str,
    *,
    regex: bool = True,
    ignore_case: bool = False,
    invert: bool = False,
    mmap: bool = True,
) -> int:
    """Counts matching lines without materialising any of them.

    This is the fastest thing farser does: no allocation per hit, no result
    list, nothing crossing back into Python. Use it whenever you only need the
    number.
    """
    return _farser.count(
        _check_path(path),
        _check_pattern(pattern),
        regex=bool(regex),
        ignore_case=bool(ignore_case),
        invert=bool(invert),
        mmap=bool(mmap),
    )


def count_by(
    path: StrPath,
    pattern: str,
    *,
    group: int = 1,
    ignore_case: bool = False,
    invert: bool = False,
    mmap: bool = True,
) -> Dict[str, int]:
    """Builds a histogram of what a capture group matched.

    ``pattern`` must be a regular expression with at least ``group`` groups::

        >>> farser.count_by("access.log", r'" (\\d{3}) ')
        {'200': 981_233, '404': 12_004, '500': 87}

    Lines that match but whose group did not participate are not counted.
    """
    if isinstance(group, bool) or not isinstance(group, int):
        raise TypeError(f"group must be an int, not {type(group).__name__}")
    if group < 0:
        raise ValueError(f"group must not be negative, got {group}")
    return _farser.count_by(
        _check_path(path),
        _check_pattern(pattern),
        group=group,
        ignore_case=bool(ignore_case),
        invert=bool(invert),
        mmap=bool(mmap),
    )


def iter_scan(
    path: StrPath,
    pattern: str,
    *,
    regex: bool = True,
    ignore_case: bool = False,
    invert: bool = False,
    limit: Optional[int] = None,
    as_bytes: bool = False,
    line_numbers: bool = False,
    mmap: bool = True,
) -> Iterator[Any]:
    """Streams matching lines instead of collecting them.

    A background thread scans ahead in parallel and a bounded queue applies
    backpressure, so memory stays flat no matter how many lines match. Results
    still arrive in file order.

    Prefer this over :func:`scan` whenever the match count could be large or is
    simply unknown.
    """
    return _farser.iter_scan(
        _check_path(path),
        _check_pattern(pattern),
        regex=bool(regex),
        ignore_case=bool(ignore_case),
        invert=bool(invert),
        limit=_check_limit(limit),
        as_bytes=bool(as_bytes),
        line_numbers=bool(line_numbers),
        mmap=bool(mmap),
    )


def scan_json(
    path: StrPath,
    where: Optional[Mapping[str, Any]] = None,
    *,
    limit: Optional[int] = None,
    strict: bool = False,
    mmap: bool = True,
) -> RecordSet:
    """Filters a JSON Lines file — one JSON object per line.

    Filters are written as ``field`` or ``field__operator`` keys::

        farser.scan_json(
            "app.jsonl",
            {
                "status": 500,              # equal
                "latency_ms__gt": 500,      # gt, gte, lt, lte, ne
                "level__in": ["ERROR"],     # membership
                "msg__contains": "timeout", # substring
                "path__regex": r"^/api/",   # regular expression
                "trace_id__exists": True,   # presence
                "user.id": 7,               # nested, dotted path
            },
        )

    All clauses must hold (logical AND). A field that is absent satisfies
    nothing — including ``__ne`` — so records missing the field are never
    returned by a negative filter.

    Args:
        where: Filter mapping. ``None`` returns every record.
        limit: Stop after this many matching records.
        strict: Raise :class:`ParseError` on the first malformed line. The
            default skips them and reports the count as ``result.skipped``,
            which is what you want for logs, where a truncated final record is
            routine.
        mmap: See :func:`scan`.

    Returns:
        A :class:`RecordSet` — a list of dicts that also carries
        ``.line_numbers`` and ``.skipped``.
    """
    raw = _farser.scan_json(
        _check_path(path),
        _encode_filter(where),
        limit=_check_limit(limit),
        strict=bool(strict),
        mmap=bool(mmap),
    )
    return RecordSet(raw["records"], raw["line_numbers"], raw["skipped"])


def iter_scan_json(
    path: StrPath,
    where: Optional[Mapping[str, Any]] = None,
    *,
    limit: Optional[int] = None,
    strict: bool = False,
    line_numbers: bool = False,
    mmap: bool = True,
) -> JsonIterator:
    """Streams matching JSON Lines records instead of collecting them.

    :func:`scan_json` builds one dict per hit before returning any of them, which
    a permissive filter over a large file turns into a memory problem. This
    yields records as they are parsed, with a background thread reading ahead in
    parallel and a bounded queue applying backpressure.

    Records arrive in file order. Chunks are filtered concurrently and then
    released in chunk order, so parallelism costs one wave of buffering rather
    than the whole result set.

    Args:
        where: Filter mapping, exactly as :func:`scan_json`. ``None`` yields
            every record.
        limit: Stop after this many matching records.
        strict: Raise :class:`ParseError` on the first malformed line instead of
            skipping it.
        line_numbers: Yield ``(line_no, record)`` tuples, 1-based.
        mmap: See :func:`scan`.

    Raises:
        FilterError: ``where`` names an unknown operator. Raised here, not on the
            first ``next()``.
        ParseError: Under ``strict``, the first malformed line.

    Returns:
        An iterator of records, or of ``(line_no, record)`` tuples. Its
        ``.skipped`` attribute counts malformed lines passed over so far, and is
        final once the iterator is exhausted — unlike ``RecordSet.skipped``,
        which is complete on return because the whole file has been read.
    """
    return _farser.iter_scan_json(
        _check_path(path),
        _encode_filter(where),
        limit=_check_limit(limit),
        strict=bool(strict),
        line_numbers=bool(line_numbers),
        mmap=bool(mmap),
    )


def scan_csv(
    path: StrPath,
    where: Optional[Mapping[str, Any]] = None,
    *,
    limit: Optional[int] = None,
    has_header: bool = True,
    delimiter: str = ",",
    columns: Optional[Sequence[str]] = None,
    mmap: bool = True,
) -> RecordSet:
    """Filters a CSV file using the same filter DSL as :func:`scan_json`.

    CSV cells have no types — every value arrives as a string — but the filter
    compares across that divide, so ``{"status": 404}`` matches the cell
    ``"404"`` and ``{"latency__gt": 100}`` works on numeric text.

    Note that CSV is decoded sequentially rather than in parallel chunks: a
    quoted field may contain a newline, so byte-offset splitting would corrupt
    records. Predicate evaluation is still parallel. Expect CSV throughput to
    trail raw line scanning.

    Args:
        where: Filter mapping. ``None`` returns every record.
        limit: Stop after this many matching records.
        has_header: Treat the first row as column names. With ``False``,
            columns are addressed positionally as ``c0``, ``c1``, ….
        delimiter: Single-character field separator.
        columns: Keep only these columns in the output.
        mmap: See :func:`scan`.

    Returns:
        A :class:`RecordSet` whose ``.line_numbers`` hold 1-based record
        numbers, not counting the header row.
    """
    if not isinstance(delimiter, str):
        raise TypeError(f"delimiter must be a string, not {type(delimiter).__name__}")
    if columns is not None:
        columns = [str(c) for c in columns]
    raw = _farser.scan_csv(
        _check_path(path),
        _encode_filter(where),
        limit=_check_limit(limit),
        has_header=bool(has_header),
        delimiter=delimiter,
        columns=columns,
        mmap=bool(mmap),
    )
    return RecordSet(raw["records"], raw["line_numbers"], raw["skipped"])


def iter_scan_csv(
    path: StrPath,
    where: Optional[Mapping[str, Any]] = None,
    *,
    limit: Optional[int] = None,
    has_header: bool = True,
    delimiter: str = ",",
    columns: Optional[Sequence[str]] = None,
    record_numbers: bool = False,
    mmap: bool = True,
) -> Iterator[Any]:
    """Streams matching CSV records instead of collecting them.

    :func:`scan_csv` builds one dict per hit before returning any of them, which
    is fine for a report and wrong for an export: a permissive filter over a
    multi-gigabyte CSV materialises the whole result set. This yields records as
    they are decoded, with a background thread reading ahead and a bounded queue
    applying backpressure, so memory stays flat.

    Records arrive in file order — CSV is decoded sequentially, so there is no
    reordering to undo.

    Args:
        where: Filter mapping, exactly as :func:`scan_csv`. ``None`` yields every
            record.
        limit: Stop after this many matching records.
        has_header: Treat the first row as column names.
        delimiter: Single-character field separator.
        columns: Keep only these columns.
        record_numbers: Yield ``(record_no, record)`` tuples. Record numbers are
            1-based and do not count the header row, matching
            ``RecordSet.line_numbers``.
        mmap: See :func:`scan`.

    Raises:
        FilterError: ``where`` names an unknown operator, or ``columns`` names a
            column that is not in the header. Both are raised here rather than on
            the first ``next()``.
        ParseError: A malformed record. Records already yielded stay yielded; the
            error surfaces on the ``next()`` that reaches the bad row.

    Returns:
        An iterator of dicts, or of ``(record_no, dict)`` tuples.
    """
    if not isinstance(delimiter, str):
        raise TypeError(f"delimiter must be a string, not {type(delimiter).__name__}")
    if columns is not None:
        columns = [str(c) for c in columns]
    return _farser.iter_scan_csv(
        _check_path(path),
        _encode_filter(where),
        limit=_check_limit(limit),
        has_header=bool(has_header),
        delimiter=delimiter,
        columns=columns,
        record_numbers=bool(record_numbers),
        mmap=bool(mmap),
    )


def csv_headers(path: StrPath, *, delimiter: str = ",", mmap: bool = True) -> List[str]:
    """Reads just the header row of a CSV file."""
    return _farser.csv_headers(_check_path(path), delimiter=delimiter, mmap=bool(mmap))


def info(path: StrPath, *, mmap: bool = True) -> FileInfo:
    """Reports size, line count, and how the file will be read."""
    raw = _farser.info(_check_path(path), mmap=bool(mmap))
    return FileInfo(
        path=raw["path"],
        size_bytes=raw["size_bytes"],
        lines=raw["lines"],
        memory_mapped=raw["memory_mapped"],
        threads=raw["threads"],
    )


def set_threads(n: int) -> None:
    """Fixes the number of worker threads.

    Must be called before the first scan — the thread pool is built once and is
    immutable afterwards — and raises :class:`FarserError` if it is called too
    late or twice. Leaving it unset uses one thread per available core.
    """
    if isinstance(n, bool) or not isinstance(n, int):
        raise TypeError(f"n must be an int, not {type(n).__name__}")
    if n < 1:
        raise ValueError(f"thread count must be at least 1, got {n}")
    _farser.set_threads(n)


def threads() -> int:
    """Number of worker threads farser will use."""
    return _farser.threads()
