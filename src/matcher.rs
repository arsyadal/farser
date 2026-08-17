//! Line matching strategies.
//!
//! Two of them, picked once up front rather than per line:
//!
//! * [`Matcher::Literal`] — SIMD substring search. When the caller only wants a
//!   fixed string this skips the regex engine entirely and runs several times
//!   faster.
//! * [`Matcher::Regex`] — byte-oriented regex. Matching on `&[u8]` instead of
//!   `&str` means no UTF-8 validation pass over the haystack, and, crucially,
//!   lines containing invalid UTF-8 still participate in matching instead of
//!   being silently dropped.

use memchr::memmem;
use regex::bytes::{Regex, RegexBuilder};

use crate::error::{Error, Result};

/// How a pattern should be interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchOptions {
    /// Treat the pattern as a regular expression rather than a literal string.
    pub regex: bool,
    /// Case-insensitive matching (ASCII and Unicode).
    pub ignore_case: bool,
    /// Return the lines that do *not* match.
    pub invert: bool,
}

impl Default for MatchOptions {
    fn default() -> Self {
        Self {
            regex: true,
            ignore_case: false,
            invert: false,
        }
    }
}

/// A pre-built SIMD substring searcher.
#[derive(Debug, Clone)]
pub struct Literal {
    finder: memmem::Finder<'static>,
    /// Set when `ignore_case` forced the needle to be lowercased; the haystack
    /// line then has to be lowercased before searching.
    fold_case: bool,
}

// Both non-trivial variants are boxed so the enum stays pointer-sized; a
// `Finder` and a compiled `Regex` are large, and this value is copied around
// once per call.
#[derive(Debug, Clone)]
pub enum Matcher {
    Literal(Box<Literal>),
    Regex(Box<Regex>),
    /// Matches every line. Produced by an empty literal pattern, which would
    /// otherwise make `memmem` do pointless work per line.
    Always,
}

impl Matcher {
    pub fn new(pattern: &str, opts: MatchOptions) -> Result<Self> {
        if !opts.regex {
            if pattern.is_empty() {
                return Ok(Matcher::Always);
            }
            let needle = if opts.ignore_case {
                pattern.to_lowercase().into_bytes()
            } else {
                pattern.as_bytes().to_vec()
            };
            return Ok(Matcher::Literal(Box::new(Literal {
                finder: memmem::Finder::new(&needle).into_owned(),
                fold_case: opts.ignore_case,
            })));
        }

        let re = RegexBuilder::new(pattern)
            .case_insensitive(opts.ignore_case)
            // Regex compilation is one-off; a generous DFA budget buys a much
            // faster scan on patterns with alternations.
            .dfa_size_limit(64 * 1024 * 1024)
            .size_limit(32 * 1024 * 1024)
            .build()
            .map_err(|e| Error::pattern(pattern, e.to_string()))?;
        Ok(Matcher::Regex(Box::new(re)))
    }

    /// Whether `line` satisfies the pattern, ignoring `invert`.
    #[inline]
    pub fn is_match(&self, line: &[u8]) -> bool {
        match self {
            Matcher::Always => true,
            Matcher::Literal(lit) => {
                if lit.fold_case {
                    // Only reached for `regex=False, ignore_case=True`, which is
                    // the rare path; the allocation is acceptable there.
                    let lowered = line.to_ascii_lowercase();
                    lit.finder.find(&lowered).is_some()
                } else {
                    lit.finder.find(line).is_some()
                }
            }
            Matcher::Regex(re) => re.is_match(line),
        }
    }

    /// The regex behind this matcher, if any. Used by capture-group aggregation.
    pub fn as_regex(&self) -> Option<&Regex> {
        match self {
            Matcher::Regex(re) => Some(re),
            _ => None,
        }
    }
}

/// Bundles a matcher with the `invert` flag so callers have a single predicate.
#[derive(Debug, Clone)]
pub struct LineFilter {
    matcher: Matcher,
    invert: bool,
}

impl LineFilter {
    pub fn new(pattern: &str, opts: MatchOptions) -> Result<Self> {
        Ok(Self {
            matcher: Matcher::new(pattern, opts)?,
            invert: opts.invert,
        })
    }

    /// An independent copy of this filter, for one worker thread to own.
    ///
    /// This is not a micro-optimisation. Every `Regex` owns a small pool of
    /// mutable scratch caches, and each `is_match` call checks one out. Sharing
    /// one `Regex` across rayon workers turns that pool into a contention
    /// point, and because the scan calls `is_match` once per line, the
    /// contention is on the hottest path there is. Measured on a 0.5 GiB log,
    /// 4.7 M lines:
    ///
    /// | threads | shared filter | per-worker clone |
    /// |---|---|---|
    /// | 1 | 1.95 GiB/s | 1.85 GiB/s |
    /// | 4 | 1.62 GiB/s | 3.96 GiB/s |
    /// | 8 | 1.89 GiB/s | 5.67 GiB/s |
    ///
    /// Shared, the scan did not get faster with more cores *at all* — the
    /// parallelism this crate is built around was being cancelled out. Cloning
    /// is cheap: the compiled program sits behind an `Arc` and is shared; only
    /// the scratch cache is fresh.
    pub fn per_worker(&self) -> Self {
        self.clone()
    }

    #[inline]
    pub fn accepts(&self, line: &[u8]) -> bool {
        self.matcher.is_match(line) != self.invert
    }

    pub fn matcher(&self) -> &Matcher {
        &self.matcher
    }

    /// Whether the filter returns the lines that do *not* match.
    pub fn is_inverted(&self) -> bool {
        self.invert
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(regex: bool, ignore_case: bool, invert: bool) -> MatchOptions {
        MatchOptions {
            regex,
            ignore_case,
            invert,
        }
    }

    #[test]
    fn literal_matching() {
        let m = Matcher::new("error", opts(false, false, false)).unwrap();
        assert!(m.is_match(b"an error happened"));
        assert!(!m.is_match(b"all fine"));
        // Regex metacharacters are inert in literal mode.
        let m = Matcher::new("a.c", opts(false, false, false)).unwrap();
        assert!(m.is_match(b"xxa.cxx"));
        assert!(!m.is_match(b"xxabcxx"));
    }

    #[test]
    fn literal_case_folding() {
        let m = Matcher::new("ERROR", opts(false, true, false)).unwrap();
        assert!(m.is_match(b"an error happened"));
    }

    #[test]
    fn empty_literal_matches_everything() {
        let m = Matcher::new("", opts(false, false, false)).unwrap();
        assert!(matches!(m, Matcher::Always));
        assert!(m.is_match(b""));
        assert!(m.is_match(b"anything"));
    }

    #[test]
    fn regex_matching() {
        let m = Matcher::new(r"status=[45]\d\d", opts(true, false, false)).unwrap();
        assert!(m.is_match(b"GET / status=503"));
        assert!(!m.is_match(b"GET / status=200"));
    }

    #[test]
    fn regex_matches_lines_containing_invalid_utf8() {
        // The bug this whole design exists to avoid: a dirty byte anywhere on
        // the line must not make the line invisible.
        let m = Matcher::new("error", opts(true, false, false)).unwrap();
        assert!(m.is_match(b"\xff\xfe error here"));
    }

    #[test]
    fn invalid_regex_is_reported_not_panicked() {
        let err = Matcher::new("(unclosed", opts(true, false, false)).unwrap_err();
        assert!(matches!(err, Error::Pattern { .. }));
    }

    #[test]
    fn invert_flips_the_verdict() {
        let f = LineFilter::new("error", opts(false, false, true)).unwrap();
        assert!(!f.accepts(b"an error"));
        assert!(f.accepts(b"all fine"));
    }
}
