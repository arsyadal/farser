//! Aggregations that never materialise the matching lines.
//!
//! Counting is the case where the parallel design pays off most: no allocation
//! per hit, no result vector, no data crossing back into Python. On a large
//! file this runs at close to memory bandwidth.

use std::collections::HashMap;

use rayon::prelude::*;

use crate::error::{Error, Result};
use crate::matcher::LineFilter;
use crate::source::{lines, split_chunks, Source};

/// Number of lines accepted by `filter`.
pub fn count(source: &Source, filter: &LineFilter, chunks: usize) -> usize {
    let data = source.as_bytes();
    let ranges = split_chunks(data, chunks);
    ranges
        .par_iter()
        .map(|r| {
            let filter = filter.per_worker();
            lines(&data[r.clone()])
                .filter(|l| filter.accepts(l))
                .count()
        })
        .sum()
}

/// Histogram of the text captured by group `group` of the pattern.
///
/// Lines that match but whose capture group did not participate are skipped
/// rather than counted under an empty key — an optional group that failed to
/// bind is not evidence of an empty value.
pub fn count_by(
    source: &Source,
    filter: &LineFilter,
    group: usize,
    chunks: usize,
) -> Result<HashMap<String, usize>> {
    let re = filter.matcher().as_regex().ok_or_else(|| {
        Error::predicate("count_by requires a regular expression pattern (regex=True)")
    })?;

    if group >= re.captures_len() {
        return Err(Error::predicate(format!(
            "capture group {group} does not exist; pattern has {} group(s)",
            re.captures_len().saturating_sub(1)
        )));
    }

    // An inverted filter accepts exactly the lines the pattern does not match,
    // and a line that does not match has no capture to contribute. The
    // histogram is empty by construction, so there is nothing to scan for.
    if filter.is_inverted() {
        return Ok(HashMap::new());
    }

    let data = source.as_bytes();
    let ranges = split_chunks(data, chunks);

    // Each chunk builds a private map, then the maps are merged. No locking on
    // the hot path.
    //
    // The keys borrow straight out of the mapped file. Keying on `String`
    // instead meant an allocation and a UTF-8 pass for every matching line
    // rather than every distinct value; decoding is deferred to the end, where
    // it happens once per key.
    let merged = ranges
        .par_iter()
        .map(|r| {
            // The capture regex needs its own cache for the same reason the
            // filter does; it runs once per line.
            let re = re.clone();
            // Reused across the whole chunk. `captures()` allocates a fresh
            // slot vector per call, which on a matching line is the single
            // largest cost in this loop.
            let mut locs = re.capture_locations();
            let mut local: HashMap<&[u8], usize> = HashMap::new();
            for line in lines(&data[r.clone()]) {
                // No separate `filter.accepts` pass: the filter's matcher *is*
                // this regex, and `captures_read` already reports whether the
                // line matched. Testing first meant scanning every line twice.
                if re.captures_read(&mut locs, line).is_none() {
                    continue;
                }
                if let Some((start, end)) = locs.get(group) {
                    *local.entry(&line[start..end]).or_insert(0) += 1;
                }
            }
            local
        })
        .reduce(HashMap::new, |mut a, mut b| {
            // Merge the smaller map into the larger one.
            if a.len() < b.len() {
                std::mem::swap(&mut a, &mut b);
            }
            for (k, v) in b {
                *a.entry(k).or_insert(0) += v;
            }
            a
        });

    // `from_utf8_lossy` is not injective — two distinct byte keys holding
    // different invalid sequences both decode to U+FFFD — so the counts have to
    // be summed here rather than inserted. That collapsing is the same
    // behaviour as before; only the point at which it happens has moved.
    let mut out: HashMap<String, usize> = HashMap::with_capacity(merged.len());
    for (k, v) in merged {
        *out.entry(String::from_utf8_lossy(k).into_owned())
            .or_insert(0) += v;
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matcher::MatchOptions;

    fn src(text: &str) -> Source {
        Source::from_vec(text.as_bytes().to_vec())
    }

    fn filter(pattern: &str) -> LineFilter {
        LineFilter::new(pattern, MatchOptions::default()).unwrap()
    }

    #[test]
    fn counts_match_scan_results_at_every_chunk_count() {
        let text: String = (0..1500)
            .map(|i| {
                if i % 3 == 0 {
                    format!("hit {i}\n")
                } else {
                    format!("miss {i}\n")
                }
            })
            .collect();
        let source = src(&text);

        for chunks in [1, 2, 7, 40, 500] {
            assert_eq!(
                count(&source, &filter("^hit"), chunks),
                500,
                "chunks={chunks}"
            );
        }
    }

    #[test]
    fn counting_an_empty_file_yields_zero() {
        assert_eq!(count(&src(""), &filter("x"), 0), 0);
    }

    #[test]
    fn count_by_builds_a_histogram_from_a_capture_group() {
        let source =
            src("GET /a status=200\nGET /b status=404\nGET /c status=200\nGET /d status=500\n");
        let counts = count_by(&source, &filter(r"status=(\d+)"), 1, 0).unwrap();
        assert_eq!(counts.get("200"), Some(&2));
        assert_eq!(counts.get("404"), Some(&1));
        assert_eq!(counts.get("500"), Some(&1));
        assert_eq!(counts.len(), 3);
    }

    #[test]
    fn count_by_is_stable_across_chunk_counts() {
        let text: String = (0..900)
            .map(|i| format!("status={}\n", if i % 2 == 0 { 200 } else { 500 }))
            .collect();
        let source = src(&text);

        for chunks in [1, 3, 64] {
            let counts = count_by(&source, &filter(r"status=(\d+)"), 1, chunks).unwrap();
            assert_eq!(counts["200"], 450, "chunks={chunks}");
            assert_eq!(counts["500"], 450, "chunks={chunks}");
        }
    }

    #[test]
    fn count_by_collapses_keys_that_decode_to_the_same_text() {
        // The map is keyed on raw bytes and decoded only at the end, so two
        // distinct invalid sequences reach the decode separately — and both
        // become the same run of replacement characters. They have to be summed
        // there, not inserted, or the deferral would turn one key into two.
        let mut bytes = Vec::new();
        for _ in 0..200 {
            bytes.extend_from_slice(b"k=\xff\xfe\n");
            bytes.extend_from_slice(b"k=\xff\xfd\n");
        }
        let source = Source::from_vec(bytes);

        for chunks in [1, 2, 16] {
            let counts = count_by(&source, &filter(r"(?-u)k=(..)"), 1, chunks).unwrap();
            assert_eq!(counts.len(), 1, "chunks={chunks}");
            assert_eq!(counts.values().sum::<usize>(), 400, "chunks={chunks}");
        }
    }

    #[test]
    fn count_by_with_an_inverted_filter_is_empty() {
        // The lines the filter accepts are the ones the pattern did not match,
        // so none of them has a capture. The early return has to agree with
        // what the loop would have produced: nothing.
        let f = LineFilter::new(
            r"status=(\d+)",
            MatchOptions {
                invert: true,
                ..Default::default()
            },
        )
        .unwrap();
        let counts = count_by(&src("status=200\nno status here\n"), &f, 1, 0).unwrap();
        assert!(counts.is_empty());
    }

    #[test]
    fn count_by_rejects_a_literal_pattern() {
        let f = LineFilter::new(
            "status",
            MatchOptions {
                regex: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(count_by(&src("status=200\n"), &f, 1, 0).is_err());
    }

    #[test]
    fn count_by_rejects_an_out_of_range_group() {
        let err = count_by(&src("x\n"), &filter(r"(\d+)"), 5, 0).unwrap_err();
        assert!(matches!(err, Error::Predicate { .. }));
    }
}
