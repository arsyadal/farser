//! # farser — parse further, faster
//!
//! A zero-copy, multi-threaded scanning engine for very large text files:
//! server logs, JSON Lines, and CSV. The crate is usable as a plain Rust
//! library; with the `python` feature (on by default) it additionally exposes a
//! CPython extension module built by [maturin](https://maturin.rs).
//!
//! ## How it works
//!
//! 1. The file is memory-mapped, so the kernel pages it in on demand instead of
//!    the process buffering gigabytes of it.
//! 2. The mapped bytes are cut into newline-aligned chunks — never mid-line.
//! 3. Each chunk is scanned sequentially by one rayon worker; the chunks run in
//!    parallel across all cores.
//! 4. Matching is done on raw bytes, so lines containing invalid UTF-8 are
//!    matched like any other rather than being silently discarded.
//!
//! ```no_run
//! use farser::{matcher::{LineFilter, MatchOptions}, scan::{scan, ScanOptions}, source::Source};
//! use std::path::Path;
//!
//! let source = Source::open(Path::new("access.log"), true)?;
//! let filter = LineFilter::new(r#"HTTP/1\.1" 5\d{2}"#, MatchOptions::default())?;
//! for hit in scan(&source, &filter, ScanOptions::default())? {
//!     println!("{}: {}", hit.line_no, String::from_utf8_lossy(&hit.bytes));
//! }
//! # Ok::<(), farser::error::Error>(())
//! ```

pub mod agg;
pub mod csvfilter;
pub mod error;
pub mod jsonl;
pub mod matcher;
pub mod predicate;
pub mod scan;
pub mod source;

#[cfg(feature = "python")]
mod pybridge;

/// Crate version, re-exported so the Python layer and the CLI agree with Cargo.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

use std::sync::OnceLock;

static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();

/// Fixes the number of worker threads used by every subsequent operation.
///
/// Returns an error if the pool has already been built — which happens on the
/// first scan — because rayon pools are immutable once created. Call this
/// before any other `farser` call, or not at all.
pub fn set_threads(n: usize) -> error::Result<()> {
    if n == 0 {
        return Err(error::Error::config("thread count must be at least 1"));
    }
    if POOL.get().is_some() {
        return Err(error::Error::config(
            "thread count is already fixed; set_threads must be called before the first scan",
        ));
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(n)
        .thread_name(|i| format!("farser-{i}"))
        .build()
        .map_err(|e| error::Error::config(e.to_string()))?;
    POOL.set(pool)
        .map_err(|_| error::Error::config("thread count was fixed concurrently"))?;
    Ok(())
}

/// Runs `f` on farser's thread pool, creating the default pool on first use.
///
/// Everything CPU-bound goes through here so that `set_threads` has a single
/// place to take effect, and so farser never fights the caller's own rayon pool.
pub fn in_pool<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    let pool = POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .thread_name(|i| format!("farser-{i}"))
            .build()
            .expect("failed to build default thread pool")
    });
    pool.install(f)
}

/// Number of worker threads currently in use.
pub fn threads() -> usize {
    match POOL.get() {
        Some(p) => p.current_num_threads(),
        None => std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
    }
}
