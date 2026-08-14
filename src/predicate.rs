//! The filter DSL shared by the JSON Lines and CSV back-ends.
//!
//! A filter arrives as a mapping of `"field__op" -> value`, e.g.
//!
//! ```text
//! {"status": 404, "latency_ms__gt": 500, "level__in": ["ERROR", "WARN"]}
//! ```
//!
//! Every entry is compiled **once** into a [`Predicate`] before the scan
//! starts: field paths are pre-split, regexes are pre-compiled, numbers are
//! pre-parsed. Doing that work per record instead would dominate the runtime.

use regex::bytes::Regex as BytesRegex;
use serde_json::Value;

use crate::error::{Error, Result};

/// A comparison, already resolved from its `__suffix`.
#[derive(Debug)]
pub enum Op {
    Eq(Value),
    Ne(Value),
    Gt(f64),
    Gte(f64),
    Lt(f64),
    Lte(f64),
    In(Vec<Value>),
    Contains(String),
    Regex(Box<BytesRegex>),
    Exists(bool),
}

/// One compiled `field__op = value` clause.
#[derive(Debug)]
pub struct Predicate {
    /// Field path, pre-split on `.` so nested lookups cost no allocation.
    pub path: Vec<String>,
    pub op: Op,
}

/// All clauses of a filter. A record must satisfy every one (logical AND).
#[derive(Debug, Default)]
pub struct PredicateSet {
    pub predicates: Vec<Predicate>,
}

impl PredicateSet {
    /// Compiles `(key, value)` pairs into predicates.
    ///
    /// Keys are `field`, `field__op`, or `nested.field__op`. An unknown suffix
    /// is an error rather than being treated as part of the field name — a typo
    /// like `latency__grt` should fail loudly, not silently match nothing.
    pub fn compile(entries: Vec<(String, Value)>) -> Result<Self> {
        let mut predicates = Vec::with_capacity(entries.len());
        for (key, value) in entries {
            predicates.push(compile_one(&key, value)?);
        }
        Ok(Self { predicates })
    }

    pub fn is_empty(&self) -> bool {
        self.predicates.is_empty()
    }

    /// Whether `record` satisfies every clause.
    pub fn matches(&self, record: &Value) -> bool {
        self.predicates.iter().all(|p| {
            let found = lookup(record, &p.path);
            eval(&p.op, found)
        })
    }
}

const KNOWN_OPS: &[&str] = &[
    "eq", "ne", "gt", "gte", "lt", "lte", "in", "contains", "regex", "exists",
];

fn compile_one(key: &str, value: Value) -> Result<Predicate> {
    let (field, op_name) = match key.rsplit_once("__") {
        Some((field, suffix)) if KNOWN_OPS.contains(&suffix) => (field, suffix),
        // A suffix that is *nearly* an operator is almost certainly a typo, and
        // silently reinterpreting it as part of the field name would just make
        // the filter match nothing with no explanation. Anything further away
        // is taken at face value, so a genuine field called `meta__id` works.
        Some((_, suffix)) => {
            if let Some(did_you_mean) = nearest_op(suffix) {
                return Err(Error::predicate(format!(
                    "unknown operator {suffix:?} in {key:?}; did you mean {did_you_mean:?}? \
                     Known operators: {}",
                    KNOWN_OPS.join(", ")
                )));
            }
            (key, "eq")
        }
        None => (key, "eq"),
    };

    if field.is_empty() {
        return Err(Error::predicate(format!("empty field name in {key:?}")));
    }

    let op = match op_name {
        "eq" => Op::Eq(value),
        "ne" => Op::Ne(value),
        "gt" => Op::Gt(as_number(&value, key)?),
        "gte" => Op::Gte(as_number(&value, key)?),
        "lt" => Op::Lt(as_number(&value, key)?),
        "lte" => Op::Lte(as_number(&value, key)?),
        "in" => match value {
            Value::Array(items) => Op::In(items),
            other => {
                return Err(Error::predicate(format!(
                    "{key:?} expects a list, got {}",
                    type_name(&other)
                )))
            }
        },
        "contains" => Op::Contains(as_string(&value, key)?),
        "regex" => {
            let pattern = as_string(&value, key)?;
            let re = BytesRegex::new(&pattern)
                .map_err(|e| Error::pattern(pattern.clone(), e.to_string()))?;
            Op::Regex(Box::new(re))
        }
        "exists" => match value {
            Value::Bool(b) => Op::Exists(b),
            other => {
                return Err(Error::predicate(format!(
                    "{key:?} expects true or false, got {}",
                    type_name(&other)
                )))
            }
        },
        _ => unreachable!("operator list and match arms are in sync"),
    };

    Ok(Predicate {
        path: field.split('.').map(str::to_owned).collect(),
        op,
    })
}

/// The known operator within edit distance 1 of `suffix`, if any.
///
/// Only operators of three characters or more are considered, and only for
/// suffixes of the same length. Two-letter operators (`in`, `eq`, `gt`, …) sit
/// one edit away from far too many real field suffixes — `meta__id` must not be
/// read as a mistyped `__in` — so a near-miss on those is left alone.
fn nearest_op(suffix: &str) -> Option<&'static str> {
    if suffix.len() < 3 {
        return None;
    }
    KNOWN_OPS
        .iter()
        .copied()
        .filter(|op| op.len() >= 3)
        .find(|op| edit_distance_at_most_one(suffix, op))
}

/// True when `a` can be turned into `b` by at most one insertion, deletion, or
/// substitution. Cheaper and clearer than a full Levenshtein matrix for a
/// threshold of one.
fn edit_distance_at_most_one(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    if long.len() - short.len() > 1 {
        return false;
    }

    let mut i = 0;
    let mut j = 0;
    let mut edited = false;
    while i < long.len() && j < short.len() {
        if long[i] == short[j] {
            i += 1;
            j += 1;
            continue;
        }
        if edited {
            return false;
        }
        edited = true;
        if long.len() == short.len() {
            i += 1;
            j += 1; // substitution
        } else {
            i += 1; // deletion from the longer string
        }
    }
    true
}

fn as_number(value: &Value, key: &str) -> Result<f64> {
    value.as_f64().ok_or_else(|| {
        Error::predicate(format!(
            "{key:?} expects a number, got {}",
            type_name(value)
        ))
    })
}

fn as_string(value: &Value, key: &str) -> Result<String> {
    match value {
        Value::String(s) => Ok(s.clone()),
        other => Err(Error::predicate(format!(
            "{key:?} expects a string, got {}",
            type_name(other)
        ))),
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "list",
        Value::Object(_) => "object",
    }
}

/// Walks a dotted path. Numeric segments index into arrays, so
/// `tags.0` reaches the first element of a list.
fn lookup<'a>(record: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut current = record;
    for segment in path {
        current = match current {
            Value::Object(map) => map.get(segment)?,
            Value::Array(items) => {
                let idx: usize = segment.parse().ok()?;
                items.get(idx)?
            }
            _ => return None,
        };
    }
    Some(current)
}

fn eval(op: &Op, found: Option<&Value>) -> bool {
    // `exists` is the only operator with an opinion about absence.
    if let Op::Exists(want) = op {
        return found.is_some() == *want;
    }
    let Some(value) = found else {
        // A missing field satisfies nothing — including `ne`. Treating absence
        // as "not equal" would make `{"level__ne": "DEBUG"}` match records that
        // have no level at all, which is never what the caller means.
        return false;
    };

    match op {
        Op::Eq(expected) => loose_eq(value, expected),
        Op::Ne(expected) => !loose_eq(value, expected),
        Op::Gt(n) => numeric(value).is_some_and(|v| v > *n),
        Op::Gte(n) => numeric(value).is_some_and(|v| v >= *n),
        Op::Lt(n) => numeric(value).is_some_and(|v| v < *n),
        Op::Lte(n) => numeric(value).is_some_and(|v| v <= *n),
        Op::In(items) => items.iter().any(|i| loose_eq(value, i)),
        Op::Contains(needle) => match value {
            Value::String(s) => s.contains(needle.as_str()),
            Value::Array(items) => items
                .iter()
                .any(|i| matches!(i, Value::String(s) if s == needle)),
            other => other.to_string().contains(needle.as_str()),
        },
        Op::Regex(re) => match value {
            Value::String(s) => re.is_match(s.as_bytes()),
            other => re.is_match(other.to_string().as_bytes()),
        },
        Op::Exists(_) => unreachable!("handled above"),
    }
}

/// Equality that bridges the string/number divide.
///
/// CSV has no types — every field arrives as a string — so `{"status": 404}`
/// has to match the CSV cell `"404"`. Being lenient here is what lets one
/// filter DSL serve both back-ends.
fn loose_eq(value: &Value, expected: &Value) -> bool {
    if value == expected {
        return true;
    }
    // Coercion applies only across the string boundary. Two values that are both
    // numbers, or both strings, were already settled by the equality above;
    // widening further would make `0` equal `false` and `""` equal `null`.
    match (value, expected) {
        (Value::String(s), Value::Number(n)) | (Value::Number(n), Value::String(s)) => {
            match (s.trim().parse::<f64>(), n.as_f64()) {
                (Ok(from_text), Some(from_number)) => from_text == from_number,
                _ => false,
            }
        }
        (Value::String(s), Value::Bool(b)) | (Value::Bool(b), Value::String(s)) => {
            match s.trim().to_ascii_lowercase().as_str() {
                "true" => *b,
                "false" => !*b,
                _ => false,
            }
        }
        _ => false,
    }
}

fn numeric(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        // Again for CSV's benefit: "500" must compare as 500.
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set(entries: Vec<(&str, Value)>) -> PredicateSet {
        PredicateSet::compile(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
        .unwrap()
    }

    #[test]
    fn bare_field_means_equality() {
        let p = set(vec![("status", json!(404))]);
        assert!(p.matches(&json!({"status": 404})));
        assert!(!p.matches(&json!({"status": 200})));
    }

    #[test]
    fn all_clauses_must_hold() {
        let p = set(vec![("status", json!(500)), ("level", json!("ERROR"))]);
        assert!(p.matches(&json!({"status": 500, "level": "ERROR"})));
        assert!(!p.matches(&json!({"status": 500, "level": "WARN"})));
    }

    #[test]
    fn numeric_comparisons() {
        let p = set(vec![("latency__gt", json!(500))]);
        assert!(p.matches(&json!({"latency": 501})));
        assert!(!p.matches(&json!({"latency": 500})));

        let p = set(vec![("latency__lte", json!(500))]);
        assert!(p.matches(&json!({"latency": 500})));
        assert!(!p.matches(&json!({"latency": 500.1})));
    }

    #[test]
    fn membership_and_substring() {
        let p = set(vec![("level__in", json!(["ERROR", "WARN"]))]);
        assert!(p.matches(&json!({"level": "WARN"})));
        assert!(!p.matches(&json!({"level": "INFO"})));

        let p = set(vec![("msg__contains", json!("timeout"))]);
        assert!(p.matches(&json!({"msg": "upstream timeout after 30s"})));
        assert!(!p.matches(&json!({"msg": "ok"})));
    }

    #[test]
    fn regex_on_a_field() {
        let p = set(vec![("path__regex", json!(r"^/api/v\d+"))]);
        assert!(p.matches(&json!({"path": "/api/v2/users"})));
        assert!(!p.matches(&json!({"path": "/static/logo.png"})));
    }

    #[test]
    fn dotted_paths_reach_into_nested_objects_and_arrays() {
        let p = set(vec![("user.id", json!(7))]);
        assert!(p.matches(&json!({"user": {"id": 7}})));

        let p = set(vec![("tags.0", json!("prod"))]);
        assert!(p.matches(&json!({"tags": ["prod", "eu"]})));
    }

    #[test]
    fn missing_fields_never_match_including_ne() {
        let p = set(vec![("level__ne", json!("DEBUG"))]);
        assert!(p.matches(&json!({"level": "INFO"})));
        // The record has no level at all: it is not evidence of "not DEBUG".
        assert!(!p.matches(&json!({"msg": "hello"})));
    }

    #[test]
    fn exists_checks_presence() {
        let p = set(vec![("trace_id__exists", json!(true))]);
        assert!(p.matches(&json!({"trace_id": "abc"})));
        assert!(!p.matches(&json!({"msg": "x"})));

        let p = set(vec![("trace_id__exists", json!(false))]);
        assert!(p.matches(&json!({"msg": "x"})));
    }

    #[test]
    fn strings_and_numbers_compare_across_the_divide() {
        // CSV yields strings for everything; the filter still has to work.
        let p = set(vec![("status", json!(404))]);
        assert!(p.matches(&json!({"status": "404"})));
        assert!(!p.matches(&json!({"status": "200"})));
        assert!(!p.matches(&json!({"status": "not a number"})));

        let p = set(vec![("latency__gt", json!(100))]);
        assert!(p.matches(&json!({"latency": "250"})));
        assert!(!p.matches(&json!({"latency": "50"})));

        let p = set(vec![("active", json!(true))]);
        assert!(p.matches(&json!({"active": "true"})));
        assert!(!p.matches(&json!({"active": "false"})));
    }

    #[test]
    fn coercion_does_not_leak_across_unrelated_types() {
        // A number and a bool are never equal, however truthy they look.
        let p = set(vec![("flag", json!(true))]);
        assert!(!p.matches(&json!({"flag": 1})));

        let p = set(vec![("count", json!(0))]);
        assert!(!p.matches(&json!({"count": false})));

        let p = set(vec![("name", json!(null))]);
        assert!(!p.matches(&json!({"name": ""})));
    }

    #[test]
    fn a_typo_close_to_an_operator_is_rejected_with_a_suggestion() {
        for typo in ["latency__gte_", "x__contain", "x__regexp", "x__exist"] {
            let err = PredicateSet::compile(vec![(typo.to_string(), json!(1))]).unwrap_err();
            let msg = err.to_string();
            assert!(matches!(err, Error::Predicate { .. }), "{typo}");
            assert!(msg.contains("did you mean"), "{typo}: {msg}");
        }
    }

    #[test]
    fn edit_distance_helper_is_correct() {
        assert!(edit_distance_at_most_one("gt", "gt"));
        assert!(edit_distance_at_most_one("grt", "gt")); // insertion
        assert!(edit_distance_at_most_one("g", "gt")); // deletion
        assert!(edit_distance_at_most_one("lt", "gt")); // substitution
        assert!(!edit_distance_at_most_one("id", "contains"));
        assert!(!edit_distance_at_most_one("abc", "gt"));
    }

    #[test]
    fn operator_value_types_are_validated() {
        assert!(PredicateSet::compile(vec![("x__gt".into(), json!("abc"))]).is_err());
        assert!(PredicateSet::compile(vec![("x__in".into(), json!("abc"))]).is_err());
        assert!(PredicateSet::compile(vec![("x__exists".into(), json!(1))]).is_err());
        assert!(PredicateSet::compile(vec![("x__regex".into(), json!("(bad"))]).is_err());
    }

    #[test]
    fn field_names_containing_double_underscore_still_work() {
        // None of these suffixes is a known operator, so the whole key is the
        // field name. Short suffixes in particular must never be second-guessed.
        for field in ["meta__id", "event__ts", "src__ip", "value__min"] {
            let p = set(vec![(field, json!(3))]);
            assert!(
                p.matches(&json!({ field: 3 })),
                "{field} was not treated as a plain field name"
            );
        }
    }

    #[test]
    fn nearest_op_ignores_short_operators() {
        assert_eq!(nearest_op("id"), None);
        assert_eq!(nearest_op("min"), None);
        assert_eq!(nearest_op("gt"), None);
        assert_eq!(nearest_op("exist"), Some("exists"));
    }
}
