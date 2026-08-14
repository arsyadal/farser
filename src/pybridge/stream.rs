//! Lazy, memory-bounded scanning.
//!
//! `scan()` materialises every match, which is fine until a loose pattern over
//! a 20 GB file tries to hand Python fifty million strings at once. The
//! iterator here keeps at most a couple of batches alive: a background thread
//! scans ahead, a bounded channel applies backpressure, and `__next__` hands
//! out one line at a time.
//!
//! Parallelism is preserved without losing file order by processing chunks in
//! *waves*: a wave of chunks is scanned concurrently, then its results are
//! pushed in chunk order before the next wave starts.

use std::path::PathBuf;
use std::thread;

use crossbeam_channel::{bounded, Receiver};
use pyo3::exceptions::PyStopIteration;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyString};
use rayon::prelude::*;

use crate::error::{Error as CoreError, Result as CoreResult};
use crate::matcher::{LineFilter, MatchOptions};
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
