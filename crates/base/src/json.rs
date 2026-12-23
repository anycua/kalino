//! JSON written byte for byte as Python's json module writes it, so the files and messages Python's Kalino writes
//! come out of the Rust core the same: a message on the wire as json.dumps(m, ensure_ascii=False), a settings file as
//! json.dump(d, f, indent=1), a request body or a secret as json.dumps(d). serde_json keeps an object's keys in their order (preserve_order) and a number as the
//! int or the float it was read as; this writes them as Python does: ", " and ": " between items on one line, "," and
//! ": " when indented, a float as its repr() (1.0, 1e-05, 1e+16), and, for a file, every character past ASCII as \u.

use serde_json::{Number, Value};

/// How a value is laid out: `indent` spaces a level (None: on one line), and whether all but ASCII is escaped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub indent: Option<usize>,
    pub ascii: bool,
}

/// json.dumps(v, ensure_ascii=False): a message on the wire.
pub const WIRE: Style = Style { indent: None, ascii: false };
/// json.dump(v, f, indent=1): a settings or sign-in file.
pub const FILE: Style = Style { indent: Some(1), ascii: true };
/// json.dumps(v) as it is, with its defaults: one line, ", " and ": " between items, everything past ASCII as \u. A
/// request body as it goes out.
pub const PLAIN: Style = Style { indent: None, ascii: true };

/// `v` in that style.
pub fn dumps(v: &Value, style: Style) -> String {
    let mut out = String::new();
    write(&mut out, v, style, 0);
    out
}

fn write(out: &mut String, v: &Value, style: Style, level: usize) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&number(n)),
        Value::String(s) => string(out, s, style.ascii),
        Value::Array(items) if items.is_empty() => out.push_str("[]"),
        Value::Object(m) if m.is_empty() => out.push_str("{}"),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                between(out, style, level + 1, i == 0);
                write(out, item, style, level + 1);
            }
            close(out, style, level, ']');
        }
        Value::Object(m) => {
            out.push('{');
            for (i, (k, item)) in m.iter().enumerate() {
                between(out, style, level + 1, i == 0);
                string(out, k, style.ascii);
                out.push_str(": ");
                write(out, item, style, level + 1);
            }
            close(out, style, level, '}');
        }
    }
}

/// JSON put together from parts borrowed where they lie, written as dumps writes the Value it stands for, none of its
/// parts copied into one: a request's body from a conversation's items, their pictures among them.
#[derive(Debug)]
pub enum Lent<'a> {
    Value(&'a Value),
    Str(&'a str),
    /// a list lent whole, as a request's messages are to each try at it
    Items(&'a [Lent<'a>]),
    Array(Vec<Lent<'a>>),
    Object(Vec<(&'a str, Lent<'a>)>),
}

/// `v` in that style: what dumps writes of the Value it stands for.
pub fn dumps_lent(v: &Lent, style: Style) -> String {
    let mut out = String::new();
    write_lent(&mut out, v, style, 0);
    out
}

fn write_lent(out: &mut String, v: &Lent, style: Style, level: usize) {
    let items: &[Lent] = match v {
        Lent::Value(v) => return write(out, v, style, level),
        Lent::Str(s) => return string(out, s, style.ascii),
        Lent::Items(items) => items,
        Lent::Array(items) => items,
        Lent::Object(m) if m.is_empty() => return out.push_str("{}"),
        Lent::Object(m) => {
            out.push('{');
            for (i, (k, item)) in m.iter().enumerate() {
                between(out, style, level + 1, i == 0);
                string(out, k, style.ascii);
                out.push_str(": ");
                write_lent(out, item, style, level + 1);
            }
            return close(out, style, level, '}');
        }
    };
    if items.is_empty() {
        return out.push_str("[]");
    }
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        between(out, style, level + 1, i == 0);
        write_lent(out, item, style, level + 1);
    }
    close(out, style, level, ']');
}

/// What goes before an item: ", " on one line; "," (none before the first), a new line and the indent otherwise.
fn between(out: &mut String, style: Style, level: usize, first: bool) {
    match style.indent {
        None if !first => out.push_str(", "),
        None => {}
        Some(n) => {
            if !first {
                out.push(',');
            }
            out.push('\n');
            out.push_str(&" ".repeat(n * level));
        }
    }
}

fn close(out: &mut String, style: Style, level: usize, bracket: char) {
    if let Some(n) = style.indent {
        out.push('\n');
        out.push_str(&" ".repeat(n * level));
    }
    out.push(bracket);
}

/// A number as Python writes it: an int as its digits, a float as its repr().
pub fn number(n: &Number) -> String {
    match n.as_f64() {
        Some(x) if n.is_f64() => float(x),
        _ => n.to_string(),
    }
}

/// A float as Python's repr() writes it (and json, but for NaN and the infinities): the fewest digits that read back
/// as the same float, in exponent form from 1e+16 up and below 1e-04, else with at least one digit after the point.
pub fn float(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    let sign = if x.is_sign_negative() { "-" } else { "" };
    let sci = format!("{:e}", x.abs());                     // the shortest digits that read back, d.ddde<exp>
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let exp: i32 = exp.parse().unwrap_or(0);
    let point = exp + 1;                                     // where the point falls after the first digit
    if !(-4 < point && point <= 16) {
        let (first, rest) = digits.split_at(1);
        let rest = if rest.is_empty() { String::new() } else { format!(".{rest}") };
        return format!("{sign}{first}{rest}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs());
    }
    let n = digits.len() as i32;
    let body = if point <= 0 {
        format!("0.{}{digits}", "0".repeat(-point as usize))
    } else if point >= n {
        format!("{digits}{}.0", "0".repeat((point - n) as usize))
    } else {
        let (whole, part) = digits.split_at(point as usize);
        format!("{whole}.{part}")
    };
    format!("{sign}{body}")
}

/// A string in quotes, escaped as Python's json escapes it: the quote, the backslash and the control characters
/// always (\n and its kind by name, the rest as \u00XX), and with `ascii` every character past ~ as \u, in two halves
/// past the first plane.
pub fn string(out: &mut String, s: &str, ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (ascii && !(' '..='~').contains(&c)) => {
                let mut halves = [0u16; 2];
                for h in c.encode_utf16(&mut halves) {
                    out.push_str(&format!("\\u{:04x}", h));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
