//! JSON Lines filtering.
//!
//! JSONL is the ideal shape for this engine: exactly one record per line, so
//! the newline-aligned chunking used for raw scanning applies unchanged and
//! records can be parsed fully in parallel.

use rayon::prelude::*;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::predicate::PredicateSet;
use crate::source::{lines, split_chunks, Source};

/// What to do about a line that is not valid JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnBadLine {
    /// Ignore it. The right default for logs, where a truncated final record or
    /// an interleaved plain-text line is routine.
    Skip,
    /// Abort the whole scan with the offending line number.
    Fail,
}

#[derive(Debug, Clone, Copy)]
pub struct JsonOptions {
    pub limit: Option<usize>,
    pub chunks: usize,
    pub on_bad_line: OnBadLine,
}

impl Default for JsonOptions {
    fn default() -> Self {
        Self {
            limit: None,
            chunks: 0,
            on_bad_line: OnBadLine::Skip,
        }
    }
}

/// A matching record together with where it came from.
#[derive(Debug, Clone)]
pub struct Record {
    pub line_no: u64,
    pub value: Value,
}

/// Number of lines that failed to parse, when `on_bad_line` is `Skip`.
#[derive(Debug, Clone, Default)]
pub struct JsonStats {
    pub skipped: u64,
}

/// What one chunk found.
///
/// Line numbers here are **chunk-local**. A chunk does not know how many lines
/// preceded it, so the caller adds that base — see [`ChunkOut::error`] for why
/// the error carries a local number too.
pub struct ChunkOut {
    /// Lines the chunk contained, matching or not. Feeds the caller's running
    /// base so the next chunk's numbers come out absolute.
    pub total_lines: u64,
    pub skipped: u64,
    pub hits: Vec<(u64, Value)>,
    /// The first malformed line, under [`OnBadLine::Fail`]. Its line number is
    /// chunk-local and must be rebased by the caller before it is reported.
    pub error: Option<Error>,
}

/// Filters one newline-aligned chunk of JSON Lines.
///
/// Shared by [`scan_json`] and the streaming iterator so the two cannot disagree
/// about blank lines, bad lines, or the `limit` short-cut. `data` must start on
/// a line boundary; [`split_chunks`] guarantees that.
pub fn scan_chunk(data: &[u8], filters: &PredicateSet, opts: JsonOptions) -> ChunkOut {
    let mut hits = Vec::new();
    let mut idx: u64 = 0;
    let mut skipped = 0u64;
    let mut error = None;

    for line in lines(data) {
        // Only the first `limit` matches overall can survive the merge, so a
        // chunk that already holds that many need not parse anything further. It
        // still walks the remaining lines, because the line count feeds the
        // absolute numbering — but walking is a memchr sweep, while parsing JSON
        // is not.
        //
        // Not applied under `Fail`, where the caller has asked for every line to
        // be validated and skipping some would hide errors.
        if opts.on_bad_line == OnBadLine::Skip && opts.limit.is_some_and(|l| hits.len() >= l) {
            idx += 1;
            continue;
        }
        let trimmed = trim_ascii(line);
        if trimmed.is_empty() {
            idx += 1;
            continue;
        }
        match serde_json::from_slice::<Value>(trimmed) {
            Ok(value) => {
                if filters.is_empty() || filters.matches(&value) {
                    hits.push((idx, value));
                }
            }
            Err(e) => match opts.on_bad_line {
                OnBadLine::Skip => skipped += 1,
                OnBadLine::Fail => {
                    if error.is_none() {
                        error = Some(Error::parse(idx, e.to_string()));
                    }
                }
            },
        }
        idx += 1;
    }

    ChunkOut {
        total_lines: idx,
        skipped,
        hits,
        error,
    }
}

/// Rebases a chunk-local parse error onto absolute line numbers.
///
/// Both callers need this and getting it wrong is silent: the error message
/// would name a line that exists but is not the offending one.
pub fn rebase_error(err: Error, line_base: u64) -> Error {
    match err {
        Error::Parse { line, message } => Error::parse(line_base + line + 1, message),
        other => other,
    }
}

/// Filters a JSON Lines file, returning matching records in file order.
///
/// Every hit is materialised. Prefer the streaming iterator when the match count
/// could be large or is simply unknown.
pub fn scan_json(
    source: &Source,
    filters: &PredicateSet,
    opts: JsonOptions,
) -> Result<(Vec<Record>, JsonStats)> {
    let data = source.as_bytes();
    let ranges = split_chunks(data, opts.chunks);
    if ranges.is_empty() {
        return Ok((Vec::new(), JsonStats::default()));
    }

    // Line numbers must be absolute, but a chunk only knows its own offset, so
    // each chunk reports how many lines it saw and the prefix sum is applied
    // afterwards. This is also why a chunk cannot bail out early on error: it
    // still finishes counting so the reported line number is truthful.
    let outs: Vec<ChunkOut> = ranges
        .par_iter()
        .map(|range| scan_chunk(&data[range.clone()], filters, opts))
        .collect();

    let mut out = Vec::new();
    let mut stats = JsonStats::default();
    let mut line_base: u64 = 0;

    for chunk in outs {
        if let Some(err) = chunk.error {
            return Err(rebase_error(err, line_base));
        }
        stats.skipped += chunk.skipped;
        for (local, value) in chunk.hits {
            if let Some(limit) = opts.limit {
                if out.len() >= limit {
                    return Ok((out, stats));
                }
            }
            out.push(Record {
                line_no: line_base + local + 1,
                value,
            });
        }
        line_base += chunk.total_lines;
    }

    Ok((out, stats))
}

/// `[u8]::trim_ascii` is not available on our minimum supported Rust version.
fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some((first, rest)) = s.split_first() {
        if first.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = s.split_last() {
        if last.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SAMPLE: &str = concat!(
        r#"{"status":200,"path":"/","latency":12}"#,
        "\n",
        r#"{"status":404,"path":"/missing","latency":3}"#,
        "\n",
        r#"{"status":500,"path":"/api/v1/x","latency":812}"#,
        "\n",
        r#"{"status":500,"path":"/api/v2/y","latency":45}"#,
        "\n",
    );

    fn src(text: &str) -> Source {
        Source::from_vec(text.as_bytes().to_vec())
    }

    fn preds(entries: Vec<(&str, Value)>) -> PredicateSet {
        PredicateSet::compile(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
        .unwrap()
    }

    #[test]
    fn filters_records_and_reports_line_numbers() {
        let (records, stats) = scan_json(
            &src(SAMPLE),
            &preds(vec![("status", json!(500))]),
            JsonOptions::default(),
        )
        .unwrap();

        assert_eq!(records.len(), 2);
        assert_eq!(records[0].line_no, 3);
        assert_eq!(records[1].line_no, 4);
        assert_eq!(stats.skipped, 0);
    }

    #[test]
    fn combines_clauses() {
        let (records, _) = scan_json(
            &src(SAMPLE),
            &preds(vec![("status", json!(500)), ("latency__gt", json!(100))]),
            JsonOptions::default(),
        )
        .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].value["path"], json!("/api/v1/x"));
    }

    #[test]
    fn an_empty_filter_returns_every_record() {
        let (records, _) = scan_json(
            &src(SAMPLE),
            &PredicateSet::default(),
            JsonOptions::default(),
        )
        .unwrap();
        assert_eq!(records.len(), 4);
    }

    #[test]
    fn malformed_lines_are_skipped_by_default_and_counted() {
        let text = format!("{SAMPLE}not json at all\n{{\"status\":500}}\n");
        let (records, stats) = scan_json(
            &src(&text),
            &preds(vec![("status", json!(500))]),
            JsonOptions::default(),
        )
        .unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(stats.skipped, 1);
    }

    #[test]
    fn malformed_lines_can_be_fatal_and_report_the_right_line() {
        let text = format!("{SAMPLE}not json at all\n");
        let err = scan_json(
            &src(&text),
            &PredicateSet::default(),
            JsonOptions {
                on_bad_line: OnBadLine::Fail,
                ..Default::default()
            },
        )
        .unwrap_err();
        match err {
            Error::Parse { line, .. } => assert_eq!(line, 5),
            other => panic!("expected a parse error, got {other:?}"),
        }
    }

    #[test]
    fn scan_chunk_numbers_lines_from_the_start_of_the_chunk() {
        // The streaming iterator relies on this: a chunk cannot know how many
        // lines preceded it, so it must count from zero and leave the rebasing
        // to the caller. Numbers that were already absolute would be rebased
        // twice.
        let text = "{\"a\":1}\n{\"a\":2}\n{\"a\":3}\n";
        let out = scan_chunk(
            text.as_bytes(),
            &preds(vec![("a", json!(3))]),
            JsonOptions::default(),
        );
        assert_eq!(out.total_lines, 3);
        assert_eq!(out.hits.len(), 1);
        assert_eq!(out.hits[0].0, 2, "expected a chunk-local index, not line 3");
        assert_eq!(out.skipped, 0);
        assert!(out.error.is_none());
    }

    #[test]
    fn scan_chunk_reports_the_first_bad_line_locally_under_fail() {
        let out = scan_chunk(
            "{\"a\":1}\nbroken\nalso broken\n".as_bytes(),
            &PredicateSet::default(),
            JsonOptions {
                on_bad_line: OnBadLine::Fail,
                ..Default::default()
            },
        );
        match out.error {
            Some(Error::Parse { line, .. }) => assert_eq!(line, 1),
            other => panic!("expected a local parse error, got {other:?}"),
        }
    }

    #[test]
    fn rebase_error_makes_a_local_line_number_absolute() {
        // 1-based on the way out: local index 1 in a chunk preceded by 40 lines
        // is line 42.
        match rebase_error(Error::parse(1, "boom"), 40) {
            Error::Parse { line, .. } => assert_eq!(line, 42),
            other => panic!("expected a parse error, got {other:?}"),
        }
        // Anything that is not a parse error passes through untouched.
        assert!(matches!(
            rebase_error(Error::predicate("nope"), 40),
            Error::Predicate { .. }
        ));
    }

    #[test]
    fn blank_lines_are_not_errors() {
        let text = "\n\n{\"a\":1}\n\n";
        let (records, stats) =
            scan_json(&src(text), &PredicateSet::default(), JsonOptions::default()).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].line_no, 3);
        assert_eq!(stats.skipped, 0);
    }

    #[test]
    fn results_are_identical_at_every_chunk_count() {
        let text: String = (0..800)
            .map(|i| format!("{{\"i\":{i},\"even\":{}}}\n", i % 2 == 0))
            .collect();
        let expected: Vec<u64> = (0..800u64).filter(|i| i % 2 == 0).map(|i| i + 1).collect();

        for chunks in [1, 2, 9, 128] {
            let (records, _) = scan_json(
                &src(&text),
                &preds(vec![("even", json!(true))]),
                JsonOptions {
                    chunks,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(
                records.iter().map(|r| r.line_no).collect::<Vec<_>>(),
                expected,
                "chunks={chunks}"
            );
        }
    }

    #[test]
    fn a_regex_predicate_is_identical_at_every_chunk_count() {
        // `Op::Regex` is the only predicate carrying mutable scratch state, so
        // it is the one that could misbehave under parallel evaluation — and
        // the predicate set really is shared across the chunk workers.
        let text: String = (0..800)
            .map(|i| format!("{{\"path\":\"/api/v{}/x\"}}\n", i % 4))
            .collect();
        let expected: Vec<u64> = (0..800u64).filter(|i| i % 4 != 0).map(|i| i + 1).collect();

        for chunks in [1, 2, 9, 128] {
            let (records, _) = scan_json(
                &src(&text),
                &preds(vec![("path__regex", json!(r"/api/v[123]/"))]),
                JsonOptions {
                    chunks,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(
                records.iter().map(|r| r.line_no).collect::<Vec<_>>(),
                expected,
                "chunks={chunks}"
            );
        }
    }

    #[test]
    fn limit_takes_the_first_records() {
        let (records, _) = scan_json(
            &src(SAMPLE),
            &PredicateSet::default(),
            JsonOptions {
                limit: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].line_no, 1);
        assert_eq!(records[1].line_no, 2);
    }

    #[test]
    fn nested_field_paths_work() {
        let text = "{\"user\":{\"id\":7,\"name\":\"ada\"}}\n{\"user\":{\"id\":9}}\n";
        let (records, _) = scan_json(
            &src(text),
            &preds(vec![("user.id", json!(7))]),
            JsonOptions::default(),
        )
        .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].value["user"]["name"], json!("ada"));
    }
}
