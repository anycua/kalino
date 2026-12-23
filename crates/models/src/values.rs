//! A reply's JSON read the way the Python core reads it, so both make the same of the same reply: `x or default`
//! (base's py says what is true), a token count, and a request body laid out as json.dumps lays it out (base's json
//! writes it).

use kalino_base::json;
use kalino_base::py::truthy;
use serde_json::{Map, Value};

/// json.dumps(v): one line, everything past ASCII as \u, as every request body goes out.
pub fn dumps(v: &Value) -> String {
    json::dumps(v, json::PLAIN)
}

/// `v.get(key) or ...`: the value at `key` when it is there and true.
pub fn or<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key).filter(|x| truthy(x))
}

/// `v.get(key) or ""` read as text: the string at `key`, or "" when there is none or it is no string.
pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A token count as `x or 0` reads it: a whole number, else 0.
pub fn count(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0),
        Some(Value::Bool(true)) => 1,
        _ => 0,
    }
}

/// The object at `key`, or an empty one: `v.get(key) or {}`.
pub fn object(v: &Value, key: &str) -> Map<String, Value> {
    or(v, key).and_then(Value::as_object).cloned().unwrap_or_default()
}

/// The list at `key`, or an empty one: `v.get(key) or []`.
pub fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    or(v, key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// An object with its keys in sorted order at every level, as sort_keys writes it.
pub fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|k| (k.clone(), sorted(&m[k]))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}
