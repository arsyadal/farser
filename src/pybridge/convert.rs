//! Conversions between `serde_json::Value` and Python objects.
//!
//! Filters cross into Rust as a JSON string (the Python layer serialises the
//! mapping), but results cross back as real Python objects: a scan can return
//! millions of records, and round-tripping those through `json.loads` would
//! cost more than the scan itself.

use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PyString};
use serde_json::{Map, Value};

use crate::error::Error;

/// Parses the JSON object a filter arrived as into `(key, value)` pairs.
pub fn parse_filter(json: &str) -> Result<Vec<(String, Value)>, Error> {
    if json.trim().is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(json)
        .map_err(|e| Error::predicate(format!("filter is not valid JSON: {e}")))?;
    match value {
        Value::Object(map) => Ok(map.into_iter().collect()),
        other => Err(Error::predicate(format!(
            "filter must be a mapping, got {other}"
        ))),
    }
}

/// Converts a JSON value into the equivalent Python object.
pub fn value_to_py<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Value::Null => py.None().into_bound(py),
        Value::Bool(b) => PyBool::new(py, *b).to_owned().into_any(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.into_pyobject(py)?.into_any()
            } else if let Some(u) = n.as_u64() {
                u.into_pyobject(py)?.into_any()
            } else {
                // JSON numbers that fit neither integer type are floats by
                // definition; `as_f64` cannot fail here.
                n.as_f64().unwrap_or(f64::NAN).into_pyobject(py)?.into_any()
            }
        }
        Value::String(s) => PyString::new(py, s).into_any(),
        Value::Array(items) => {
            let list = PyList::empty(py);
            for item in items {
                list.append(value_to_py(py, item)?)?;
            }
            list.into_any()
        }
        Value::Object(map) => object_to_py(py, map)?.into_any(),
    })
}

/// Converts a JSON object into a Python `dict`.
pub fn object_to_py<'py>(
    py: Python<'py>,
    map: &Map<String, Value>,
) -> PyResult<Bound<'py, PyDict>> {
    let dict = PyDict::new(py);
    for (key, value) in map {
        dict.set_item(key, value_to_py(py, value)?)?;
    }
    Ok(dict)
}
