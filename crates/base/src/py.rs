//! Python's own ways with a JSON value, for code ported from the Python core that must say and decide exactly what it
//! did: str() and repr() (a line written with an f-string, "unknown action 'x'"), int(), truth (`x or default`) and
//! equality (1 == 1.0 == True).

use crate::json;
use serde_json::{Number, Value};

/// repr() of a string: in single quotes unless it holds one and no double, its quote, backslash and control
/// characters escaped, and the characters Python does not print (spaces other than " ", format characters, private
/// use) as \x, \u or \U. Python also escapes code points that its Unicode tables leave unassigned; these are printed.
pub fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if (c as u32) < 0x7f || printable(c) => out.push(c),
            c if (c as u32) <= 0xff => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if (c as u32) <= 0xffff => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out.push(quote);
    out
}

/// Characters past ASCII that Python's repr() writes as they are: all but the controls, the spaces and separators
/// other than " " (Zs, Zl, Zp), the format characters (Cf), private use (Co) and the noncharacters.
fn printable(c: char) -> bool {
    const NOT: &[(u32, u32)] = &[(0x80, 0xa0), (0xad, 0xad), (0x600, 0x605), (0x61c, 0x61c), (0x6dd, 0x6dd),
        (0x70f, 0x70f), (0x890, 0x891), (0x8e2, 0x8e2), (0x1680, 0x1680), (0x180e, 0x180e), (0x2000, 0x200f),
        (0x2028, 0x202f), (0x205f, 0x2064), (0x2066, 0x206f), (0x3000, 0x3000), (0xe000, 0xf8ff), (0xfdd0, 0xfdef),
        (0xfeff, 0xfeff), (0xfff9, 0xfffb), (0x110bd, 0x110bd), (0x110cd, 0x110cd), (0x13430, 0x1343f),
        (0x1bca0, 0x1bca3), (0x1d173, 0x1d17a), (0xe0001, 0xe0001), (0xe0020, 0xe007f), (0xf0000, 0x10ffff)];
    let n = c as u32;
    n & 0xfffe != 0xfffe && !NOT.iter().any(|(a, b)| (*a..=*b).contains(&n))
}

/// repr() of a value as Python reads it from JSON: None, True, 1, 1.0, 'text', [...], {'key': ...}.
pub fn repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => (if *b { "True" } else { "False" }).into(),
        Value::Number(n) => json::number(n),
        Value::String(s) => repr_str(s),
        Value::Array(items) => format!("[{}]", items.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => {
            format!("{{{}}}", m.iter().map(|(k, v)| format!("{}: {}", repr_str(k), repr(v))).collect::<Vec<_>>().join(", "))
        }
    }
}

/// repr() of a list of strings: ['x', 'y'].
pub fn repr_list<S: AsRef<str>>(items: &[S]) -> String {
    format!("[{}]", items.iter().map(|s| repr_str(s.as_ref())).collect::<Vec<_>>().join(", "))
}

/// str() of a value: a string as it is, anything else as repr() writes it.
pub fn str_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => repr(other),
    }
}

/// str.format with names: each {name} given filled in, in one pass, {{ and }} written as one brace; a name not given
/// is left as it is.
pub fn format(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let doubled = tail.starts_with("{{") || tail.starts_with("}}");
        let named = tail.strip_prefix('{').and_then(|t| t.split_once('}'))
            .and_then(|(name, after)| values.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v, after)));
        rest = match (doubled, named) {
            (true, _) => {
                out.push_str(&tail[..1]);
                &tail[2..]
            }
            (false, Some((v, after))) => {
                out.push_str(v);
                after
            }
            (false, None) => {
                out.push_str(&tail[..1]);
                &tail[1..]
            }
        };
    }
    out.push_str(rest);
    out
}

/// Python's str.casefold(): lower case, and beyond it the folds Python makes for comparing without case: sharp s to
/// "ss", the final sigma and the Greek letter forms to their letters, the long s to s, the Latin ligatures taken apart,
/// Cherokee to its capitals. (A few rare letters with marks that Python folds apart into two are left whole.)
pub fn casefold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let n = c as u32;
        let one = |out: &mut String, n: u32| out.push(char::from_u32(n).unwrap_or(c));
        match n {
            0xdf | 0x1e9e => out.push_str("ss"),
            0x149 => out.push_str("\u{2bc}n"),
            0xfb00 => out.push_str("ff"),
            0xfb01 => out.push_str("fi"),
            0xfb02 => out.push_str("fl"),
            0xfb03 => out.push_str("ffi"),
            0xfb04 => out.push_str("ffl"),
            0xfb05 | 0xfb06 => out.push_str("st"),
            0x17f => out.push('s'),
            0x3c2 => one(&mut out, 0x3c3),
            0x3d0 => one(&mut out, 0x3b2),
            0x3d1 => one(&mut out, 0x3b8),
            0x3d5 => one(&mut out, 0x3c6),
            0x3d6 => one(&mut out, 0x3c0),
            0x3f0 => one(&mut out, 0x3ba),
            0x3f1 => one(&mut out, 0x3c1),
            0x3f5 => one(&mut out, 0x3b5),
            0x1e9b => one(&mut out, 0x1e61),
            0x1fbe => one(&mut out, 0x3b9),
            0x13a0..=0x13f5 => out.push(c),
            0x13f8..=0x13fd => one(&mut out, n - 8),
            0xab70..=0xabbf => one(&mut out, n - 0xab70 + 0x13a0),
            _ => out.extend(c.to_lowercase()),
        }
    }
    out
}

/// Python's truth of a value: false for None, False, 0, "", [] and {}.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map_or(true, |x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

/// int() of a value: an int, a float cut toward zero, a bool, or a string of digits (with a sign, underscores between
/// digits, and space around); anything else is an error, as Python raises.
pub fn int_of(v: &Value) -> Result<i64, String> {
    let wrong = || format!("int() of {}", repr(v));
    match v {
        Value::Bool(b) => Ok(*b as i64),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => Ok(i),
            (None, Some(x)) if x.is_finite() && x.trunc().abs() < 9.2e18 => Ok(x.trunc() as i64),
            _ => Err(wrong()),
        },
        Value::String(s) => {
            let t = s.trim();
            let (sign, digits) = match t.strip_prefix('-') {
                Some(rest) => (-1, rest),
                None => (1, t.strip_prefix('+').unwrap_or(t)),
            };
            let ok = !digits.is_empty() && !digits.starts_with('_') && !digits.ends_with('_') && !digits.contains("__")
                && digits.chars().all(|c| c.is_ascii_digit() || c == '_');
            match digits.replace('_', "").parse::<i64>() {
                Ok(n) if ok => Ok(sign * n),
                _ => Err(wrong()),
            }
        }
        _ => Err(wrong()),
    }
}

/// A number or a bool as a number, for comparing.
fn numeric(v: &Value) -> Option<Number> {
    match v {
        Value::Bool(b) => Some(Number::from(*b as i64)),
        Value::Number(n) => Some(n.clone()),
        _ => None,
    }
}

/// Python's ==: numbers by value whatever their kind (1 == 1.0 == True), objects whatever their keys' order.
pub fn same(a: &Value, b: &Value) -> bool {
    if let (Some(x), Some(y)) = (numeric(a), numeric(b)) {
        return match (x.as_i64(), y.as_i64(), x.as_f64(), y.as_f64()) {
            (Some(i), Some(j), _, _) => i == j,
            (Some(i), None, _, Some(f)) | (None, Some(i), Some(f), _) => {
                f.fract() == 0.0 && f.abs() < 9.3e18 && f as i64 == i
            }
            (_, _, Some(f), Some(g)) => f == g,
            _ => x == y,
        };
    }
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).map_or(false, |w| same(v, w)))
        }
        _ => a == b,
    }
}
