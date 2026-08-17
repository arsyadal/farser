//! CSV filtering.
//!
//! ## Why this back-end is not chunk-parallel
//!
//! Every other path in farser splits the file on newlines and hands the pieces
//! to different threads. CSV forbids that: a quoted field may legally contain a
//! newline, so a byte offset that looks like a record boundary can be the
//! middle of a value. Splitting there does not produce a slower answer — it
//! produces a *wrong* one, silently.
//!
//! So records are decoded sequentially by the `csv` crate (which is fast enough
//! that decoding is rarely the bottleneck) and gathered into batches; predicate
//! evaluation, the part that actually scales, runs across those batches in
//! parallel.

use rayon::prelude::*;
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::predicate::PredicateSet;
use crate::source::Source;

/// Records decoded before a batch is handed to the workers. Large enough to
/// amortise the hand-off, small enough to keep memory bounded.
const BATCH_RECORDS: usize = 8192;

#[derive(Debug, Clone)]
pub struct CsvOptions {
    pub limit: Option<usize>,
    /// Treat the first record as column names. With `false`, columns are named
    /// `c0`, `c1`, … so filters still have something to address.
    pub has_header: bool,
    /// Field separator.
    pub delimiter: u8,
    /// Only these columns appear in the output. `None` keeps all of them.
    pub columns: Option<Vec<String>>,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            limit: None,
            has_header: true,
            delimiter: b',',
            columns: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CsvRecord {
    /// 1-based record number, not counting the header.
    pub record_no: u64,
    pub fields: Map<String, Value>,
}

/// Filters a CSV file, returning matching records in file order.
///
/// Every hit is materialised. On a file where the filter keeps a large fraction
/// of a big input, prefer [`stream_csv`], which holds one batch at a time.
pub fn scan_csv(
    source: &Source,
    filters: &PredicateSet,
    opts: &CsvOptions,
) -> Result<Vec<CsvRecord>> {
    let mut out = Vec::new();
    stream_csv(source, filters, opts, |batch| {
        out.extend(batch);
        true
    })?;
    Ok(out)
}

/// Drives the decode → filter → project pipeline, handing each surviving batch
/// to `sink` in file order.
///
/// `sink` returns `false` to stop early — the streaming iterator uses that when
/// its consumer goes away. [`scan_csv`] is a thin wrapper that appends every
/// batch to one vector, so the batch and streaming paths cannot drift apart on
/// how a filter is applied, how `limit` is counted, or how columns are
/// projected.
pub fn stream_csv<F>(
    source: &Source,
    filters: &PredicateSet,
    opts: &CsvOptions,
    mut sink: F,
) -> Result<()>
where
    F: FnMut(Vec<CsvRecord>) -> bool,
{
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(opts.has_header)
        .delimiter(opts.delimiter)
        // Rows with the wrong number of fields are common in real exports and
        // should not abort the scan; short rows simply lack those keys.
        .flexible(true)
        .from_reader(source.as_bytes());

    let headers: Vec<String> = if opts.has_header {
        reader
            .headers()
            .map_err(|e| Error::parse(1, e.to_string()))?
            .iter()
            .map(|h| h.trim().to_string())
            .collect()
    } else {
        Vec::new()
    };

    check_headers(&headers, opts)?;

    // Counted across batches, because `limit` is a limit on the whole scan.
    let mut emitted: usize = 0;
    // Held as an already-wrapped `Value::Object` rather than a bare `Map`: the
    // predicates evaluate against a `Value`, and wrapping at filter time meant
    // cloning the whole map once per record just to build the wrapper.
    let mut batch: Vec<(u64, Value)> = Vec::with_capacity(BATCH_RECORDS);
    let mut record_no: u64 = 0;
    let mut raw = csv::StringRecord::new();

    loop {
        let has_more = reader
            .read_record(&mut raw)
            .map_err(|e| Error::parse(record_no + 1, e.to_string()))?;

        if has_more {
            record_no += 1;
            batch.push((record_no, Value::Object(to_map(&raw, &headers))));
        }

        let flush = !has_more || batch.len() >= BATCH_RECORDS;
        if flush && !batch.is_empty() {
            let taken = std::mem::take(&mut batch);
            // The pool is entered here, per batch, rather than around this whole
            // function: `sink` may block waiting for a slow consumer, and doing
            // that on a rayon worker parks a thread the pool is counting on.
            // Decoding and handing over therefore stay on the calling thread.
            let mut kept: Vec<(u64, Value)> = crate::in_pool(|| {
                taken
                    .into_par_iter()
                    .filter(|(_, value)| filters.is_empty() || filters.matches(value))
                    .collect()
            });
            // `into_par_iter().filter().collect()` on a Vec preserves order, but
            // sorting makes that guarantee explicit rather than incidental.
            kept.sort_by_key(|(n, _)| *n);

            let mut ready: Vec<CsvRecord> = Vec::with_capacity(kept.len());
            for (n, value) in kept {
                if opts.limit.is_some_and(|l| emitted >= l) {
                    break;
                }
                emitted += 1;
                let Value::Object(fields) = value else {
                    unreachable!("every batch entry is built as Value::Object")
                };
                ready.push(CsvRecord {
                    record_no: n,
                    fields: project(fields, opts.columns.as_deref()),
                });
            }

            let done = opts.limit.is_some_and(|l| emitted >= l);
            // An empty batch is not worth a hand-off, and the sink is under no
            // obligation to tolerate one.
            if !ready.is_empty() && !sink(ready) {
                return Ok(());
            }
            if done {
                return Ok(());
            }
            batch = Vec::with_capacity(BATCH_RECORDS);
        }

        if !has_more {
            break;
        }
    }

    Ok(())
}

/// Validates `opts.columns` against the file's header without scanning it.
///
/// The streaming iterator calls this before it starts its producer thread, so a
/// misspelled column name raises at the call that created the iterator rather
/// than on the first `next()` — which is where `scan_csv` reports it, and where
/// callers will look.
pub fn check_columns(source: &Source, opts: &CsvOptions) -> Result<()> {
    if opts.columns.is_none() || !opts.has_header {
        return Ok(());
    }
    check_headers(&headers(source, opts.delimiter)?, opts)
}

/// A headerless file has nothing to check against, so positional names are
/// accepted as given.
fn check_headers(headers: &[String], opts: &CsvOptions) -> Result<()> {
    let Some(wanted) = &opts.columns else {
        return Ok(());
    };
    if !opts.has_header {
        return Ok(());
    }
    if let Some(missing) = wanted.iter().find(|c| !headers.contains(c)) {
        return Err(Error::predicate(format!(
            "column {missing:?} is not in the header: {}",
            headers.join(", ")
        )));
    }
    Ok(())
}

/// Reads just the header row.
pub fn headers(source: &Source, delimiter: u8) -> Result<Vec<String>> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .delimiter(delimiter)
        .flexible(true)
        .from_reader(source.as_bytes());
    Ok(reader
        .headers()
        .map_err(|e| Error::parse(1, e.to_string()))?
        .iter()
        .map(|h| h.trim().to_string())
        .collect())
}

fn to_map(record: &csv::StringRecord, headers: &[String]) -> Map<String, Value> {
    let mut map = Map::with_capacity(record.len());
    for (i, field) in record.iter().enumerate() {
        let key = match headers.get(i) {
            Some(h) if !h.is_empty() => h.clone(),
            // Unnamed or surplus columns still need a stable address.
            _ => format!("c{i}"),
        };
        map.insert(key, Value::String(field.to_string()));
    }
    map
}

fn project(fields: Map<String, Value>, columns: Option<&[String]>) -> Map<String, Value> {
    match columns {
        None => fields,
        Some(wanted) => {
            let mut out = Map::with_capacity(wanted.len());
            for name in wanted {
                if let Some(v) = fields.get(name) {
                    out.insert(name.clone(), v.clone());
                }
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SAMPLE: &str = "\
name,status,latency
alpha,200,12
beta,404,3
gamma,500,812
delta,500,45
";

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
    fn filters_by_header_name() {
        let got = scan_csv(
            &src(SAMPLE),
            &preds(vec![("status", json!(500))]),
            &CsvOptions::default(),
        )
        .unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].fields["name"], json!("gamma"));
        assert_eq!(got[0].record_no, 3);
        assert_eq!(got[1].record_no, 4);
    }

    #[test]
    fn numeric_comparison_works_on_string_cells() {
        // Everything in CSV is text; the filter still has to compare as numbers.
        let got = scan_csv(
            &src(SAMPLE),
            &preds(vec![("latency__gt", json!(100))]),
            &CsvOptions::default(),
        )
        .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].fields["name"], json!("gamma"));
    }

    #[test]
    fn a_newline_inside_a_quoted_field_does_not_split_the_record() {
        // The exact case that rules out naive byte chunking.
        let text = "name,note\nalpha,\"line one\nline two\"\nbeta,plain\n";
        let got = scan_csv(&src(text), &PredicateSet::default(), &CsvOptions::default()).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].fields["note"], json!("line one\nline two"));
        assert_eq!(got[1].fields["name"], json!("beta"));
    }

    #[test]
    fn quoted_delimiters_and_escaped_quotes_survive() {
        let text = "a,b\n\"x,y\",\"she said \"\"hi\"\"\"\n";
        let got = scan_csv(&src(text), &PredicateSet::default(), &CsvOptions::default()).unwrap();
        assert_eq!(got[0].fields["a"], json!("x,y"));
        assert_eq!(got[0].fields["b"], json!("she said \"hi\""));
    }

    #[test]
    fn headerless_files_use_positional_names() {
        let text = "alpha,200\nbeta,500\n";
        let got = scan_csv(
            &src(text),
            &preds(vec![("c1", json!(500))]),
            &CsvOptions {
                has_header: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].fields["c0"], json!("beta"));
    }

    #[test]
    fn column_projection_keeps_only_what_was_asked_for() {
        let got = scan_csv(
            &src(SAMPLE),
            &preds(vec![("status", json!(500))]),
            &CsvOptions {
                columns: Some(vec!["name".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(got[0].fields.len(), 1);
        assert_eq!(got[0].fields["name"], json!("gamma"));
    }

    #[test]
    fn an_unknown_projection_column_is_an_error() {
        let err = scan_csv(
            &src(SAMPLE),
            &PredicateSet::default(),
            &CsvOptions {
                columns: Some(vec!["nope".into()]),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, Error::Predicate { .. }));
    }

    #[test]
    fn ragged_rows_do_not_abort_the_scan() {
        let text = "a,b,c\n1,2\n3,4,5\n";
        let got = scan_csv(&src(text), &PredicateSet::default(), &CsvOptions::default()).unwrap();
        assert_eq!(got.len(), 2);
        assert!(!got[0].fields.contains_key("c"));
        assert_eq!(got[1].fields["c"], json!("5"));
    }

    #[test]
    fn a_custom_delimiter_is_honoured() {
        let text = "a\tb\n1\t2\n";
        let got = scan_csv(
            &src(text),
            &PredicateSet::default(),
            &CsvOptions {
                delimiter: b'\t',
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(got[0].fields["b"], json!("2"));
    }

    #[test]
    fn limit_takes_the_first_records() {
        let got = scan_csv(
            &src(SAMPLE),
            &PredicateSet::default(),
            &CsvOptions {
                limit: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].record_no, 1);
        assert_eq!(got[1].record_no, 2);
    }

    #[test]
    fn ordering_holds_across_batch_boundaries() {
        let mut text = String::from("i\n");
        for i in 0..(BATCH_RECORDS * 2 + 17) {
            text.push_str(&format!("{i}\n"));
        }
        let got = scan_csv(
            &src(&text),
            &PredicateSet::default(),
            &CsvOptions::default(),
        )
        .unwrap();
        assert_eq!(got.len(), BATCH_RECORDS * 2 + 17);
        for (i, rec) in got.iter().enumerate() {
            assert_eq!(rec.record_no, i as u64 + 1);
            assert_eq!(rec.fields["i"], json!(i.to_string()));
        }
    }

    #[test]
    fn a_regex_predicate_holds_across_batch_boundaries() {
        // `Op::Regex` is the only predicate carrying mutable scratch state, so
        // it is the one that could misbehave under parallel evaluation. The
        // input spans several batches so rayon really does split it.
        let mut text = String::from("i,path\n");
        for i in 0..(BATCH_RECORDS * 2 + 17) {
            text.push_str(&format!("{i},/api/v{}/x\n", i % 4));
        }
        let got = scan_csv(
            &src(&text),
            &preds(vec![("path__regex", json!(r"/api/v[123]/"))]),
            &CsvOptions::default(),
        )
        .unwrap();

        let expected: Vec<u64> = (0..(BATCH_RECORDS * 2 + 17) as u64)
            .filter(|i| i % 4 != 0)
            .map(|i| i + 1)
            .collect();
        assert_eq!(
            got.iter().map(|r| r.record_no).collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn streaming_hands_over_more_than_one_batch() {
        // The point of streaming is that the caller sees results before the file
        // has been read, so the record count alone is not enough: the sink has
        // to be called repeatedly.
        let mut text = String::from("i\n");
        for i in 0..(BATCH_RECORDS * 2 + 17) {
            text.push_str(&format!("{i}\n"));
        }
        let mut batches = 0;
        let mut seen = Vec::new();
        stream_csv(
            &src(&text),
            &PredicateSet::default(),
            &CsvOptions::default(),
            |batch| {
                batches += 1;
                seen.extend(batch.iter().map(|r| r.record_no));
                true
            },
        )
        .unwrap();

        assert!(batches > 1, "everything arrived in one batch");
        assert_eq!(seen.len(), BATCH_RECORDS * 2 + 17);
        assert!(seen.windows(2).all(|w| w[0] < w[1]), "not in file order");
    }

    #[test]
    fn streaming_stops_when_the_sink_says_so() {
        // Modelling a consumer that was dropped: the rest of the file must not
        // be decoded.
        let mut text = String::from("i\n");
        for i in 0..(BATCH_RECORDS * 4) {
            text.push_str(&format!("{i}\n"));
        }
        let mut batches = 0;
        stream_csv(
            &src(&text),
            &PredicateSet::default(),
            &CsvOptions::default(),
            |_| {
                batches += 1;
                false
            },
        )
        .unwrap();
        assert_eq!(batches, 1);
    }

    #[test]
    fn a_limit_is_counted_across_batches_not_within_one() {
        // `limit` used to be checked against the length of the output vector,
        // which only worked because there was a single vector. Streaming has one
        // per batch, so the count has to outlive them.
        let mut text = String::from("i\n");
        for i in 0..(BATCH_RECORDS * 3) {
            text.push_str(&format!("{i}\n"));
        }
        let source = src(&text);
        let want = BATCH_RECORDS + 5;
        let opts = CsvOptions {
            limit: Some(want),
            ..Default::default()
        };

        let mut seen = Vec::new();
        stream_csv(&source, &PredicateSet::default(), &opts, |batch| {
            seen.extend(batch.iter().map(|r| r.record_no));
            true
        })
        .unwrap();
        assert_eq!(seen.len(), want);
        assert_eq!(*seen.last().unwrap(), want as u64);

        // And the collecting wrapper has to agree with it.
        let got = scan_csv(&source, &PredicateSet::default(), &opts).unwrap();
        assert_eq!(got.len(), want);
    }

    #[test]
    fn an_empty_file_yields_nothing() {
        let got = scan_csv(&src(""), &PredicateSet::default(), &CsvOptions::default()).unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn a_header_only_file_yields_nothing() {
        let got = scan_csv(
            &src("a,b,c\n"),
            &PredicateSet::default(),
            &CsvOptions::default(),
        )
        .unwrap();
        assert!(got.is_empty());
    }
}
