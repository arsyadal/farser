//! File access and work partitioning.
//!
//! A [`Source`] owns the bytes of an input file, either as a memory map or as a
//! heap buffer, and exposes them as `&[u8]`. [`split_chunks`] cuts that slice
//! into newline-aligned ranges so each worker thread can scan a contiguous
//! region without ever splitting a line in half.

use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::Path;

use memchr::memchr;
use memmap2::Mmap;

use crate::error::{Error, Result};

/// Files at or below this size are simply read into memory. Setting up a memory
/// map costs a syscall plus page-table work that is not worth it for small
/// inputs, and it sidesteps the platform quirks around mapping empty files.
const MMAP_THRESHOLD: usize = 64 * 1024;

/// Target number of chunks per worker thread.
///
/// More chunks than threads means rayon can steal work when one region turns
/// out to be denser than another; too many chunks and per-chunk overhead starts
/// to dominate. Four is the usual sweet spot for scan-shaped workloads.
const CHUNKS_PER_THREAD: usize = 4;

/// Never produce chunks smaller than this. On small files the extra threads
/// cost more in coordination than they save in scanning.
const MIN_CHUNK_BYTES: usize = 256 * 1024;

/// The bytes of an input file, however they were obtained.
pub enum Source {
    /// The file is mapped into the process address space; no copy was made.
    Mapped(Mmap),
    /// The file was read into a heap buffer.
    Buffered(Vec<u8>),
}

impl Source {
    /// Opens `path`, choosing memory mapping or a plain read automatically.
    ///
    /// # Safety of the memory map
    ///
    /// Memory mapping a file is only sound as long as no other process
    /// truncates or rewrites it while the map is alive: the kernel would then
    /// hand us pages that no longer exist, which surfaces as SIGBUS rather than
    /// a catchable error. This is the same contract every mmap-based tool
    /// (ripgrep included) operates under. Callers that cannot guarantee it
    /// should pass `allow_mmap = false`, which forces a copying read.
    pub fn open(path: &Path, allow_mmap: bool) -> Result<Self> {
        let file = File::open(path).map_err(|e| Error::file(path, e))?;
        let len = file.metadata().map_err(|e| Error::file(path, e))?.len();

        // Mapping an empty file fails on Linux and Windows alike, and a tiny
        // map is not worth the syscall, so both cases take the read path.
        if !allow_mmap || len == 0 || len <= MMAP_THRESHOLD as u64 {
            return Self::read_all(path, file, len);
        }

        // A file larger than the address space cannot be mapped at all. On
        // 64-bit targets this is unreachable; on 32-bit it is a real limit.
        if usize::try_from(len).is_err() {
            return Err(Error::TooLarge {
                path: path.display().to_string(),
                len,
            });
        }

        // SAFETY: see the contract documented on this function.
        match unsafe { Mmap::map(&file) } {
            Ok(mmap) => Ok(Source::Mapped(mmap)),
            // Some filesystems (procfs, sysfs, certain network mounts) report a
            // size but refuse to be mapped. Falling back keeps those usable.
            Err(_) => Self::read_all(path, file, len),
        }
    }

    fn read_all(path: &Path, mut file: File, len: u64) -> Result<Self> {
        let mut buf = Vec::with_capacity(len.min(1 << 20) as usize);
        file.read_to_end(&mut buf)
            .map_err(|e| Error::file(path, e))?;
        Ok(Source::Buffered(buf))
    }

    /// Builds a source directly from bytes already in memory. Used by tests and
    /// by callers that already hold the data.
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        Source::Buffered(bytes)
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Source::Mapped(m) => &m[..],
            Source::Buffered(v) => &v[..],
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether the bytes came from a memory map. Reported by `farser.info()`.
    pub fn is_mapped(&self) -> bool {
        matches!(self, Source::Mapped(_))
    }
}

/// Splits `data` into newline-aligned byte ranges, one unit of parallel work each.
///
/// Every returned range starts at the beginning of a line and ends immediately
/// after a `\n` (except the last, which ends at EOF). Ranges are contiguous and
/// cover the whole input exactly once, so a line can never be missed, split, or
/// counted twice — the property the whole parallel design rests on.
///
/// `target_chunks` of zero means "decide from the current rayon pool size".
pub fn split_chunks(data: &[u8], target_chunks: usize) -> Vec<Range<usize>> {
    let len = data.len();
    if len == 0 {
        return Vec::new();
    }

    let target = if target_chunks == 0 {
        rayon::current_num_threads() * CHUNKS_PER_THREAD
    } else {
        target_chunks
    }
    .max(1);

    // Never slice the file finer than MIN_CHUNK_BYTES.
    let max_useful = len.div_ceil(MIN_CHUNK_BYTES).max(1);
    let target = target.min(max_useful);
    if target == 1 {
        // One chunk covering the whole file. `single_range_in_vec_init` fires
        // on `vec![0..len]` because it assumes anyone writing a one-range vec
        // meant `vec![0; len]`; here the single range is exactly the intent,
        // and rewriting it to satisfy that lint only trips another one.
        #[allow(clippy::single_range_in_vec_init)]
        return vec![0..len];
    }

    let approx = len.div_ceil(target);
    let mut chunks = Vec::with_capacity(target);
    let mut start = 0usize;

    while start < len {
        let tentative = start.saturating_add(approx).min(len);
        let end = if tentative >= len {
            len
        } else {
            // Advance to just past the next newline so the chunk ends on a
            // line boundary. If there is no further newline, this chunk simply
            // runs to EOF.
            match memchr(b'\n', &data[tentative..]) {
                Some(off) => tentative + off + 1,
                None => len,
            }
        };
        chunks.push(start..end);
        start = end;
    }

    chunks
}

/// Iterates the lines of `data`, yielding each line without its terminator.
///
/// Both `\n` and `\r\n` are recognised. A trailing final newline does not
/// produce a phantom empty line, but a genuinely empty line in the middle of
/// the file is preserved.
#[inline]
pub fn lines(data: &[u8]) -> Lines<'_> {
    Lines { rest: data }
}

pub struct Lines<'a> {
    rest: &'a [u8],
}

impl<'a> Iterator for Lines<'a> {
    type Item = &'a [u8];

    #[inline]
    fn next(&mut self) -> Option<&'a [u8]> {
        if self.rest.is_empty() {
            return None;
        }
        let (line, rest) = match memchr(b'\n', self.rest) {
            Some(idx) => (&self.rest[..idx], &self.rest[idx + 1..]),
            None => (self.rest, &self.rest[self.rest.len()..]),
        };
        self.rest = rest;
        // Strip the CR of a CRLF pair. A lone CR mid-line is left alone.
        Some(match line.last() {
            Some(&b'\r') => &line[..line.len() - 1],
            _ => line,
        })
    }
}

/// Counts the lines in `data` using the same rules as [`lines`].
pub fn count_lines(data: &[u8]) -> usize {
    if data.is_empty() {
        return 0;
    }
    let newlines = memchr::memchr_iter(b'\n', data).count();
    // A file not ending in a newline still has one final line.
    if data.last() == Some(&b'\n') {
        newlines
    } else {
        newlines + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(data: &[u8]) -> Vec<&[u8]> {
        lines(data).collect()
    }

    #[test]
    fn lines_handles_empty_input() {
        assert!(collect(b"").is_empty());
        assert_eq!(count_lines(b""), 0);
    }

    #[test]
    fn lines_handles_missing_trailing_newline() {
        assert_eq!(collect(b"a\nb"), vec![&b"a"[..], &b"b"[..]]);
        assert_eq!(count_lines(b"a\nb"), 2);
    }

    #[test]
    fn lines_does_not_invent_a_trailing_empty_line() {
        assert_eq!(collect(b"a\nb\n"), vec![&b"a"[..], &b"b"[..]]);
        assert_eq!(count_lines(b"a\nb\n"), 2);
    }

    #[test]
    fn lines_strips_crlf_but_keeps_interior_cr() {
        assert_eq!(collect(b"a\r\nb\r\n"), vec![&b"a"[..], &b"b"[..]]);
        assert_eq!(collect(b"a\rb\n"), vec![&b"a\rb"[..]]);
    }

    #[test]
    fn lines_preserves_interior_blank_lines() {
        assert_eq!(collect(b"a\n\nb\n"), vec![&b"a"[..], &b""[..], &b"b"[..]]);
        assert_eq!(count_lines(b"a\n\nb\n"), 3);
    }

    #[test]
    fn lines_passes_through_invalid_utf8() {
        // The single most important property: dirty bytes must survive.
        let data = b"ok\n\xff\xfe bad\nok2\n";
        let got = collect(data);
        assert_eq!(got.len(), 3);
        assert_eq!(got[1], &b"\xff\xfe bad"[..]);
    }

    #[test]
    fn chunks_cover_input_exactly_once() {
        let data: Vec<u8> = (0..5000)
            .flat_map(|i| format!("line number {i}\n").into_bytes())
            .collect();

        for target in [1, 2, 3, 7, 64, 1000] {
            let chunks = split_chunks(&data, target);
            assert_eq!(chunks[0].start, 0, "target={target}");
            assert_eq!(chunks.last().unwrap().end, data.len(), "target={target}");
            for pair in chunks.windows(2) {
                assert_eq!(pair[0].end, pair[1].start, "gap/overlap at target={target}");
            }
        }
    }

    #[test]
    fn chunks_always_start_on_a_line_boundary() {
        let data: Vec<u8> = (0..5000)
            .flat_map(|i| format!("line number {i}\n").into_bytes())
            .collect();

        for target in [2, 3, 7, 64] {
            for chunk in split_chunks(&data, target) {
                if chunk.start > 0 {
                    assert_eq!(
                        data[chunk.start - 1],
                        b'\n',
                        "chunk starting at {} is mid-line",
                        chunk.start
                    );
                }
            }
        }
    }

    #[test]
    fn chunking_preserves_total_line_count() {
        let data: Vec<u8> = (0..3000)
            .flat_map(|i| format!("row {i}\n").into_bytes())
            .collect();
        let expected = count_lines(&data);

        for target in [1, 2, 5, 33, 500] {
            let total: usize = split_chunks(&data, target)
                .into_iter()
                .map(|r| lines(&data[r]).count())
                .sum();
            assert_eq!(total, expected, "target={target}");
        }
    }

    #[test]
    fn chunking_a_file_without_newlines_yields_one_chunk() {
        let data = vec![b'x'; 4096];
        let chunks = split_chunks(&data, 16);
        assert_eq!(chunks, vec![0..4096]);
    }

    #[test]
    fn chunking_empty_input_yields_nothing() {
        assert!(split_chunks(b"", 8).is_empty());
    }
}
