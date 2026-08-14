//! The parallel scan driver.
//!
//! The shape of the work is deliberately *coarse* parallelism: the file is cut
//! into a handful of newline-aligned chunks (see [`crate::source::split_chunks`])
//! and each chunk is scanned **sequentially** by one worker. Sequential scanning
//! inside a chunk keeps the CPU prefetcher and cache happy, while running the
//! chunks concurrently keeps every core busy.
//!
//! The tempting alternative — a parallel iterator over individual lines — makes
//! every single line a work-stealing task, and the scheduling overhead then
//! dwarfs the few nanoseconds it takes to test a line.

use rayon::prelude::*;

use crate::error::Result;
use crate::matcher::LineFilter;
use crate::source::{count_lines, lines, split_chunks, Source};

/// One matching line, with its 1-based position in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub line_no: u64,
    pub bytes: Vec<u8>,
}

/// Knobs for a scan.
///
/// The derived default — no limit, chunk count chosen from the thread pool — is
/// what every caller wants unless they are testing boundary behaviour.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScanOptions {
    /// Stop after this many matching lines. `None` means collect everything,
    /// which on a multi-gigabyte file with a loose pattern can exhaust memory —
    /// prefer a limit, or [`crate::scan::scan_chunks_streaming`], for open-ended
    /// queries.
    pub limit: Option<usize>,
    /// Number of chunks to split the input into. `0` derives it from the
    /// current thread pool. Overriding it is mainly useful in tests, where
    /// forcing many small chunks exercises the boundary logic.
    pub chunks: usize,
}

/// Result of scanning a single chunk.
struct ChunkResult {
    /// Total lines in the chunk, whether or not they matched. Needed to turn
    /// chunk-local line indices into absolute line numbers.
    total_lines: u64,
    /// Matching lines, with chunk-local 0-based indices.
    hits: Vec<(u64, Vec<u8>)>,
}

fn scan_chunk(data: &[u8], filter: &LineFilter, cap: Option<usize>) -> ChunkResult {
    let mut hits = Vec::new();
    let mut idx: u64 = 0;

    for line in lines(data) {
        if filter.accepts(line) {
            hits.push((idx, line.to_vec()));
            if let Some(cap) = cap {
                if hits.len() >= cap {
                    // This chunk already holds more matches than the caller can
                    // possibly take from it (see `cap` derivation in `scan`), so
                    // stop collecting. The remaining lines still have to be
                    // counted so that later chunks get correct absolute line
                    // numbers — but counting newlines is a fast memchr sweep,
                    // not a per-line match.
                    let consumed = consumed_bytes(data, idx + 1);
                    idx += 1 + count_lines(&data[consumed..]) as u64;
                    return ChunkResult {
                        total_lines: idx,
                        hits,
                    };
                }
            }
        }
        idx += 1;
    }

    ChunkResult {
        total_lines: idx,
        hits,
    }
}

/// Byte offset just past the `n`th line of `data`.
fn consumed_bytes(data: &[u8], n: u64) -> usize {
    match memchr::memchr_iter(b'\n', data).nth(n as usize - 1) {
        Some(pos) => pos + 1,
        None => data.len(),
    }
}

/// Scans `source`, returning the matching lines in file order.
pub fn scan(source: &Source, filter: &LineFilter, opts: ScanOptions) -> Result<Vec<Hit>> {
    let data = source.as_bytes();
    let chunks = split_chunks(data, opts.chunks);
    if chunks.is_empty() {
        return Ok(Vec::new());
    }

    // Because results are flattened in chunk order and then truncated to
    // `limit`, only the first `limit` matches can ever survive — so no chunk
    // needs to keep more than `limit` of them. Capping per chunk (rather than
    // against a shared counter) is what keeps the early exit *correct*: a
    // shared counter could let a late chunk exhaust the budget and cause an
    // early chunk to stop before finding matches that genuinely come first.
    let cap = opts.limit;

    let results: Vec<ChunkResult> = chunks
        .par_iter()
        .map(|range| scan_chunk(&data[range.clone()], &filter.per_worker(), cap))
        .collect();

    let total_hits: usize = results.iter().map(|r| r.hits.len()).sum();
    let mut out = Vec::with_capacity(match opts.limit {
        Some(l) => total_hits.min(l),
        None => total_hits,
    });

    let mut line_base: u64 = 0;
    for result in results {
        for (local_idx, bytes) in result.hits {
            if let Some(limit) = opts.limit {
                if out.len() >= limit {
                    return Ok(out);
                }
            }
            out.push(Hit {
                // 1-based, matching grep and every editor on earth.
                line_no: line_base + local_idx + 1,
                bytes,
            });
        }
        line_base += result.total_lines;
    }

    Ok(out)
}

/// Splits the source into chunk byte ranges for the streaming iterator, which
/// walks them one at a time instead of collecting everything up front.
pub fn chunk_ranges(source: &Source, chunks: usize) -> Vec<std::ops::Range<usize>> {
    split_chunks(source.as_bytes(), chunks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matcher::MatchOptions;

    fn build(lines_in: &[&str]) -> Source {
        let mut buf = Vec::new();
        for l in lines_in {
            buf.extend_from_slice(l.as_bytes());
            buf.push(b'\n');
        }
        Source::from_vec(buf)
    }

    fn filter(pattern: &str) -> LineFilter {
        LineFilter::new(pattern, MatchOptions::default()).unwrap()
    }

    fn texts(hits: &[Hit]) -> Vec<String> {
        hits.iter()
            .map(|h| String::from_utf8_lossy(&h.bytes).into_owned())
            .collect()
    }

    #[test]
    fn returns_matches_in_file_order() {
        let src = build(&["a 1", "b 2", "a 3", "c 4", "a 5"]);
        let hits = scan(&src, &filter("^a "), ScanOptions::default()).unwrap();
        assert_eq!(texts(&hits), vec!["a 1", "a 3", "a 5"]);
        assert_eq!(
            hits.iter().map(|h| h.line_no).collect::<Vec<_>>(),
            vec![1, 3, 5]
        );
    }

    #[test]
    fn order_and_line_numbers_survive_any_chunk_count() {
        // 2000 lines, every 7th matches. Forcing wildly different chunk counts
        // is the cheapest way to catch an off-by-one in boundary handling.
        let raw: Vec<String> = (0..2000)
            .map(|i| {
                if i % 7 == 0 {
                    format!("MATCH row {i}")
                } else {
                    format!("plain row {i}")
                }
            })
            .collect();
        let src = build(&raw.iter().map(String::as_str).collect::<Vec<_>>());

        let expected_line_nos: Vec<u64> =
            (0..2000u64).filter(|i| i % 7 == 0).map(|i| i + 1).collect();

        for chunks in [1, 2, 3, 5, 16, 64, 777] {
            let hits = scan(
                &src,
                &filter("MATCH"),
                ScanOptions {
                    limit: None,
                    chunks,
                },
            )
            .unwrap();
            assert_eq!(
                hits.iter().map(|h| h.line_no).collect::<Vec<_>>(),
                expected_line_nos,
                "chunks={chunks}"
            );
        }
    }

    #[test]
    fn limit_returns_the_first_matches_not_an_arbitrary_subset() {
        let raw: Vec<String> = (0..1000).map(|i| format!("MATCH {i}")).collect();
        let src = build(&raw.iter().map(String::as_str).collect::<Vec<_>>());

        for chunks in [1, 4, 32] {
            let hits = scan(
                &src,
                &filter("MATCH"),
                ScanOptions {
                    limit: Some(5),
                    chunks,
                },
            )
            .unwrap();
            assert_eq!(
                texts(&hits),
                vec!["MATCH 0", "MATCH 1", "MATCH 2", "MATCH 3", "MATCH 4"],
                "chunks={chunks}"
            );
        }
    }

    #[test]
    fn limit_zero_returns_nothing() {
        let src = build(&["a", "a", "a"]);
        let hits = scan(
            &src,
            &filter("a"),
            ScanOptions {
                limit: Some(0),
                chunks: 0,
            },
        )
        .unwrap();
        assert!(hits.is_empty());
    }

    #[test]
    fn limit_larger_than_match_count_is_harmless() {
        let src = build(&["a", "b", "a"]);
        let hits = scan(
            &src,
            &filter("a"),
            ScanOptions {
                limit: Some(999),
                chunks: 0,
            },
        )
        .unwrap();
        assert_eq!(texts(&hits), vec!["a", "a"]);
    }

    #[test]
    fn empty_input_yields_nothing() {
        let src = Source::from_vec(Vec::new());
        let hits = scan(&src, &filter("anything"), ScanOptions::default()).unwrap();
        assert!(hits.is_empty());
    }

    #[test]
    fn final_line_without_newline_is_still_scanned() {
        let src = Source::from_vec(b"alpha\nbeta".to_vec());
        let hits = scan(&src, &filter("beta"), ScanOptions::default()).unwrap();
        assert_eq!(texts(&hits), vec!["beta"]);
        assert_eq!(hits[0].line_no, 2);
    }

    #[test]
    fn invalid_utf8_lines_are_matched_and_returned_intact() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"clean line\n");
        buf.extend_from_slice(b"dirty \xff\xfe ERROR line\n");
        let src = Source::from_vec(buf);

        let hits = scan(&src, &filter("ERROR"), ScanOptions::default()).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].bytes, b"dirty \xff\xfe ERROR line".to_vec());
    }

    #[test]
    fn crlf_line_endings_are_normalised() {
        let src = Source::from_vec(b"alpha\r\nbeta\r\n".to_vec());
        let hits = scan(&src, &filter("beta"), ScanOptions::default()).unwrap();
        assert_eq!(hits[0].bytes, b"beta".to_vec());
    }

    #[test]
    fn a_single_enormous_line_is_handled() {
        let mut buf = vec![b'x'; 4 * 1024 * 1024];
        buf.extend_from_slice(b"NEEDLE\n");
        let src = Source::from_vec(buf);
        let hits = scan(&src, &filter("NEEDLE"), ScanOptions::default()).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line_no, 1);
    }
}
