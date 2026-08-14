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

    let data = source.as_bytes();
    let ranges = split_chunks(data, chunks);

    // Each chunk builds a private map, then the maps are merged. No locking on
    // the hot path.
    let merged = ranges
        .par_iter()
        .map(|r| {
            let filter = filter.per_worker();
            // The capture regex needs its own cache for the same reason the
            // filter does; `captures` is called once per matching line.
            let re = re.clone();
            let mut local: HashMap<String, usize> = HashMap::new();
            for line in lines(&data[r.clone()]) {
                if !filter.accepts(line) {
                    continue;
                }
                if let Some(caps) = re.captures(line) {
                    if let Some(m) = caps.get(group) {
                        *local
                            .entry(String::from_utf8_lossy(m.as_bytes()).into_owned())
                            .or_insert(0) += 1;
                    }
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

    Ok(merged)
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
