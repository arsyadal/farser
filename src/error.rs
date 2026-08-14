//! Error type for the pure-Rust core.
//!
//! The Python layer maps each variant onto a dedicated exception class in
//! `crate::pybridge::errors`; keeping this type free of PyO3 means the core can
//! be built and tested without a Python interpreter.

use std::fmt;
use std::path::Path;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    /// The input file could not be opened or read.
    File {
        path: String,
        source: std::io::Error,
    },
    /// A regular expression failed to compile.
    Pattern { pattern: String, message: String },
    /// A filter expression was malformed (unknown operator, bad value type…).
    Predicate { message: String },
    /// A record could not be parsed in a format that requires structure.
    Parse { line: u64, message: String },
    /// The file is larger than this platform's address space.
    TooLarge { path: String, len: u64 },
    /// The thread pool could not be configured.
    Config { message: String },
}

impl Error {
    pub fn file(path: &Path, source: std::io::Error) -> Self {
        Error::File {
            path: path.display().to_string(),
            source,
        }
    }

    pub fn pattern(pattern: impl Into<String>, message: impl Into<String>) -> Self {
        Error::Pattern {
            pattern: pattern.into(),
            message: message.into(),
        }
    }

    pub fn predicate(message: impl Into<String>) -> Self {
        Error::Predicate {
            message: message.into(),
        }
    }

    pub fn parse(line: u64, message: impl Into<String>) -> Self {
        Error::Parse {
            line,
            message: message.into(),
        }
    }

    pub fn config(message: impl Into<String>) -> Self {
        Error::Config {
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::File { path, source } => write!(f, "cannot read {path}: {source}"),
            Error::Pattern { pattern, message } => {
                write!(f, "invalid pattern {pattern:?}: {message}")
            }
            Error::Predicate { message } => write!(f, "invalid filter: {message}"),
            Error::Parse { line, message } => write!(f, "parse error on line {line}: {message}"),
            Error::TooLarge { path, len } => write!(
                f,
                "{path} is {len} bytes, which exceeds the addressable range of this platform"
            ),
            Error::Config { message } => write!(f, "configuration error: {message}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::File { source, .. } => Some(source),
            _ => None,
        }
    }
}
