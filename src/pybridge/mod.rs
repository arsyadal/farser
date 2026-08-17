//! The CPython extension module.
//!
//! Every function here follows the same shape:
//!
//! 1. Validate and convert arguments while holding the GIL.
//! 2. Drop the GIL with [`Python::detach`] and run the scan on farser's own
//!    rayon pool — this is what lets other Python threads keep working, and
//!    what lets the scan use every core.
//! 3. Re-acquire the GIL only to build the result objects.
//!
//! The Python-facing ergonomics (keyword defaults, docstrings, friendly type
//! errors) live in `farser/__init__.py`; this layer stays thin and mechanical.

pub mod convert;
pub mod errors;
pub mod stream;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyModule, PyString};

use crate::agg;
use crate::csvfilter::{self, CsvOptions};
use crate::error::Result as CoreResult;
use crate::jsonl::{self, JsonOptions, OnBadLine};
use crate::matcher::{LineFilter, MatchOptions};
use crate::predicate::PredicateSet;
use crate::scan::{self as core_scan, Hit, ScanOptions};
use crate::source::{count_lines, Source};

use convert::{object_to_py, parse_filter, value_to_py};
use stream::{CsvIterator, JsonIterator, ScanIterator};

/// Opens a source and builds a line filter, the preamble shared by the raw
/// scanning entry points.
fn prepare(
    path: &Path,
    pattern: &str,
    regex: bool,
    ignore_case: bool,
    invert: bool,
    mmap: bool,
) -> CoreResult<(Source, LineFilter)> {
    let source = Source::open(path, mmap)?;
    let filter = LineFilter::new(
        pattern,
        MatchOptions {
            regex,
            ignore_case,
            invert,
        },
    )?;
    Ok((source, filter))
}

fn hits_to_py(
    py: Python<'_>,
    hits: Vec<Hit>,
    as_bytes: bool,
    numbered: bool,
) -> PyResult<Py<PyAny>> {
    let list = PyList::empty(py);
    for hit in hits {
        let payload = if as_bytes {
            PyBytes::new(py, &hit.bytes).into_any()
        } else {
            // Lossy on purpose: a log line with a handful of undecodable bytes
            // is still worth returning. Callers that need the exact bytes ask
            // for `as_bytes=True`.
            PyString::new(py, &String::from_utf8_lossy(&hit.bytes)).into_any()
        };
        if numbered {
            list.append((hit.line_no, payload))?;
        } else {
            list.append(payload)?;
        }
    }
    Ok(list.into_any().unbind())
}

#[pyfunction]
#[pyo3(signature = (
    path, pattern, *, regex=true, ignore_case=false, invert=false,
    limit=None, as_bytes=false, line_numbers=false, mmap=true, chunks=0,
))]
#[allow(clippy::too_many_arguments)]
fn scan(
    py: Python<'_>,
    path: PathBuf,
    pattern: &str,
    regex: bool,
    ignore_case: bool,
    invert: bool,
    limit: Option<usize>,
    as_bytes: bool,
    line_numbers: bool,
    mmap: bool,
    chunks: usize,
) -> PyResult<Py<PyAny>> {
    let (source, filter) = prepare(&path, pattern, regex, ignore_case, invert, mmap)?;
    let hits = py.detach(|| {
        crate::in_pool(|| core_scan::scan(&source, &filter, ScanOptions { limit, chunks }))
    })?;
    hits_to_py(py, hits, as_bytes, line_numbers)
}

#[pyfunction]
#[pyo3(signature = (path, pattern, *, regex=true, ignore_case=false, invert=false, mmap=true, chunks=0))]
#[allow(clippy::too_many_arguments)]
fn count(
    py: Python<'_>,
    path: PathBuf,
    pattern: &str,
    regex: bool,
    ignore_case: bool,
    invert: bool,
    mmap: bool,
    chunks: usize,
) -> PyResult<usize> {
    let (source, filter) = prepare(&path, pattern, regex, ignore_case, invert, mmap)?;
    Ok(py.detach(|| crate::in_pool(|| agg::count(&source, &filter, chunks))))
}

#[pyfunction]
#[pyo3(signature = (path, pattern, *, group=1, ignore_case=false, invert=false, mmap=true, chunks=0))]
#[allow(clippy::too_many_arguments)]
fn count_by(
    py: Python<'_>,
    path: PathBuf,
    pattern: &str,
    group: usize,
    ignore_case: bool,
    invert: bool,
    mmap: bool,
    chunks: usize,
) -> PyResult<HashMap<String, usize>> {
    let (source, filter) = prepare(&path, pattern, true, ignore_case, invert, mmap)?;
    let counts = py.detach(|| crate::in_pool(|| agg::count_by(&source, &filter, group, chunks)))?;
    Ok(counts)
}

#[pyfunction]
#[pyo3(signature = (
    path, pattern, *, regex=true, ignore_case=false, invert=false,
    limit=None, as_bytes=false, line_numbers=false, mmap=true,
))]
#[allow(clippy::too_many_arguments)]
fn iter_scan(
    py: Python<'_>,
    path: PathBuf,
    pattern: String,
    regex: bool,
    ignore_case: bool,
    invert: bool,
    limit: Option<usize>,
    as_bytes: bool,
    line_numbers: bool,
    mmap: bool,
) -> PyResult<ScanIterator> {
    let iterator = py.detach(|| {
        ScanIterator::spawn(
            path,
            pattern,
            MatchOptions {
                regex,
                ignore_case,
                invert,
            },
            limit,
            as_bytes,
            line_numbers,
            mmap,
        )
    })?;
    Ok(iterator)
}

#[pyfunction]
#[pyo3(signature = (path, filter_json, *, limit=None, strict=false, mmap=true, chunks=0))]
fn scan_json(
    py: Python<'_>,
    path: PathBuf,
    filter_json: &str,
    limit: Option<usize>,
    strict: bool,
    mmap: bool,
    chunks: usize,
) -> PyResult<Py<PyAny>> {
    let entries = parse_filter(filter_json)?;
    let predicates = PredicateSet::compile(entries)?;
    let source = Source::open(&path, mmap)?;

    let opts = JsonOptions {
        limit,
        chunks,
        on_bad_line: if strict {
            OnBadLine::Fail
        } else {
            OnBadLine::Skip
        },
    };

    let (records, stats) =
        py.detach(|| crate::in_pool(|| jsonl::scan_json(&source, &predicates, opts)))?;

    let list = PyList::empty(py);
    for record in &records {
        match &record.value {
            serde_json::Value::Object(map) => list.append(object_to_py(py, map)?)?,
            other => list.append(value_to_py(py, other)?)?,
        }
    }

    // The line numbers and the skipped count travel alongside the records so
    // the Python layer can surface them without a second pass over the file.
    let line_nos = PyList::empty(py);
    for record in &records {
        line_nos.append(record.line_no)?;
    }

    let out = PyDict::new(py);
    out.set_item("records", list)?;
    out.set_item("line_numbers", line_nos)?;
    out.set_item("skipped", stats.skipped)?;
    Ok(out.into_any().unbind())
}

#[pyfunction]
#[pyo3(signature = (
    path, filter_json, *, limit=None, strict=false, line_numbers=false, mmap=true,
))]
fn iter_scan_json(
    py: Python<'_>,
    path: PathBuf,
    filter_json: &str,
    limit: Option<usize>,
    strict: bool,
    line_numbers: bool,
    mmap: bool,
) -> PyResult<JsonIterator> {
    let entries = parse_filter(filter_json)?;
    let opts = JsonOptions {
        limit,
        // Left at the default: the streaming chunk size is chosen by the
        // iterator, which wants small chunks to start delivering quickly.
        chunks: 0,
        on_bad_line: if strict {
            OnBadLine::Fail
        } else {
            OnBadLine::Skip
        },
    };
    let iterator =
        py.detach(|| JsonIterator::spawn(path, entries, opts, limit, line_numbers, mmap))?;
    Ok(iterator)
}

#[pyfunction]
#[pyo3(signature = (
    path, filter_json, *, limit=None, has_header=true, delimiter=",",
    columns=None, mmap=true,
))]
#[allow(clippy::too_many_arguments)]
fn scan_csv(
    py: Python<'_>,
    path: PathBuf,
    filter_json: &str,
    limit: Option<usize>,
    has_header: bool,
    delimiter: &str,
    columns: Option<Vec<String>>,
    mmap: bool,
) -> PyResult<Py<PyAny>> {
    let delimiter = single_byte(delimiter, "delimiter")?;
    let entries = parse_filter(filter_json)?;
    let predicates = PredicateSet::compile(entries)?;
    let source = Source::open(&path, mmap)?;

    let opts = CsvOptions {
        limit,
        has_header,
        delimiter,
        columns,
    };

    // No `in_pool` here: `stream_csv`, which `scan_csv` is built on, enters the
    // pool per batch. See the comment there.
    let records = py.detach(|| csvfilter::scan_csv(&source, &predicates, &opts))?;

    let list = PyList::empty(py);
    let numbers = PyList::empty(py);
    for record in &records {
        list.append(object_to_py(py, &record.fields)?)?;
        numbers.append(record.record_no)?;
    }

    let out = PyDict::new(py);
    out.set_item("records", list)?;
    out.set_item("line_numbers", numbers)?;
    out.set_item("skipped", 0u64)?;
    Ok(out.into_any().unbind())
}

#[pyfunction]
#[pyo3(signature = (
    path, filter_json, *, limit=None, has_header=true, delimiter=",",
    columns=None, record_numbers=false, mmap=true,
))]
#[allow(clippy::too_many_arguments)]
fn iter_scan_csv(
    py: Python<'_>,
    path: PathBuf,
    filter_json: &str,
    limit: Option<usize>,
    has_header: bool,
    delimiter: &str,
    columns: Option<Vec<String>>,
    record_numbers: bool,
    mmap: bool,
) -> PyResult<CsvIterator> {
    let delimiter = single_byte(delimiter, "delimiter")?;
    let entries = parse_filter(filter_json)?;
    let opts = CsvOptions {
        limit,
        has_header,
        delimiter,
        columns,
    };
    let iterator = py.detach(|| CsvIterator::spawn(path, entries, opts, record_numbers, mmap))?;
    Ok(iterator)
}

#[pyfunction]
#[pyo3(signature = (path, *, delimiter=",", mmap=true))]
fn csv_headers(
    py: Python<'_>,
    path: PathBuf,
    delimiter: &str,
    mmap: bool,
) -> PyResult<Vec<String>> {
    let delimiter = single_byte(delimiter, "delimiter")?;
    let source = Source::open(&path, mmap)?;
    Ok(py.detach(|| csvfilter::headers(&source, delimiter))?)
}

#[pyfunction]
#[pyo3(signature = (path, *, mmap=true))]
fn info(py: Python<'_>, path: PathBuf, mmap: bool) -> PyResult<Py<PyAny>> {
    let source = Source::open(&path, mmap)?;
    let (size, line_count, mapped) = py.detach(|| {
        (
            source.len() as u64,
            count_lines(source.as_bytes()) as u64,
            source.is_mapped(),
        )
    });

    let out = PyDict::new(py);
    out.set_item("path", path.display().to_string())?;
    out.set_item("size_bytes", size)?;
    out.set_item("lines", line_count)?;
    out.set_item("memory_mapped", mapped)?;
    out.set_item("threads", crate::threads())?;
    Ok(out.into_any().unbind())
}

#[pyfunction]
fn set_threads(n: usize) -> PyResult<()> {
    crate::set_threads(n)?;
    Ok(())
}

#[pyfunction]
fn threads() -> usize {
    crate::threads()
}

/// A delimiter has to be exactly one byte; anything else is a caller mistake
/// worth naming precisely.
fn single_byte(value: &str, what: &str) -> PyResult<u8> {
    let bytes = value.as_bytes();
    if bytes.len() != 1 {
        return Err(crate::error::Error::predicate(format!(
            "{what} must be a single ASCII character, got {value:?}"
        ))
        .into());
    }
    Ok(bytes[0])
}

#[pymodule]
fn _farser(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", crate::VERSION)?;
    m.add_class::<ScanIterator>()?;
    m.add_class::<CsvIterator>()?;
    m.add_class::<JsonIterator>()?;
    errors::register(m)?;

    m.add_function(wrap_pyfunction!(scan, m)?)?;
    m.add_function(wrap_pyfunction!(count, m)?)?;
    m.add_function(wrap_pyfunction!(count_by, m)?)?;
    m.add_function(wrap_pyfunction!(iter_scan, m)?)?;
    m.add_function(wrap_pyfunction!(scan_json, m)?)?;
    m.add_function(wrap_pyfunction!(iter_scan_json, m)?)?;
    m.add_function(wrap_pyfunction!(scan_csv, m)?)?;
    m.add_function(wrap_pyfunction!(iter_scan_csv, m)?)?;
    m.add_function(wrap_pyfunction!(csv_headers, m)?)?;
    m.add_function(wrap_pyfunction!(info, m)?)?;
    m.add_function(wrap_pyfunction!(set_threads, m)?)?;
    m.add_function(wrap_pyfunction!(threads, m)?)?;
    Ok(())
}
