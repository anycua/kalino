//! What a priced API costs, and a ledger that stops paid calls at the sum approved for them.
//!
//! A call is priced from the usage its reply reports, at the model's prices below. The ledger keeps the sum spent in a
//! file that every process naming it shares (a run of many tasks is many processes, Python's and this core's alike:
//! the file is the same to the byte), and refuses a call once the sum reaches the cap. The cap is 0 unless one is
//! given: a paid call needs a sum approved for it. A model with no prices here cannot be counted, so it is refused
//! too, and so is every call while the file cannot be read or written.
//!
//! What a call may cost is set aside in the file before it is made, and corrected once it is over (counted). So calls
//! under way at once, in one process or several, cannot pass the cap together, and one whose end is never heard (the
//! process killed, the reply cut off) has been counted.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use kalino_base::lang::tr;
use kalino_base::{json, locks, places};
use serde_json::{Map, Number, Value};

/// US dollars per million tokens.
#[derive(Clone, Debug, PartialEq)]
pub struct Prices {
    pub input: f64,
    pub output: f64,
    pub cache_write: f64,                   // writes to the 5-minute prompt cache
    pub cache_read: f64,
    pub over: i64,                          // a request whose prompt is over this many tokens pays `long` (0: never)
    pub long: Option<Box<Prices>>,
}

const fn flat(input: f64, output: f64, cache_write: f64, cache_read: f64) -> (f64, f64, f64, f64) {
    (input, output, cache_write, cache_read)
}

impl Prices {
    pub fn new(input: f64, output: f64, cache_write: f64, cache_read: f64) -> Prices {
        Prices { input, output, cache_write, cache_read, over: 0, long: None }
    }
}

/// The built-in prices, in the table's order: (model, its prices, past how many prompt tokens the long ones count,
/// the long ones).
type Row = (&'static str, (f64, f64, f64, f64), i64, Option<(f64, f64, f64, f64)>);

// platform.claude.com/docs/en/about-claude/pricing, read 2026-12-17. A Claude Haiku 5.5 request's prompt counts all
// its input tokens, cache reads and writes included; one over 100,000 pays the higher prices throughout. The same
// page, read 2026-12-19: one price across the whole 1M context for the others. api-docs.deepseek.com/quick_start/
// pricing, read 2026-12-19: the peak-hour prices (off-peak is half). aistudio.google.com/docs/pricing, read
// 2026-12-19, paid tier: Gemini 3.8 and 3.6 Flash at the list prices that take over from the half-price introductory
// ones on 2027-01-01, counted high rather than low. developers.openai.com/api/docs/pricing, read 2026-12-19, standard
// tier: cached input is the cache read; writing costs nothing extra.
const ROWS: &[Row] = &[
    ("claude-haiku-5-5", flat(0.10, 0.50, 0.125, 0.01), 100_000, Some(flat(0.50, 2.50, 0.625, 0.05))),
    ("claude-sonnet-5-5", flat(2.00, 10.00, 2.50, 0.10), 0, None),
    ("claude-opus-5-5", flat(4.00, 20.00, 5.00, 0.20), 0, None),
    ("claude-fable-5-2", flat(8.00, 40.00, 10.00, 0.20), 0, None),
    ("deepseek-flash", flat(0.30, 1.20, 0.0, 0.006), 0, None),
    ("gemini-3.8-flash", flat(1.50, 7.50, 0.0, 0.15), 0, None),
    ("gemini-3.6-flash", flat(1.50, 7.50, 0.0, 0.15), 0, None),
    ("gemini-3-flash-preview", flat(0.50, 3.00, 0.0, 0.05), 0, None),
    ("gemini-3.5-flash-lite", flat(0.30, 2.50, 0.0, 0.03), 0, None),
    ("gemini-3.1-flash-lite", flat(0.25, 1.50, 0.0, 0.025), 0, None),
    ("gpt-5.6-luna", flat(0.20, 1.20, 0.0, 0.02), 0, None),
    ("gpt-5.6-terra", flat(2.00, 12.00, 0.0, 0.20), 0, None),
    ("gpt-5.6-sol", flat(5.00, 30.00, 0.0, 0.50), 0, None),
    ("gpt-5.5", flat(5.00, 30.00, 0.0, 0.50), 0, None),
    ("gpt-5.4", flat(2.50, 15.00, 0.0, 0.25), 0, None),
    ("gpt-5.4-mini", flat(0.75, 4.50, 0.0, 0.075), 0, None),
    ("gpt-5.4-nano", flat(0.20, 1.25, 0.0, 0.02), 0, None),
];

/// The built-in prices, in the table's order.
pub fn built_in() -> Vec<(String, Prices)> {
    let of = |(i, o, w, r): (f64, f64, f64, f64)| Prices::new(i, o, w, r);
    ROWS.iter().map(|(m, p, over, long)| {
        (m.to_string(), Prices { over: *over, long: long.map(|l| Box::new(of(l))), ..of(*p) })
    }).collect()
}

/// The prices the user wrote in places' prices file ({model: {"input": 1.25, "output": 10.0, "cache_read": 0.125,
/// "cache_write": 1.25}}, US dollars per million tokens), and a line for each thing wrong in it. The file is read each
/// time (it is tiny), so a price added while Kalino runs counts from the next request. `input` and `output` are
/// needed; a cache price left out counts at the input price (high rather than low). An entry that is wrong is left
/// out, so that model stays unpriced.
pub fn user_prices() -> (Vec<(String, Prices)>, Vec<String>) {
    let path = places::prices_file();
    let file = path.display().to_string();
    let text = match fs::read(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (vec![], vec![]),
        Err(e) => return (vec![], vec![tr("Cannot read {file}: {error}", &[("file", &file), ("error", &e.to_string())])]),
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(e) => return (vec![], vec![tr("Cannot read {file}: {error}", &[("file", &file), ("error", &e.to_string())])]),
        },
    };
    let data: Value = match serde_json::from_str(&python_numbers(&text)) {
        Ok(d) => d,
        Err(e) => return (vec![], vec![tr("{file} is not JSON: {error}", &[("file", &file), ("error", &e.to_string())])]),
    };
    let Value::Object(data) = data else {
        return (vec![], vec![tr("{file} should hold an object of model names with their prices", &[("file", &file)])]);
    };
    let (mut found, mut problems) = (Vec::new(), Vec::new());
    for (model, entry) in &data {
        match prices_from(entry) {
            Ok(p) => found.push((model.clone(), p)),
            Err(why) => problems.push(tr("{file}: the prices of {model}: {why}", &[("file", &file), ("model", model), ("why", &why)])),
        }
    }
    (found, problems)
}

/// What starts a string that stands for one of the numbers below.
const NUMBER: char = '\u{0}';

/// JSON text with the numbers Python's json reads and serde_json does not (NaN, Infinity, -Infinity, and numbers past
/// the largest float, which Python reads as an infinity or as an integer of any length) written as strings that say
/// so, for serde_json to read: a price written so is that entry's mistake, not the file's. And -0, an integer in
/// Python, so 0 where serde_json reads the float -0.0.
fn python_numbers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut inside, mut escaped) = (false, false);
    let mut i = 0;
    while let Some(c) = text[i..].chars().next() {
        if inside {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                inside = false;
            }
            i += c.len_utf8();
            continue;
        }
        if let Some(word) = ["-Infinity", "Infinity", "NaN"].into_iter().find(|w| text[i..].starts_with(w)) {
            out.push_str(&format!("\"\\u0000{word}\""));
            i += word.len();
            continue;
        }
        if c == '-' || c.is_ascii_digit() {
            let n = text[i..].find(|c: char| !(c.is_ascii_digit() || "+-.eE".contains(c))).unwrap_or(text.len() - i);
            let number = &text[i..i + n];
            if json_number(number) && number.parse::<f64>().is_ok_and(f64::is_infinite) {
                out.push_str(&format!("\"\\u0000{number}\""));
            } else {
                out.push_str(if number == "-0" { "0" } else { number });
            }
            i += n;
            continue;
        }
        inside = c == '"';
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Whether `t` is a number as JSON writes one: -?(0|[1-9][0-9]*)(.[0-9]+)?([eE][+-]?[0-9]+)?
fn json_number(t: &str) -> bool {
    let b = t.strip_prefix('-').unwrap_or(t).as_bytes();
    let digits = |from: usize| b.get(from..).map_or(0, |r| r.iter().take_while(|c| c.is_ascii_digit()).count());
    let mut i = digits(0);
    if i == 0 || (b[0] == b'0' && i > 1) {
        return false;
    }
    if b.get(i) == Some(&b'.') {
        match digits(i + 1) {
            0 => return false,
            n => i += 1 + n,
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1 + usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        match digits(i) {
            0 => return false,
            n => i += n,
        }
    }
    i == b.len()
}

/// Prices as the user writes them, in the price file or for an API of their own in the settings file: {"input":
/// 1.25, "output": 10.0, "cache_read": 0.125, "cache_write": 1.5}, US dollars per million tokens. `input` and
/// `output` are needed; a cache price left out counts at the input price (high rather than low). What is wrong, in
/// words, for anything else.
pub fn prices_from(entry: &Value) -> Result<Prices, String> {
    let Value::Object(entry) = entry else { return Err(tr("it should be an object with input and output", &[])) };
    let mut got = [None; 4];
    for (i, key) in ["input", "output", "cache_read", "cache_write"].into_iter().enumerate() {
        if i >= 2 && !entry.contains_key(key) {
            continue;
        }
        let value = match entry.get(key) {
            Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
            Some(Value::String(s)) if s.starts_with(NUMBER) => f64::NAN,       // NaN or an infinity: no price either
            _ => return Err(tr("{key} is missing or not a number", &[("key", key)])),
        };
        if !value.is_finite() || value < 0.0 {
            return Err(tr("{key} should be a number of 0 or more", &[("key", key)]));
        }
        got[i] = Some(value);
    }
    let input = got[0].unwrap_or(0.0);
    Ok(Prices::new(input, got[1].unwrap_or(0.0), got[3].unwrap_or(input), got[2].unwrap_or(input)))
}

/// Every model with prices: the built-in ones, added to and overridden by the user's file.
pub fn price_table() -> Vec<(String, Prices)> {
    let mut table = built_in();
    for (model, p) in user_prices().0 {
        match table.iter_mut().find(|(m, _)| *m == model) {
            Some(row) => row.1 = p,
            None => table.push((model, p)),
        }
    }
    table
}

fn prices_of(model: &str) -> Option<Prices> {
    price_table().into_iter().find(|(m, _)| m == model).map(|(_, p)| p)
}

pub fn priced(model: &str) -> bool {
    prices_of(model).is_some()
}

/// US dollars for one request, from the usage its reply reports, at `prices` (the model's in price_table when not
/// given; a model with none there costs nothing here, for the ledger refuses its calls before any is made).
pub fn cost(model: &str, input_tokens: i64, output_tokens: i64, cache_write: i64, cache_read: i64,
            prices: Option<&Prices>) -> f64 {
    let Some(mut p) = prices.cloned().or_else(|| prices_of(model)) else { return 0.0 };
    if p.over != 0 && input_tokens + cache_write + cache_read > p.over {
        if let Some(long) = p.long.take() {
            p = *long;
        }
    }
    (input_tokens as f64 * p.input + output_tokens as f64 * p.output + cache_write as f64 * p.cache_write
        + cache_read as f64 * p.cache_read) / 1e6
}

/// The models with prices here from the same maker as `model` (the part of its name before the first dash).
pub fn priced_like(model: &str) -> Vec<String> {
    let maker = model.split('-').next().unwrap_or("");
    price_table().into_iter().map(|(m, _)| m).filter(|m| m.split('-').next() == Some(maker)).collect()
}

/// A spending cap as the user wrote it ("5", "$2.50"): US dollars, a finite sum of 0 or more; what is wrong, for
/// anything else (a cap of nan or inf would never stop a call).
pub fn cap_of(given: &str) -> Result<f64, String> {
    let text = given.trim();
    let text = text.strip_prefix('$').unwrap_or(text).trim();
    match text.parse::<f64>() {
        Ok(cap) if cap.is_finite() && cap >= 0.0 => Ok(cap),
        _ => Err(format!("not a sum in US dollars: {}", kalino_base::py::repr_str(given))),
    }
}

/// Why a paid call is not made: the sum approved is spent (Cap), the model has no prices to count it by (Unpriced),
/// or the ledger's file cannot be read or written (Uncounted).
#[derive(Clone, Debug, PartialEq)]
pub enum Refused {
    Cap(String),
    Unpriced(String),
    Uncounted { path: PathBuf, why: String },
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Cap(said) => f.write_str(said),
            Refused::Unpriced(model) => write!(f, "no prices for {model}: its calls cannot be counted against the cap"),
            Refused::Uncounted { path, why } => write!(f, "the spending cannot be counted in {}: {why}", path.display()),
        }
    }
}

impl std::error::Error for Refused {}

pub const HEADROOM: f64 = 1.5;   // a call may cost this many times the dearest of its model so far (Ledger::check)

/// What is set aside in the ledger's file for one call, under this id, until the call is over.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    pub id: String,
    pub model: String,
    pub dollars: f64,
}

/// A number in the file, kept an int or a float as it is, and added to as Python adds.
#[derive(Clone, Copy, Debug)]
enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    fn of(v: Option<&Value>) -> Result<Num, String> {
        match v {
            Some(Value::Number(n)) => Ok(n.as_i64().map(Num::Int).unwrap_or_else(|| Num::Float(n.as_f64().unwrap_or(f64::NAN)))),
            Some(Value::Bool(b)) => Ok(Num::Int(*b as i64)),
            other => Err(format!("{} is no number", other.map_or("nothing".into(), |v| json::dumps(v, json::WIRE)))),
        }
    }

    fn f(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(x) => x,
        }
    }

    fn plus(self, other: Num) -> Num {
        match (self, other) {
            (Num::Int(a), Num::Int(b)) => a.checked_add(b).map_or(Num::Float(a as f64 + b as f64), Num::Int),
            (a, b) => Num::Float(a.f() + b.f()),
        }
    }

    fn value(self) -> Value {
        match self {
            Num::Int(i) => Value::from(i),
            Num::Float(x) => Number::from_f64(x).map_or(Value::Null, Value::Number),
        }
    }
}

/// sum() of these, from 0, as Python 3.12 adds them: ints exactly while they last, then floats with Neumaier's
/// compensation.
fn sum(xs: &[Num]) -> Num {
    let mut i = 0i64;
    let mut k = 0;
    while k < xs.len() {
        match xs[k] {
            Num::Int(n) => i += n,
            Num::Float(_) => break,
        }
        k += 1;
    }
    if k == xs.len() {
        return Num::Int(i);
    }
    let (mut f, mut c) = (i as f64 + xs[k].f(), 0.0f64);
    for x in &xs[k + 1..] {
        match *x {
            Num::Float(x) => {
                let t = f + x;
                c += if f.abs() >= x.abs() { (f - t) + x } else { (x - t) + f };
                f = t;
            }
            Num::Int(n) => f += n as f64,
        }
    }
    if c != 0.0 && c.is_finite() {
        f += c;
    }
    Num::Float(f)
}

/// The ledger's file, as JSON: its object, a field of it that must be an object.
fn field<'a>(d: &'a mut Map<String, Value>, key: &str) -> Result<&'a mut Map<String, Value>, String> {
    d.get_mut(key).and_then(Value::as_object_mut).ok_or_else(|| format!("its {key} is not an object"))
}

/// The sum spent, each call under way at what was set aside for it.
fn total(d: &mut Map<String, Value>) -> Result<Num, String> {
    let spent = Num::of(d.get("spent"))?;
    let held: Result<Vec<Num>, String> = field(d, "held")?.values().map(|v| match v.as_array().map(Vec::as_slice) {
        Some([_, dollars]) => Num::of(Some(dollars)),
        _ => Err("a held entry is not [model, dollars]".into()),
    }).collect();
    Ok(spent.plus(sum(&held?)))
}

fn count(d: &mut Map<String, Value>, model: &str, dollars: f64, held: Option<&Held>) -> Result<(), String> {
    if let Some(h) = held {
        field(d, "held")?.shift_remove(&h.id);
    }
    let spent = Num::of(d.get("spent"))?.plus(Num::Float(dollars));
    d.insert("spent".into(), spent.value());
    let calls = Num::of(d.get("calls"))?.plus(Num::Int(1));
    d.insert("calls".into(), calls.value());
    let models = field(d, "models")?;
    let was = match models.get(model) {
        Some(v) => Num::of(Some(v))?,
        None => Num::Float(0.0),
    };
    models.insert(model.into(), was.plus(Num::Float(dollars)).value());
    Ok(())
}

/// What goes wrong inside the file: not its shape, or a call it refuses.
enum Inside {
    Shape(String),
    Refused(Refused),
}

impl From<String> for Inside {
    fn from(s: String) -> Inside {
        Inside::Shape(s)
    }
}

/// The file: {"spent": dollars, "calls": n, "models": {model: dollars}, "dearest": {model: the dearest call's
/// dollars}, "held": {id: [model, dollars] of each call whose end has not been heard}}.
#[derive(Clone, Debug)]
pub struct Ledger {
    pub path: PathBuf,
    pub cap: f64,                        // US dollars approved; 0 refuses every paid call
    pub prices: Option<Prices>,          // one price for every model (an API whose prices the user wrote down)
}

impl Ledger {
    pub fn new(path: impl Into<PathBuf>, cap: f64, prices: Option<Prices>) -> Ledger {
        Ledger { path: path.into(), cap, prices }
    }

    /// The sum spent, each call under way (or never heard of again) at what was set aside for it.
    pub fn spent(&self) -> Result<f64, Refused> {
        self.file(|d| Ok(total(d)?.f()), false)
    }

    /// What one request cost, at this ledger's prices.
    pub fn cost(&self, model: &str, input_tokens: i64, output_tokens: i64, cache_write: i64, cache_read: i64) -> f64 {
        cost(model, input_tokens, output_tokens, cache_write, cache_read, self.prices.as_ref())
    }

    /// Before a call: refuse it when the model cannot be priced, when the cap is reached, or when what is spent and
    /// what this one may cost would pass it; else set that aside. A call may cost half as much again as the model's
    /// dearest so far (a conversation grows a little each step), a twentieth of the cap before its first. Give what
    /// it returns to add, keep or release once the call is over.
    pub fn check(&self, model: &str) -> Result<Held, Refused> {
        if self.prices.is_none() && !priced(model) {
            return Err(Refused::Unpriced(model.into()));
        }
        let cap = self.cap;
        self.file(|d| {
            let spent = total(d)?.f();
            let dearest = field(d, "dearest")?;
            let may = match dearest.get(model) {
                Some(v) => HEADROOM * Num::of(Some(v))?.f(),
                None => cap / 20.0,
            };
            if !(spent < cap) {                     // a cap that is no number refuses too
                return Err(Inside::Refused(Refused::Cap(format!("spent ${spent:.4} of the ${cap:.2} approved"))));
            }
            if spent + may > cap {
                return Err(Inside::Refused(Refused::Cap(format!(
                    "spent ${spent:.4} of the ${cap:.2} approved, and the next call may cost ${may:.4}"))));
            }
            let held = Held { id: token(), model: model.into(), dollars: may };
            let entry = Value::Array(vec![Value::String(model.into()), Num::Float(may).value()]);
            field(d, "held")?.insert(held.id.clone(), entry);
            Ok(held)
        }, true)
    }

    /// After a call: count what it cost, in place of what check set aside for it.
    pub fn add(&self, model: &str, dollars: f64, held: Option<&Held>) -> Result<(), Refused> {
        self.file(|d| {
            count(d, model, dollars, held)?;
            let dearest = field(d, "dearest")?;
            let was = match dearest.get(model) {
                Some(v) => Num::of(Some(v))?,
                None => Num::Float(0.0),
            };
            let most = if dollars > was.f() { Num::Float(dollars) } else { was };
            dearest.insert(model.into(), most.value());
            Ok(())
        }, true)
    }

    /// A call that never said what it cost is counted at what was set aside for it.
    pub fn keep(&self, held: &Held) -> Result<(), Refused> {
        self.file(|d| Ok(count(d, &held.model, held.dollars, Some(held))?), true)
    }

    /// A call that cost nothing: what was set aside for it is free again.
    pub fn release(&self, held: &Held) -> Result<(), Refused> {
        self.file(|d| {
            field(d, "held")?.shift_remove(&held.id);
            Ok(())
        }, true)
    }

    /// `f` on what the file holds, by one process at a time; with `write`, what it leaves there is kept. Uncounted
    /// when the file cannot be read (not a ledger at all, too) or written.
    fn file<T>(&self, f: impl FnOnce(&mut Map<String, Value>) -> Result<T, Inside>, write: bool) -> Result<T, Refused> {
        let uncounted = |why: String| Refused::Uncounted { path: self.path.clone(), why };
        let at = |e: io::Error| uncounted(e.to_string());
        if let Some(folder) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(folder).map_err(at)?;
        }
        let _lock = locks::held(&beside(&self.path, ".lock"), true).map_err(at)?;
        let mut d = Map::new();
        d.insert("spent".into(), Num::Float(0.0).value());
        d.insert("calls".into(), Value::from(0));
        for k in ["models", "dearest", "held"] {
            d.insert(k.into(), Value::Object(Map::new()));
        }
        if self.path.exists() {
            let text = String::from_utf8(fs::read(&self.path).map_err(at)?).map_err(|e| uncounted(e.to_string()))?;
            let kept: Value = serde_json::from_str(&text).map_err(|e| uncounted(e.to_string()))?;
            let Value::Object(kept) = kept else { return Err(uncounted("it holds no sum spent".into())) };
            if !matches!(kept.get("spent"), Some(Value::Number(_) | Value::Bool(_))) {
                return Err(uncounted("it holds no sum spent".into()));
            }
            for (k, v) in kept {
                d.insert(k, v);
            }
        }
        let out = match f(&mut d) {
            Ok(out) => out,
            Err(Inside::Shape(why)) => return Err(uncounted(why)),
            Err(Inside::Refused(r)) => return Err(r),
        };
        if write {
            d.insert("updated".into(), Value::String(chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()));
            let text = json::dumps(&Value::Object(d), json::FILE).replace('\n', places::LINE_END);   // as Python writes text
            let tmp = beside(&self.path, ".tmp");
            fs::write(&tmp, text).map_err(at)?;
            fs::rename(&tmp, &self.path).map_err(at)?;
        }
        Ok(out)
    }
}

/// The file beside `path` whose name is its name and `suffix`.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!("{name}{suffix}"))
}

/// Eight hex digits from the system's randomness: a held call's id.
fn token() -> String {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// What one call has told of its cost so far.
pub struct Tally<'a> {
    pub ledger: Option<&'a Ledger>,
    pub model: String,
    pub cost: f64,                       // US dollars; once the call is over, what it was counted at
    pub told: bool,
}

impl Tally<'_> {
    /// The usage the reply reports, in all so far; a usage with no token in it says nothing.
    pub fn used(&mut self, input_tokens: i64, output_tokens: i64, cache_write: i64, cache_read: i64) {
        if let Some(ledger) = self.ledger {
            if input_tokens + output_tokens + cache_write + cache_read > 0 {
                self.cost = ledger.cost(&self.model, input_tokens, output_tokens, cache_write, cache_read);
                self.told = true;
            }
        }
    }
}

/// An error a paid call may end in, and whether the API turned it down or never had it (nothing to pay).
pub trait Refusal: From<Refused> {
    fn refused(&self) -> bool;
}

/// One paid call, made in `call`, counted however it ends: what it may cost is set aside first (Ledger::check, which
/// refuses it at the cap), and once it is over it is counted at
/// - what its usage comes to (Tally::used), or what was set aside when the reply told none;
/// - nothing when the API turned it down or was never reached, but for usage it had told by then;
/// - what was set aside when no reply came or it was cut off, for it may be billed all the same; or the usage told by
///   then, when that is more.
///
/// With no ledger (a free server) nothing is counted. The call's result, and what it was counted at.
pub fn counted<T, E: Refusal>(ledger: Option<&Ledger>, model: &str, call: impl FnOnce(&mut Tally) -> Result<T, E>)
                              -> Result<(T, f64), E> {
    let mut tally = Tally { ledger, model: model.into(), cost: 0.0, told: false };
    let Some(ledger) = ledger else {
        let out = call(&mut tally)?;
        return Ok((out, tally.cost));
    };
    let held = ledger.check(model)?;
    let out = call(&mut tally);
    let refused = matches!(&out, Err(e) if e.refused());
    if out.is_err() && !refused {
        tally.told = tally.told && tally.cost > held.dollars;
    }
    // The file cannot be written now: what was set aside stays counted in it.
    let _ = if tally.told {
        ledger.add(model, tally.cost, Some(&held))
    } else if refused {
        ledger.release(&held)
    } else {
        tally.cost = held.dollars;
        ledger.keep(&held)
    };
    out.map(|o| (o, tally.cost))
}
