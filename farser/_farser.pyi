"""Type stubs for the compiled extension module.

These describe the raw Rust surface. The friendly API lives in
``farser/__init__.py`` and is typed there directly.
"""

from typing import Any, Dict, Iterator, List, Optional, Sequence, Union

__version__: str

class FarserError(Exception): ...
class PatternError(FarserError): ...
class FilterError(FarserError): ...
class ParseError(FarserError): ...
class FileError(FarserError): ...

class ScanIterator:
    def __iter__(self) -> ScanIterator: ...
    def __next__(self) -> Any: ...

class CsvIterator:
    def __iter__(self) -> CsvIterator: ...
    def __next__(self) -> Any: ...

class JsonIterator:
    skipped: int
    def __iter__(self) -> JsonIterator: ...
    def __next__(self) -> Any: ...

def scan(
    path: Any,
    pattern: str,
    *,
    regex: bool = ...,
    ignore_case: bool = ...,
    invert: bool = ...,
    limit: Optional[int] = ...,
    as_bytes: bool = ...,
    line_numbers: bool = ...,
    mmap: bool = ...,
    chunks: int = ...,
) -> Union[List[str], List[bytes], List[Any]]: ...
def count(
    path: Any,
    pattern: str,
    *,
    regex: bool = ...,
    ignore_case: bool = ...,
    invert: bool = ...,
    mmap: bool = ...,
    chunks: int = ...,
) -> int: ...
def count_by(
    path: Any,
    pattern: str,
    *,
    group: int = ...,
    ignore_case: bool = ...,
    invert: bool = ...,
    mmap: bool = ...,
    chunks: int = ...,
) -> Dict[str, int]: ...
def iter_scan(
    path: Any,
    pattern: str,
    *,
    regex: bool = ...,
    ignore_case: bool = ...,
    invert: bool = ...,
    limit: Optional[int] = ...,
    as_bytes: bool = ...,
    line_numbers: bool = ...,
    mmap: bool = ...,
) -> Iterator[Any]: ...
def scan_json(
    path: Any,
    filter_json: str,
    *,
    limit: Optional[int] = ...,
    strict: bool = ...,
    mmap: bool = ...,
    chunks: int = ...,
) -> Dict[str, Any]: ...
def iter_scan_json(
    path: Any,
    filter_json: str,
    *,
    limit: Optional[int] = ...,
    strict: bool = ...,
    line_numbers: bool = ...,
    mmap: bool = ...,
) -> JsonIterator: ...
def scan_csv(
    path: Any,
    filter_json: str,
    *,
    limit: Optional[int] = ...,
    has_header: bool = ...,
    delimiter: str = ...,
    columns: Optional[Sequence[str]] = ...,
    mmap: bool = ...,
) -> Dict[str, Any]: ...
def iter_scan_csv(
    path: Any,
    filter_json: str,
    *,
    limit: Optional[int] = ...,
    has_header: bool = ...,
    delimiter: str = ...,
    columns: Optional[Sequence[str]] = ...,
    record_numbers: bool = ...,
    mmap: bool = ...,
) -> Iterator[Any]: ...
def csv_headers(path: Any, *, delimiter: str = ..., mmap: bool = ...) -> List[str]: ...
def info(path: Any, *, mmap: bool = ...) -> Dict[str, Any]: ...
def set_threads(n: int) -> None: ...
def threads() -> int: ...
