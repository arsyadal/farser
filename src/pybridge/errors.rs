//! Python exception hierarchy and the mapping from [`crate::error::Error`].

use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyFileNotFoundError, PyIsADirectoryError, PyPermissionError};
use pyo3::prelude::*;
use pyo3::types::PyModule;

use crate::error::Error;

create_exception!(
    _farser,
    FarserError,
    PyException,
    "Base class for every error raised by farser."
);
create_exception!(
    _farser,
    PatternError,
    FarserError,
    "A regular expression failed to compile."
);
create_exception!(
    _farser,
    FilterError,
    FarserError,
    "A filter expression was malformed."
);
create_exception!(
    _farser,
    ParseError,
    FarserError,
    "A record could not be parsed in a format that requires structure."
);
create_exception!(
    _farser,
    FileError,
    FarserError,
    "The input file could not be read, for a reason with no standard Python exception."
);

impl From<Error> for PyErr {
    fn from(err: Error) -> PyErr {
        let message = err.to_string();
        match err {
            // Prefer the built-in exception whenever one exists: callers should
            // be able to write `except FileNotFoundError` without knowing that
            // farser is involved.
            Error::File { ref source, .. } => match source.kind() {
                std::io::ErrorKind::NotFound => PyFileNotFoundError::new_err(message),
                std::io::ErrorKind::PermissionDenied => PyPermissionError::new_err(message),
                _ if is_directory_error(source) => PyIsADirectoryError::new_err(message),
                _ => FileError::new_err(message),
            },
            Error::Pattern { .. } => PatternError::new_err(message),
            Error::Predicate { .. } => FilterError::new_err(message),
            Error::Parse { .. } => ParseError::new_err(message),
            Error::TooLarge { .. } => FileError::new_err(message),
            Error::Config { .. } => FarserError::new_err(message),
        }
    }
}

/// `ErrorKind::IsADirectory` is not stable on our minimum Rust version, so the
/// platform error code is checked directly.
fn is_directory_error(err: &std::io::Error) -> bool {
    match err.raw_os_error() {
        // EISDIR on unix, ERROR_ACCESS_DENIED already covered above on Windows.
        Some(code) => cfg!(unix) && code == 21,
        None => false,
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add("FarserError", py.get_type::<FarserError>())?;
    m.add("PatternError", py.get_type::<PatternError>())?;
    m.add("FilterError", py.get_type::<FilterError>())?;
    m.add("ParseError", py.get_type::<ParseError>())?;
    m.add("FileError", py.get_type::<FileError>())?;
    Ok(())
}
