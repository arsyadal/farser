//! Lazy, memory-bounded scanning.
//!
//! The batch entry points materialise every match, which is fine until a loose
//! pattern over a 20 GB file tries to hand Python fifty million objects at once.
//! Each iterator here keeps at most a couple of batches alive: a background
//! thread reads ahead, a bounded channel applies backpressure, and `__next__`
//! hands out one record at a time.
//!
//! Three of them, differing only in how they keep file order:
//!
//! * [`ScanIterator`] and [`JsonIterator`] process chunks in *waves*. A wave is
//!   scanned concurrently, then its results are pushed in chunk order before the
//!   next wave starts. Both can do this because their input is one record per
//!   line, so it splits on newlines.
//! * [`CsvIterator`] has a sequential producer instead. A quoted CSV field may
//!   contain a newline, so the file cannot be split by byte offset at all —
//!   which also means its records are already in order.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

use crossbeam_channel::{bounded, Receiver};
use pyo3::exceptions::PyStopIteration;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyString};
use rayon::prelude::*;

use crate::csvfilter::{self, CsvOptions, CsvRecord};
use crate::error::{Error as CoreError, Result as CoreResult};
use crate::jsonl::{self, ChunkOut, JsonOptions};
use crate::matcher::{LineFilter, MatchOptions};
use crate::predicate::PredicateSet;
use crate::scan::chunk_ranges;
use crate::source::{lines, Source};

/// Chunk size for streaming. Much smaller than the batch scanner's chunks: the
/// point here is to start delivering results quickly and keep the working set
/// small, not to minimise per-chunk overhead.
const STREAM_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// How many waves of results may sit in the channel before the producer blocks.
const CHANNEL_DEPTH: usize = 2;

type Batch = Vec<(u64, Vec<u8>)>;
type Message = Result<Batch, String>;

/// Iterator over matching lines, produced by `farser.iter_scan`.
#[pyclass(module = "farser._farser")]
pub struct ScanIterator {
    rx: Receiver<Message>,
    buffer: std::vec::IntoIter<(u64, Vec<u8>)>,
    as_bytes: bool,
    with_line_numbers: bool,
    /// Remaining lines to emit, when the caller asked for a limit.
    remaining: Option<usize>,
    finished: bool,
}

impl ScanIterator {
    /// Opens the source and starts the producer thread.
    ///
    /// Returns the crate error type rather than `PyErr` so the caller can run
    /// the whole thing inside `Python::detach`: opening a file, compiling a
    /// regex, and creating an OS thread are all things that should happen with
    /// the GIL released, and holding it across `CreateThread` is what the rest
    /// of this module carefully avoids everywhere else.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        path: PathBuf,
        pattern: String,
        opts: MatchOptions,
        limit: Option<usize>,
        as_bytes: bool,
        with_line_numbers: bool,
        allow_mmap: bool,
    ) -> CoreResult<Self> {
        // Both the source and the filter are validated on this thread so that
        // a bad path or a bad pattern raises immediately, at the call that
        // created the iterator, rather than on the first `next()`.
        let source = Source::open(&path, allow_mmap)?;
        let filter = LineFilter::new(&pattern, opts)?;

        let (tx, rx) = bounded::<Message>(CHANNEL_DEPTH);

        thread::Builder::new()
            .name("farser-stream".into())
            .spawn(move || {
                let data = source.as_bytes();
                let target = data.len().div_ceil(STREAM_CHUNK_BYTES).max(1);
                let ranges = chunk_ranges(&source, target);

                // One wave per pass: as wide as the pool, so every core works,
                // but no wider, so ordering costs at most one wave of buffering.
                let wave = crate::threads().max(1);
                let mut line_base: u64 = 0;

                for window in ranges.chunks(wave) {
                    let scanned: Vec<(u64, Batch)> = crate::in_pool(|| {
                        window
                            .par_iter()
                            .map(|range| {
                                let filter = filter.per_worker();
                                let mut hits = Vec::new();
                                let mut idx: u64 = 0;
                                for line in lines(&data[range.clone()]) {
                                    if filter.accepts(line) {
                                        hits.push((idx, line.to_vec()));
                                    }
                                    idx += 1;
                                }
                                (idx, hits)
                            })
                            .collect()
                    });

                    for (chunk_lines, hits) in scanned {
                        if !hits.is_empty() {
                            let absolute: Batch = hits
                                .into_iter()
                                .map(|(local, bytes)| (line_base + local + 1, bytes))
                                .collect();
                            // A send error means the consumer went away — the
                            // iterator was dropped or garbage collected. Stop
                            // quietly rather than scanning the rest of a file
                            // nobody is reading.
                            if tx.send(Ok(absolute)).is_err() {
                                return;
                            }
                        }
                        line_base += chunk_lines;
                    }
                }
            })
            .map_err(|e| CoreError::config(format!("could not start scan thread: {e}")))?;

        Ok(Self {
            rx,
            buffer: Vec::new().into_iter(),
            as_bytes,
            with_line_numbers,
            remaining: limit,
            finished: false,
        })
    }

    fn emit<'py>(
        &self,
        py: Python<'py>,
        line_no: u64,
        bytes: &[u8],
    ) -> PyResult<Bound<'py, PyAny>> {
        let payload = if self.as_bytes {
            PyBytes::new(py, bytes).into_any()
        } else {
            // Lossy, matching `scan()`: a log line with a few undecodable bytes
            // is still worth showing.
            PyString::new(py, &String::from_utf8_lossy(bytes)).into_any()
        };
        if self.with_line_numbers {
            Ok((line_no, payload).into_pyobject(py)?.into_any())
        } else {
            Ok(payload)
        }
    }
}

#[pymethods]
impl ScanIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(mut slf: PyRefMut<'_, Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if slf.finished || slf.remaining == Some(0) {
            return Err(PyStopIteration::new_err(()));
        }

        loop {
            if let Some((line_no, bytes)) = slf.buffer.next() {
                if let Some(left) = slf.remaining.as_mut() {
                    *left -= 1;
                }
                return Ok(slf.emit(py, line_no, &bytes)?.unbind());
            }

            // Waiting on the producer must not hold the GIL, or the whole point
            // of streaming — letting other Python threads run — is lost. The
            // receiver is cloned out first because nothing borrowed from a
            // GIL-bound reference may cross into `detach`.
            let rx = slf.rx.clone();
            let message = py.detach(move || rx.recv());
            match message {
                Ok(Ok(batch)) => slf.buffer = batch.into_iter(),
                Ok(Err(message)) => {
                    slf.finished = true;
                    return Err(crate::pybridge::errors::FarserError::new_err(message));
                }
                Err(_) => {
                    // Producer finished and dropped its sender.
                    slf.finished = true;
                    return Err(PyStopIteration::new_err(()));
                }
            }
        }
    }
}

type CsvBatch = Vec<CsvRecord>;
type CsvMessage = Result<CsvBatch, CoreError>;

/// Iterator over matching CSV records, produced by `farser.iter_scan_csv`.
///
/// `scan_csv` materialises every hit, which is the same problem `iter_scan`
/// solves for line scanning: a filter that keeps most of a multi-gigabyte export
/// builds one Python dict per record before the caller sees any of them. Here a
/// background thread decodes and filters ahead of the consumer, and a bounded
/// channel stops it from running away.
///
/// Ordering needs no special handling. CSV is decoded sequentially — a quoted
/// field may contain a newline, so it cannot be split by byte offset — so the
/// records reach the channel in file order by construction. That is why there
/// are no waves here, unlike [`ScanIterator`].
#[pyclass(module = "farser._farser")]
pub struct CsvIterator {
    rx: Receiver<CsvMessage>,
    buffer: std::vec::IntoIter<CsvRecord>,
    with_record_numbers: bool,
    finished: bool,
}

impl CsvIterator {
    /// Opens the source, compiles the filter, and starts the producer thread.
    pub fn spawn(
        path: PathBuf,
        filter_entries: Vec<(String, serde_json::Value)>,
        opts: CsvOptions,
        with_record_numbers: bool,
        allow_mmap: bool,
    ) -> CoreResult<Self> {
        // All three of these are validated here rather than on the producer
        // thread so that a bad path, a bad filter, or a misspelled column name
        // raises at the call that created the iterator — where `scan_csv` raises
        // it, and where the caller will look for it.
        let source = Source::open(&path, allow_mmap)?;
        let predicates = PredicateSet::compile(filter_entries)?;
        csvfilter::check_columns(&source, &opts)?;

        let (tx, rx) = bounded::<CsvMessage>(CHANNEL_DEPTH);

        thread::Builder::new()
            .name("farser-csv-stream".into())
            .spawn(move || {
                let outcome = csvfilter::stream_csv(&source, &predicates, &opts, |batch| {
                    // A send error means the consumer went away — the iterator
                    // was dropped or garbage collected. Returning false stops
                    // the decode rather than reading the rest of a file nobody
                    // is waiting for.
                    tx.send(Ok(batch)).is_ok()
                });
                if let Err(e) = outcome {
                    // A malformed record part-way through. Whatever was already
                    // delivered stays delivered; the failure surfaces on the
                    // next `next()`, which is the earliest the consumer could
                    // have learned about it anyway.
                    let _ = tx.send(Err(e));
                }
            })
            .map_err(|e| CoreError::config(format!("could not start csv scan thread: {e}")))?;

        Ok(Self {
            rx,
            buffer: Vec::new().into_iter(),
            with_record_numbers,
            finished: false,
        })
    }
}

#[pymethods]
impl CsvIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(mut slf: PyRefMut<'_, Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if slf.finished {
            return Err(PyStopIteration::new_err(()));
        }

        loop {
            if let Some(record) = slf.buffer.next() {
                let fields = crate::pybridge::convert::object_to_py(py, &record.fields)?;
                return if slf.with_record_numbers {
                    Ok((record.record_no, fields)
                        .into_pyobject(py)?
                        .into_any()
                        .unbind())
                } else {
                    Ok(fields.into_any().unbind())
                };
            }

            // Same reasoning as `ScanIterator::__next__`: waiting on the
            // producer must not hold the GIL, and nothing GIL-bound may cross
            // into `detach`.
            let rx = slf.rx.clone();
            let message = py.detach(move || rx.recv());
            match message {
                Ok(Ok(batch)) => slf.buffer = batch.into_iter(),
                Ok(Err(e)) => {
                    slf.finished = true;
                    return Err(e.into());
                }
                Err(_) => {
                    slf.finished = true;
                    return Err(PyStopIteration::new_err(()));
                }
            }
        }
    }
}

type JsonBatch = Vec<(u64, serde_json::Value)>;
type JsonMessage = Result<JsonBatch, CoreError>;

/// Iterator over matching JSON Lines records, produced by `farser.iter_scan_json`.
///
/// Unlike [`CsvIterator`], this can use the wave scheme from [`ScanIterator`]:
/// JSONL is exactly one record per line, so the newline-aligned chunking works
/// unchanged and records can be parsed in parallel. A wave of chunks is filtered
/// concurrently, then pushed in chunk order, which is what keeps the output in
/// file order without buffering more than one wave.
#[pyclass(module = "farser._farser")]
pub struct JsonIterator {
    rx: Receiver<JsonMessage>,
    buffer: std::vec::IntoIter<(u64, serde_json::Value)>,
    with_line_numbers: bool,
    /// Remaining records to emit, when the caller asked for a limit.
    remaining: Option<usize>,
    /// Malformed lines skipped so far. Shared with the producer, which is why
    /// this is only final once the iterator is exhausted.
    skipped: Arc<AtomicU64>,
    finished: bool,
}

impl JsonIterator {
    pub fn spawn(
        path: PathBuf,
        filter_entries: Vec<(String, serde_json::Value)>,
        opts: JsonOptions,
        limit: Option<usize>,
        with_line_numbers: bool,
        allow_mmap: bool,
    ) -> CoreResult<Self> {
        // Validated here rather than on the producer thread, so a bad path or a
        // filter typo raises at the call that created the iterator.
        let source = Source::open(&path, allow_mmap)?;
        let predicates = PredicateSet::compile(filter_entries)?;

        let (tx, rx) = bounded::<JsonMessage>(CHANNEL_DEPTH);
        let skipped = Arc::new(AtomicU64::new(0));
        let producer_skipped = Arc::clone(&skipped);

        thread::Builder::new()
            .name("farser-json-stream".into())
            .spawn(move || {
                let data = source.as_bytes();
                let target = data.len().div_ceil(STREAM_CHUNK_BYTES).max(1);
                let ranges = chunk_ranges(&source, target);
                let wave = crate::threads().max(1);
                let mut line_base: u64 = 0;

                for window in ranges.chunks(wave) {
                    let outs: Vec<ChunkOut> = crate::in_pool(|| {
                        window
                            .par_iter()
                            .map(|range| jsonl::scan_chunk(&data[range.clone()], &predicates, opts))
                            .collect()
                    });

                    for out in outs {
                        if let Some(err) = out.error {
                            // Under `strict` the caller asked to stop at the
                            // first bad line — but the records *before* it in
                            // this chunk are valid and already parsed. Dropping
                            // them would mean a strict scan of a file that fits
                            // in one chunk delivered nothing at all, however much
                            // of it was fine. Records after the bad line are
                            // withheld, which is what stopping there means.
                            let stop_at = match &err {
                                CoreError::Parse { line, .. } => *line,
                                _ => 0,
                            };
                            let before: JsonBatch = out
                                .hits
                                .into_iter()
                                .filter(|(local, _)| *local < stop_at)
                                .map(|(local, value)| (line_base + local + 1, value))
                                .collect();
                            if !before.is_empty() {
                                let _ = tx.send(Ok(before));
                            }
                            // Chunk-local line number; rebasing it here is the
                            // only place that knows how many lines came before.
                            let _ = tx.send(Err(jsonl::rebase_error(err, line_base)));
                            return;
                        }
                        if out.skipped > 0 {
                            producer_skipped.fetch_add(out.skipped, Ordering::Relaxed);
                        }
                        if !out.hits.is_empty() {
                            let absolute: JsonBatch = out
                                .hits
                                .into_iter()
                                .map(|(local, value)| (line_base + local + 1, value))
                                .collect();
                            // A send error means the consumer went away. Stop
                            // rather than parsing the rest of a file nobody is
                            // reading.
                            if tx.send(Ok(absolute)).is_err() {
                                return;
                            }
                        }
                        line_base += out.total_lines;
                    }
                }
            })
            .map_err(|e| CoreError::config(format!("could not start json scan thread: {e}")))?;

        Ok(Self {
            rx,
            buffer: Vec::new().into_iter(),
            with_line_numbers,
            remaining: limit,
            skipped,
            finished: false,
        })
    }
}

#[pymethods]
impl JsonIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    /// Malformed lines skipped so far.
    ///
    /// Final only once the iterator is exhausted — the producer is still
    /// counting until then. `scan_json` can report a total because it has
    /// already read the whole file.
    #[getter]
    fn skipped(&self) -> u64 {
        self.skipped.load(Ordering::Relaxed)
    }

    fn __next__(mut slf: PyRefMut<'_, Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if slf.finished || slf.remaining == Some(0) {
            return Err(PyStopIteration::new_err(()));
        }

        loop {
            if let Some((line_no, value)) = slf.buffer.next() {
                if let Some(left) = slf.remaining.as_mut() {
                    *left -= 1;
                }
                // Matching `scan_json`: an object becomes a dict, and a bare
                // scalar or array — legal JSONL, if unusual — is converted as is
                // rather than rejected.
                let record = match &value {
                    serde_json::Value::Object(map) => {
                        crate::pybridge::convert::object_to_py(py, map)?.into_any()
                    }
                    other => crate::pybridge::convert::value_to_py(py, other)?,
                };
                return if slf.with_line_numbers {
                    Ok((line_no, record).into_pyobject(py)?.into_any().unbind())
                } else {
                    Ok(record.unbind())
                };
            }

            let rx = slf.rx.clone();
            let message = py.detach(move || rx.recv());
            match message {
                Ok(Ok(batch)) => slf.buffer = batch.into_iter(),
                Ok(Err(e)) => {
                    slf.finished = true;
                    return Err(e.into());
                }
                Err(_) => {
                    slf.finished = true;
                    return Err(PyStopIteration::new_err(()));
                }
            }
        }
    }
}
