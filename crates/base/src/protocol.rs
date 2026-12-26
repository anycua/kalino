//! Kalino's action protocol. Every message that crosses a boundary is
//! defined here, once: events go into the core and effects come out of it. A message's JSON form is Python's
//! json.dumps(to_wire(m), ensure_ascii=False), byte for byte: its fields in their order, each written even when it
//! holds its default, a number as the int or the float it came as, then "type". The action kinds and the args each
//! needs are the agent crate's table (crates/agent's action.rs), the one the agents run.
//!
//! Conventions: times are session-clock seconds. Geometry is in global screen points with a top-left origin, as the
//! Accessibility API reports it. Element refs are opaque and valid only inside the observation that produced them.

use crate::{json, keys, py};
use kalino_agent_core::action as agent;
use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value};
use std::fmt;
use std::ops::{Add, Div, Mul, Neg, Sub};

/// An action's args, an element's info, what an action expects: plain JSON, as the agents' wire has it.
pub use kalino_agent_core::wire::Json;

pub const PROTOCOL_VERSION: &str = "0.1";

// ------------------------------------------------------------------ numbers

/// A number as Python holds one: an int or a float, written back the way it came (10 stays 10, 10.0 stays 10.0),
/// equal by value as Python's are (10 == 10.0), and adding, taking away and multiplying as Python's do (an int with
/// an int is an int; dividing gives a float).
#[derive(Clone, Copy, Debug)]
pub enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    pub fn f(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(x) => x,
        }
    }

    fn of(self, other: Num, ints: fn(i64, i64) -> Option<i64>, floats: fn(f64, f64) -> f64) -> Num {
        match (self, other) {
            (Num::Int(a), Num::Int(b)) => ints(a, b).map_or_else(|| Num::Float(floats(a as f64, b as f64)), Num::Int),
            (a, b) => Num::Float(floats(a.f(), b.f())),
        }
    }
}

/// A float field's default, 0.0.
impl Default for Num {
    fn default() -> Num {
        Num::Float(0.0)
    }
}

impl From<f64> for Num {
    fn from(x: f64) -> Num {
        Num::Float(x)
    }
}

impl From<i64> for Num {
    fn from(i: i64) -> Num {
        Num::Int(i)
    }
}

impl From<i32> for Num {
    fn from(i: i32) -> Num {
        Num::Int(i as i64)
    }
}

impl PartialEq for Num {
    fn eq(&self, other: &Num) -> bool {
        match (*self, *other) {
            (Num::Int(a), Num::Int(b)) => a == b,
            (Num::Int(i), Num::Float(x)) | (Num::Float(x), Num::Int(i)) => x == i as f64 && x as i128 == i as i128,
            (a, b) => a.f() == b.f(),
        }
    }
}

impl PartialOrd for Num {
    fn partial_cmp(&self, other: &Num) -> Option<std::cmp::Ordering> {
        match (*self, *other) {
            (Num::Int(a), Num::Int(b)) => a.partial_cmp(&b),
            (a, b) => a.f().partial_cmp(&b.f()),
        }
    }
}

impl Add for Num {
    type Output = Num;
    fn add(self, o: Num) -> Num {
        self.of(o, i64::checked_add, |a, b| a + b)
    }
}

impl Sub for Num {
    type Output = Num;
    fn sub(self, o: Num) -> Num {
        self.of(o, i64::checked_sub, |a, b| a - b)
    }
}

impl Mul for Num {
    type Output = Num;
    fn mul(self, o: Num) -> Num {
        self.of(o, i64::checked_mul, |a, b| a * b)
    }
}

impl Div for Num {
    type Output = Num;
    fn div(self, o: Num) -> Num {
        Num::Float(self.f() / o.f())
    }
}

impl Neg for Num {
    type Output = Num;
    fn neg(self) -> Num {
        match self {
            Num::Int(i) => Num::Int(-i),
            Num::Float(x) => Num::Float(-x),
        }
    }
}

/// As Python's str() writes it.
impl fmt::Display for Num {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Num::Int(i) => write!(f, "{i}"),
            Num::Float(x) => f.write_str(&json::float(*x)),
        }
    }
}

impl Serialize for Num {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Num::Int(i) => s.serialize_i64(*i),
            Num::Float(x) => s.serialize_f64(*x),
        }
    }
}

impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Num, D::Error> {
        struct Seen;
        impl Visitor<'_> for Seen {
            type Value = Num;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a number")
            }
            fn visit_i64<E>(self, i: i64) -> Result<Num, E> {
                Ok(Num::Int(i))
            }
            fn visit_u64<E>(self, u: u64) -> Result<Num, E> {
                Ok(i64::try_from(u).map_or(Num::Float(u as f64), Num::Int))
            }
            fn visit_f64<E>(self, x: f64) -> Result<Num, E> {
                Ok(Num::Float(x))
            }
        }
        d.deserialize_any(Seen)
    }
}

// ------------------------------------------------------------------ geometry

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rect {
    pub x: Num,
    pub y: Num,
    pub w: Num,
    pub h: Num,
}

impl Rect {
    pub fn center(&self) -> (f64, f64) {
        (self.x.f() + self.w.f() / 2.0, self.y.f() + self.h.f() / 2.0)
    }

    pub fn contains(&self, px: f64, py: f64) -> bool {
        let (x, y, w, h) = (self.x.f(), self.y.f(), self.w.f(), self.h.f());
        x <= px && px < x + w && y <= py && py < y + h
    }

    /// How far a point lies from the rectangle: 0 inside it. The root is taken as Python's ** 0.5 takes it (the
    /// system's pow), to the last bit.
    pub fn distance(&self, px: f64, py: f64) -> f64 {
        let (x, y, w, h) = (self.x.f(), self.y.f(), self.w.f(), self.h.f());
        let dx = (x - px).max(0.0).max(px - (x + w));
        let dy = (y - py).max(0.0).max(py - (y + h));
        (dx * dx + dy * dy).powf(0.5)
    }

    pub fn overlaps(&self, o: &Rect) -> bool {
        let (x, y, w, h) = (self.x.f(), self.y.f(), self.w.f(), self.h.f());
        let (ox, oy, ow, oh) = (o.x.f(), o.y.f(), o.w.f(), o.h.f());
        x < ox + ow && ox < x + w && y < oy + oh && oy < y + h
    }
}

// --------------------------------------------------------------- observation

/// What an element's `info` may carry besides its accessibility attributes: the file or folder a Finder row or
/// sidebar item stands for (path), that file's modification time, ISO 8601 with a UTC offset (modified), the text of
/// Finder's kind column, such as "PDF Document" (kind), a column header's sort order, AXSortDirection (sort).
pub const INFO_KEYS: &[&str] = &["path", "modified", "kind", "sort"];
pub const SORT_ORDERS: &[&str] = &["asc", "desc"];

/// One node of the focused window's pruned accessibility tree.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Element {
    #[serde(rename = "ref")]
    pub r#ref: String,
    /// AXButton, AXRow, AXTextField, ...
    pub role: String,
    /// AXTitle or AXDescription
    #[serde(default)]
    pub label: String,
    /// AXValue, e.g. the date column of a row
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub frame: Option<Rect>,
    /// AX actions the element supports
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub selected: bool,
    /// keys from INFO_KEYS
    #[serde(default, deserialize_with = "info")]
    pub info: Json,
}

/// An element's info, its keys and sort order checked.
fn info<'de, D: Deserializer<'de>>(d: D) -> Result<Json, D::Error> {
    let info = Json::deserialize(d)?;
    let mut unknown: Vec<&String> = info.keys().filter(|k| !INFO_KEYS.contains(&k.as_str())).collect();
    unknown.sort();
    if !unknown.is_empty() {
        return Err(de::Error::custom(format!("unknown info keys {}", py::repr_list(&unknown))));
    }
    match info.get("sort") {
        Some(s) if !SORT_ORDERS.iter().any(|o| py::same(s, &Value::from(*o))) => {
            Err(de::Error::custom(format!("unknown sort order {}", py::repr(s))))
        }
        _ => Ok(info),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    pub id: String,
    pub app: String,
    pub title: String,
    pub frame: Rect,
    /// file or folder the window shows, when known
    #[serde(default)]
    pub document: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screen {
    pub width: Num,
    pub height: Num,
    /// backing scale factor, 2.0 on Retina
    pub scale: Num,
    #[serde(default = "top_left")]
    pub origin: String,
}

fn top_left() -> String {
    "top-left".into()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub obs_id: String,
    pub t: Num,
    /// the desktop's wall clock, ISO 8601 with offset
    pub clock: String,
    /// the desktop's IANA time zone
    pub tz: String,
    /// frontmost app
    pub frontmost: String,
    /// focused window id, "" when none
    pub focused: String,
    /// front to back
    pub windows: Vec<Window>,
    /// the focused window only
    pub elements: Vec<Element>,
    pub screen: Screen,
    /// file holding the screen picture this observation saw, "" for none
    #[serde(default)]
    pub image: String,
}

/// Steps whose keys reach whatever window is in front: they go only with the window they are for in front (the
/// runtime's held_from, and the agent itself right before it presses them, told that window in the action it is sent).
pub const PRESSES: [&str; 5] = ["type", "keys", "key_down", "key_up", "set_value"];

/// The window that shows at a point of the screen, of `windows` front to back (an observation's): the first whose frame
/// holds it.
pub fn window_at(windows: &[Window], x: f64, y: f64) -> Option<&Window> {
    windows.iter().find(|w| w.frame.contains(x, y))
}

impl Observation {
    pub fn window(&self, wid: &str) -> Option<&Window> {
        self.windows.iter().find(|w| w.id == wid)
    }

    pub fn focused_window(&self) -> Option<&Window> {
        self.window(&self.focused)
    }

    pub fn element(&self, r#ref: &str) -> Option<&Element> {
        self.elements.iter().find(|e| e.r#ref == r#ref)
    }
}

/// Keys an action's `expect` may use. `meets` is their only interpreter.
pub const EXPECT_KEYS: &[&str] = &["frontmost", "document", "selected", "element"];

/// True when the observation shows every change the action expected; an error for a key it does not know.
pub fn meets(obs: &Observation, expect: &Json) -> Result<bool, String> {
    for (key, want) in expect {
        let ok = match key.as_str() {
            "frontmost" => py::same(&Value::from(obs.frontmost.as_str()), want),
            "document" => obs.focused_window().map_or(false, |w| py::same(&Value::from(w.document.as_str()), want)),
            "selected" => obs.elements.iter().any(|e| e.selected && py::same(e.info.get("path").unwrap_or(&Value::Null), want)),
            "element" => obs.elements.iter().any(|e| matches(e, want)),
            _ => return Err(format!("unknown expect key {}", py::repr_str(key))),
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The element has each field (role, label, value, selected) or info the way `want` says.
fn matches(e: &Element, want: &Value) -> bool {
    let Some(want) = want.as_object() else { return false };
    want.iter().all(|(k, v)| {
        let have = match k.as_str() {
            "role" => Value::from(e.role.as_str()),
            "label" => Value::from(e.label.as_str()),
            "value" => Value::from(e.value.as_str()),
            "selected" => Value::Bool(e.selected),
            _ => e.info.get(k).cloned().unwrap_or(Value::Null),
        };
        py::same(&have, v)
    })
}

// ------------------------------------------------------------------- actions

/// The kinds of action, the agent crate's (which runs them). The last five of the first twelve act on what the
/// screen shows, in screen pixels: click (x, y, optional button left|right|middle and count 1 to 3), move (x, y),
/// drag (to x, y from where the pointer is), type (text at the focus), scroll (amount, up is positive; optional axis
/// "h"), and wait (seconds). seq runs several of the others one after another as one action (a reply that made
/// several calls): args {"steps": [{"kind": ..., "args": {...}}, ...]}, read through step_parts.
pub use agent::KINDS as ACTION_KINDS;

/// Executed here, never forwarded to the desktop agent.
pub const LOCAL_TOOLS: &[&str] = &["run_command","clipboard","open_url","cua_inspect","cua_act","cua_browser","mcp_list","mcp_call"];

pub fn redact_password_control(obj: &mut Json) {
    if obj.get("is_password") == Some(&Value::Bool(true)) {
        obj.retain(|k, _| matches!(k.as_str(), "is_password" | "index" | "role" | "element_token"));
    }
}

/// Keep the same sensitive fields out of approval previews and tool results.
/// Some servers repeat their structured JSON as a text content block.
pub fn redact_mcp(value: &mut Value) {
    fn visit(v: &mut Value, embedded: bool) {
        match v {
            Value::Array(items) => items.iter_mut().for_each(|item| visit(item, embedded)),
            Value::Object(obj) => {
                redact_password_control(obj);
                let media = matches!(obj.get("type").and_then(Value::as_str), Some("image" | "audio"));
                if media || obj.contains_key("blob") {
                    let mime = obj.get("mimeType").and_then(Value::as_str).unwrap_or("binary");
                    let omitted = format!("[binary content omitted: {:.100}]", mime);
                    if media { obj.insert("data".into(), Value::String(omitted.clone())); }
                    if obj.contains_key("blob") { obj.insert("blob".into(), Value::String(omitted)); }
                }
                for (k, item) in obj {
                    let field = k.to_ascii_lowercase().replace(['-', '_'], "");
                    if matches!(field.as_str(), "password" | "passwd" | "secret" | "token" | "accesstoken" | "refreshtoken"
                        | "apikey" | "authorization" | "cookie" | "setcookie" | "clientsecret" | "privatekey" | "screenshot") {
                        *item = Value::String("[redacted]".into());
                    } else if !embedded && k == "text" && item.as_str().is_some_and(|s| s.trim_start().starts_with(['{','['])) {
                        if let Ok(mut parsed) = serde_json::from_str::<Value>(item.as_str().unwrap()) {
                            visit(&mut parsed, true);
                            *item = Value::String(parsed.to_string());
                        }
                    } else {
                        visit(item, embedded);
                    }
                }
            }
            _ => {}
        }
    }
    visit(value, false);
}

/// Aimed at the focused window: void once focus moves elsewhere.
/// Background `cua_act` targets an explicit `(pid, window_id)` and must keep running when the user switches focus.
pub const WINDOW_BOUND: &[&str] = &["run_command","clipboard","open_url","mcp_call","press", "select", "set_value", "keys", "click", "move", "drag", "type", "scroll",
    "key_down", "key_up", "mouse_down", "mouse_up"];
/// Their target is an element ref from the observation.
pub const ELEMENT_BOUND: &[&str] = &["press", "select", "set_value"];

/// The args each kind needs: the agent crate's table. A click, mouse_down or mouse_up without x and y happens where
/// the pointer is.
pub use agent::needs;

/// Whether a kind needs a target, the agent crate's rule: those aimed at an element (ELEMENT_BOUND), and open_with's
/// file.
pub use agent::targeted;

/// The longest block of steps `period` looks for.
pub const LONGEST_LOOP: usize = 4;
/// Why an action whose point lies off the screen last seen fails.
pub const OFF_SCREEN: &str = "the point is outside the screen";
/// Why a batch stops after some of its steps ran: the gate held back the rest (a stop, a pause, new words), or one
/// failed.
pub const RAN_IN_PART: &str = "the first {n} of its {all} steps ran, the rest did not ({why})";
/// Why a batch stops before a click whose control the steps before it changed (a page that opened under it).
pub const CHANGED_UNDER: &str = "the control under click {n} is another after the steps before it: {why}";

/// RAN_IN_PART said of a batch.
pub fn ran_in_part(n: usize, all: usize, why: &str) -> String {
    py::format(RAN_IN_PART, &[("n", &n.to_string()), ("all", &all.to_string()), ("why", why)])
}

/// Why a batch stops where one of its steps was sent and no answer came (the desktop's link went down): whether those
/// ran is not known.
pub const NOT_KNOWN: &str = "the first {n} of its {all} steps ran, whether the next {k} ran is not known, the rest did \
    not ({why})";

/// NOT_KNOWN said of a batch.
pub fn not_known(n: usize, k: usize, all: usize, why: &str) -> String {
    py::format(NOT_KNOWN, &[("n", &n.to_string()), ("k", &k.to_string()), ("all", &all.to_string()), ("why", why)])
}

/// What NOT_KNOWN says of a batch, read back: the steps that ran, those not known, of how many, and why. None for words
/// that are not NOT_KNOWN's.
pub fn not_known_of(reason: &str) -> Option<(usize, usize, usize, String)> {
    let rest = reason.strip_prefix("the first ")?;
    let (n, rest) = rest.split_once(" of its ")?;
    let (all, rest) = rest.split_once(" steps ran, whether the next ")?;
    let (k, rest) = rest.split_once(" ran is not known, the rest did not (")?;
    let why = rest.strip_suffix(')')?;
    Some((n.parse().ok()?, k.parse().ok()?, all.parse().ok()?, why.to_string()))
}

/// What RAN_IN_PART says of a batch, read back: how many of its steps ran, of how many, and why the rest did not. None
/// for words that are not RAN_IN_PART's.
pub fn ran_in_part_of(reason: &str) -> Option<(usize, usize, String)> {
    let (head, rest) = RAN_IN_PART.split_once("{n}")?;
    let (between, rest) = rest.split_once("{all}")?;
    let (before_why, tail) = rest.split_once("{why}")?;
    let (n, rest) = reason.strip_prefix(head)?.split_once(between)?;
    let (all, why) = rest.split_once(before_why)?;
    Some((n.parse().ok()?, all.parse().ok()?, why.strip_suffix(tail)?.to_string()))
}

/// What the model hears of a wait it asked for, once it is over: how long it lasted. A step that ran says how it ran
/// where the screen may not show it; the steps of a batch that say so, one after another.
pub const WAITED: &str = "Waited {seconds} seconds.";
/// What the model hears of a scroll its executor cut short (kalino_agent_core's MOST_NOTCHES): how far it went.
pub const SCROLLED: &str = "Scrolled {done} of the {asked} notches asked.";

/// WAITED said of a wait of `seconds`, to a tenth of a second.
pub fn waited(seconds: f64) -> String {
    py::format(WAITED, &[("seconds", &format!("{seconds:.1}"))])
}

/// SCROLLED said of a scroll that went `done` notches of the `asked` (each counted either way).
pub fn scrolled(done: i64, asked: i64) -> String {
    py::format(SCROLLED, &[("done", &done.unsigned_abs().to_string()), ("asked", &asked.unsigned_abs().to_string())])
}

/// The name a click gives what it clicks (its args' "name"), trimmed: a string with something besides spaces in it, or
/// a number as it is written (a calculator's key 5 given as 5). None for no name, "", spaces, null, true or false, a
/// list or an object: none of those names a thing, nor stands in for the click's point.
pub fn named_as(args: &Json) -> Option<String> {
    match args.get("name")? {
        Value::String(s) => Some(s.trim()).filter(|s| !s.is_empty()).map(str::to_string),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Why a batch stops before a click that gives neither a point nor a name (named_as): nothing says where it goes, and
/// it is not made where the pointer happens to be.
pub const NO_TARGET: &str = "click {n} gives neither a point nor a name";

/// Why a batch stops before a click that names what it clicks where neither the control under it nor one near it has
/// that name after the steps before it (judge's found).
pub const NAMED_GONE: &str = "the control under click {n} is not {name} after the steps before it";

/// NAMED_GONE said of a batch, its name as written for the model (Python's repr).
pub fn named_gone(n: usize, name: &str) -> String {
    py::format(NAMED_GONE, &[("n", &n.to_string()), ("name", name)])
}

/// Why a batch stops before a click that names what it clicks and gives no point, where the controls of the window in
/// front were read and none of them has that name (judge's found_in_window).
pub const NAMED_NOWHERE: &str = "click {n} names {name}, and no control in the window in front has that name";
/// Why a batch stops before a click that names what it clicks and gives no point, where nothing in the window in front
/// could be read.
pub const NAMED_UNREAD: &str = "click {n} names {name} and gives no point, and the controls of the window in front \
    could not be read";

/// Why a batch stops before a click that names what it clicks where nothing at or near its point has that name and
/// the window in front holds several things that have it (judge's found).
pub const NAMED_SEVERAL: &str = "click {n} names {name}, and {count} controls in the window in front have that name, \
    none of them at or near its point";
/// Why a batch stops before a click that names what it clicks and gives no point, where the window in front holds
/// several things that have that name (judge's found_in_window).
pub const NAMED_SEVERAL_NO_POINT: &str = "click {n} names {name} and gives no point, and {count} controls in the \
    window in front have that name";

/// Why a batch stops before a click that names what it clicks where what was read near its point, or in the window in
/// front, was cut short or could not be read, and does not say where the thing of that name is (judge's found).
pub const NAMED_UNSURE: &str = "click {n} names {name}, and the controls near its point or in the window in front could \
    not be read in full";
/// Why a batch stops before a click that names what it clicks, moved onto the thing of that name, where what is at that
/// point now is not that thing (a menu or another window over it).
pub const NAMED_COVERED: &str = "click {n} names {name}, and what is at the point of the thing of that name is not it";

/// One of NAMED_GONE, NAMED_NOWHERE, NAMED_UNREAD, NAMED_UNSURE and NAMED_COVERED said of click `n` of a batch (from 1),
/// its name as written for the model (Python's repr).
pub fn named_why(why: &str, n: usize, name: &str) -> String {
    py::format(why, &[("n", &n.to_string()), ("name", &py::repr_str(name))])
}

/// NAMED_SEVERAL or NAMED_SEVERAL_NO_POINT said of click `n` of a batch (from 1) and the `count` things of its name.
pub fn named_several(why: &str, n: usize, name: &str, count: usize) -> String {
    py::format(why, &[("n", &n.to_string()), ("name", &py::repr_str(name)), ("count", &count.to_string())])
}

/// GET /near?x=&y=&reach=&budget= (the agents' API, crates/agent's agent.rs and controls.rs, and the Mac's): what bears
/// a name within `reach` of the point (x, y), in logical units, as {"near": [{role, label, value, frame}], "ms": n},
/// each frame the part of the control that shows. `budget` (NEAR_BUDGET) is how many milliseconds the agent may spend
/// reading (150 where it is left out); the answer has "partial": true (NEAR_PARTIAL) besides where controls were still
/// to be read when the budget, or the agent's limit on how many it reads (4 a millisecond), ended the reading: what was
/// read comes then. A reach whose square covers the screen (window_reach, the diagonal) reads the window with the
/// keyboard's focus whole, from (NO_POINT, NO_POINT) too, for a click that gives no point. An agent that knows no budget
/// reads as it did, and its answer is read as before.
pub use kalino_agent_core::controls::{window_reach, BUDGET as NEAR_BUDGET, NO_POINT, PARTIAL as NEAR_PARTIAL};

/// CHANGED_UNDER said of a batch.
pub fn changed_under(n: usize, why: &str) -> String {
    py::format(CHANGED_UNDER, &[("n", &n.to_string()), ("why", why)])
}

/// The loop the latest steps close: the same block of one to four steps over and over, four steps or more in all
/// (one step four times, two or more steps twice). Its length in steps and how many times it came round; (0, 0) when
/// they close none. Steps compare as given (each written the same way, say sorted JSON).
pub fn period<S: PartialEq>(steps: &[S]) -> (usize, usize) {
    let len = steps.len();
    for p in 1..=LONGEST_LOOP {
        let mut n = 1;
        while len >= (n + 1) * p && steps[len - (n + 1) * p..len - n * p] == steps[len - p..] {
            n += 1;
        }
        if n >= 2 && n * p >= 4 {
            return (p, n);
        }
    }
    (0, 0)
}

/// What an action runs, in order, as (kind, args): the steps of a seq, or the action itself.
pub fn step_parts(kind: &str, args: &Json) -> Vec<(String, Json)> {
    if kind != "seq" {
        return vec![(kind.to_string(), args.clone())];
    }
    let steps = args.get("steps").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    steps.iter().filter_map(Value::as_object).map(|s| {
        let kind = s.get("kind").map_or(String::new(), py::str_of);
        let args = s.get("args").and_then(Value::as_object).cloned().unwrap_or_default();
        (kind, args)
    }).collect()
}

/// Aimed at the focused window, so void once focus moves elsewhere: a seq is when any of its steps is.
pub fn window_bound(kind: &str, args: &Json) -> bool {
    step_parts(kind, args).iter().any(|(k, _)| WINDOW_BOUND.contains(&k.as_str()))
}

/// Keys that only move, page or erase in the app in front, which takes them in order however fast they come. Any
/// other (a shortcut, Enter, Esc) may bring up what the next step goes to: a search field, a new tab, a page.
const IN_PLACE: &[&str] = &["up", "down", "left", "right", "pageup", "pagedown", "home", "end", "tab", "backspace",
    "delete"];
/// Select all, copy, cut, paste, bold, italics, underline, with any of these held: in the text the app has the focus in.
const EDITS: (&[&str], &str) = (&["cmd", "super", "ctrl"], "acxvbiu");

/// Whether what follows a step may follow at once: it brings nothing new up that the next step would go to (the app
/// in front takes input in the order it comes). An app opened does; so does a key press, but for the keys that move,
/// page, erase or edit in place, shift held or not. The runtime lets a batch's keys follow what came up only after a
/// step that is not in place (live's held_from).
pub fn in_place(kind: &str, args: &Json) -> bool {
    if kind == "keys" {
        let combo = keys::combo(&args.get("combo").map_or(String::new(), py::str_of));
        let combo = combo.strip_prefix("shift+").unwrap_or(&combo);
        let edit = EDITS.0.iter().any(|held| {
            combo.strip_prefix(held).and_then(|k| k.strip_prefix('+')).map_or(false, |k| k.len() == 1 && EDITS.1.contains(k))
        });
        return IN_PLACE.contains(&combo) || edit;
    }
    kind != "activate_app" && kind != "open_with"
}

/// One action as the model proposes it, before the core stamps it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub kind: String,
    /// element ref, app name or file path
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub args: Json,
    #[serde(default)]
    pub expect: Json,
    /// short description for the overlay
    #[serde(default)]
    pub label: String,
}

/// The step that brings an app to the front, confirmed by its being frontmost.
pub fn switch_step(app: &str, label: &str) -> Step {
    let one = |k: &str| Json::from_iter([(k.to_string(), Value::from(app))]);
    Step { kind: "activate_app".into(), args: one("app"), expect: one("frontmost"), label: label.into(), ..Step::default() }
}

pub const DECISION_KINDS: &[&str] = &["act", "choose", "say", "done"];

/// A model reply: one step to take, candidates to offer, or a message ("say" with no text: nothing to do or to say,
/// what was heard being no request).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub kind: String,
    #[serde(default)]
    pub step: Option<Step>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub candidates: Vec<String>,
}

/// The args of `needs` that `args` lacks.
fn missing(kind: &str, args: &Json) -> Vec<&'static str> {
    needs(kind).iter().copied().filter(|a| !args.contains_key(*a)).collect()
}

/// "" if the decision is well formed, otherwise what is wrong with it, in Python's words.
pub fn check_decision(d: &Decision) -> String {
    if !DECISION_KINDS.contains(&d.kind.as_str()) {
        return format!("unknown decision {}", py::repr_str(&d.kind));
    }
    if d.kind == "choose" && d.candidates.is_empty() {
        return "choose without candidates".into();
    }
    if d.kind != "act" {
        return String::new();
    }
    let Some(s) = &d.step else { return "act without a step".into() };
    if !ACTION_KINDS.contains(&s.kind.as_str()) && !LOCAL_TOOLS.contains(&s.kind.as_str()) {
        return format!("unknown action {}", py::repr_str(&s.kind));
    }
    if s.kind == "seq" {
        let steps = step_parts(&s.kind, &s.args);
        if steps.is_empty() {
            return "seq without steps".into();
        }
        for (kind, args) in &steps {
            if kind == "seq" || !ACTION_KINDS.contains(&kind.as_str()) {
                return format!("unknown action {} in seq", py::repr_str(kind));
            }
            if targeted(kind) {
                return format!("{kind} cannot run in a seq");
            }
            let lacking = missing(kind, args);
            if !lacking.is_empty() {
                return format!("{kind} needs args {}", py::repr_list(&lacking));
            }
        }
    }
    if targeted(&s.kind) && s.target.is_empty() {
        return format!("{} needs a target", s.kind);
    }
    let lacking = missing(&s.kind, &s.args);
    if !lacking.is_empty() {
        return format!("{} needs args {}", s.kind, py::repr_list(&lacking));
    }
    let mut unknown: Vec<&String> = s.expect.keys().filter(|k| !EXPECT_KEYS.contains(&k.as_str())).collect();
    unknown.sort();
    if !unknown.is_empty() {
        return format!("unknown expect keys {}", py::repr_list(&unknown));
    }
    String::new()
}

/// A step stamped by the core: what the executor receives.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub action_id: String,
    pub session: String,
    /// bridge lease it was sent under
    pub lease: i64,
    /// intent version it was planned for
    pub version: i64,
    /// observation it was planned from
    pub obs_id: String,
    /// focused window at planning time
    pub window: String,
    pub kind: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub args: Json,
    #[serde(default)]
    pub expect: Json,
    #[serde(default)]
    pub expires_at: Num,
    #[serde(default)]
    pub label: String,
    /// where the overlay points
    #[serde(default)]
    pub frame: Option<Rect>,
    /// the act the user was asked about and answered (judge's safety, same_act): it runs
    #[serde(default)]
    pub yes: String,
}

/// How the executor answered an action. refused: the control under the pointer names an act this release does not
/// do (see judge's safety).
pub const EXEC_STATUSES: &[&str] = &["done", "rejected", "failed", "refused"];

/// An execution status, checked.
fn exec_status<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let status = String::deserialize(d)?;
    if !EXEC_STATUSES.contains(&status.as_str()) {
        return Err(de::Error::custom(format!("unknown execution status {}", py::repr_str(&status))));
    }
    Ok(status)
}

/// An action the executor answered for; the model sees these as history.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub action: Action,
    /// one of EXEC_STATUSES
    #[serde(deserialize_with = "exec_status")]
    pub status: String,
    #[serde(default)]
    pub reason: String,
}

// -------------------------------------------------------------------- events

/// The user opened a session (hotkey down).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    pub t: Num,
}

/// Streaming recognition: a partial replaces the previous partial of the segment being spoken; a final closes the
/// segment. A partial at a `lull` (the user has just fallen silent) has the words as the final will, unless they speak
/// on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Speech {
    pub t: Num,
    pub text: String,
    #[serde(default, rename = "final")]
    pub r#final: bool,
    #[serde(default)]
    pub lull: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Typed {
    pub t: Num,
    pub text: String,
}

/// One of the user's utterances in a transcript; `typed` when they typed it (Python's TypedWords): those words are
/// for Kalino without a doubt, as those an open microphone hears are not. On the wire it is its text alone, as in
/// Python, and it equals the same text however it came.
#[derive(Clone, Debug, Default)]
pub struct Words {
    pub text: String,
    pub typed: bool,
}

impl Words {
    pub fn typed(text: &str) -> Words {
        Words { text: text.into(), typed: true }
    }
}

impl From<&str> for Words {
    fn from(text: &str) -> Words {
        Words { text: text.into(), typed: false }
    }
}

impl PartialEq for Words {
    fn eq(&self, other: &Words) -> bool {
        self.text == other.text
    }
}

impl Serialize for Words {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.text)
    }
}

impl<'de> Deserialize<'de> for Words {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Words, D::Error> {
        Ok(Words { text: String::deserialize(d)?, typed: false })
    }
}

pub const CONTROL_KINDS: &[&str] = &["pause", "resume", "cancel", "stop", "halt"];

/// A local control the executor-side gate has already applied: the pause button, the resume button, Esc (stop: the
/// request under way; with no session to go on that ends the run), Esc twice in quick succession (halt: the whole
/// session pauses until it is resumed), or the end of the run (cancel). `seq` counts local controls so the core can
/// ack.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Control {
    pub t: Num,
    pub kind: String,
    #[serde(default)]
    pub seq: i64,
}

/// An agent's /esc answer as (the presses of Esc, how many of them were the second of two within half a second: Esc
/// twice); None when the agent cannot hear keys. An error for numbers that are none.
pub fn esc_counts(answer: &Json) -> Result<Option<(i64, i64)>, String> {
    let Some(n) = answer.get("escapes").filter(|n| !n.is_null()) else { return Ok(None) };
    let twice = answer.get("twice").filter(|v| py::truthy(v)).map_or(Ok(0), py::int_of)?;
    Ok(Some((py::int_of(n)?, twice)))
}

/// An agent's /element answer (from AT-SPI on Linux, from Accessibility on a Mac) as the controls at the point, the
/// deepest first, up to their window.
pub fn element_path(answer: &Json) -> Result<Vec<Element>, String> {
    let path = answer.get("path").filter(|p| py::truthy(p));
    let Some(path) = path else { return Ok(Vec::new()) };
    let items = path.as_array().ok_or_else(|| format!("a path that is no list: {}", py::repr(path)))?;
    items.iter().map(|item| match item.as_array().map(Vec::as_slice) {
        Some([role, name]) => Ok(Element { role: py::str_of(role), label: py::str_of(name), ..Element::default() }),
        _ => Err(format!("a control on the path that is no (role, name): {}", py::repr(item))),
    }).collect()
}

/// An agent's /user answer as (how many times the user's hand moved, how many of those were a click, a scroll or a
/// key press: taking over). An agent that does not tell them apart counts every move as one.
pub fn hand_counts(answer: &Json) -> Result<(i64, i64), String> {
    let moves = py::int_of(answer.get("moves").ok_or("an answer without moves")?)?;
    let presses = answer.get("presses").map_or(Ok(moves), py::int_of)?;
    Ok((moves, presses))
}

/// The user clicked candidate `index` (1-based) in the overlay.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub t: Num,
    pub index: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observed {
    pub t: Num,
    pub request: String,
    pub observation: Option<Observation>,
    /// why there is no observation: the screen could not be read
    #[serde(default)]
    pub error: String,
}

/// The reply to a plan is still being written: it has as long as it keeps coming.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Coming {
    pub t: Num,
    pub request: String,
}

/// The reply to a plan has begun writing: the first piece of its words or of a call has come (what the model thinks is
/// neither). A runtime whose replies come in pieces tells it, once a reply. This protocol's alone: Python's has none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Began {
    pub t: Num,
    pub request: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Planned {
    pub t: Num,
    pub request: String,
    #[serde(default)]
    pub decision: Option<Decision>,
    /// why there is none: one of lexicon's troubles, or another error as it came
    #[serde(default)]
    pub error: String,
}

/// How likely the probed step is still wanted once the user finishes speaking.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probed {
    pub t: Num,
    pub request: String,
    #[serde(default)]
    pub p: Num,
    #[serde(default)]
    pub error: String,
}

/// What a second look found of a task the model called done: done, or what on the screen goes against it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DoneChecked {
    pub t: Num,
    pub request: String,
    #[serde(default = "yes")]
    pub done: bool,
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    pub error: String,
}

fn yes() -> bool {
    true
}

/// Whether the user's words said yes to the step put to them (CheckYes).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YesChecked {
    pub t: Num,
    pub request: String,
    #[serde(default)]
    pub yes: bool,
    #[serde(default)]
    pub error: String,
}

/// Whether the words heard were said to somebody else (CheckTalk).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TalkChecked {
    pub t: Num,
    pub request: String,
    #[serde(default)]
    pub talk: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Executed {
    pub t: Num,
    pub action_id: String,
    /// one of EXEC_STATUSES
    #[serde(deserialize_with = "exec_status")]
    pub status: String,
    #[serde(default)]
    pub reason: String,
    /// The screen once the action took effect, before it came to rest: the next plan may start from it. A Settled
    /// for the same action follows, once the screen has come to rest.
    #[serde(default)]
    pub look: Option<Observation>,
}

/// The screen came to rest after an action whose Executed carried a look: whether it moved on from the look.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settled {
    pub t: Num,
    pub action_id: String,
    pub moved: bool,
}

/// Focus moved for a reason other than our own action. The executor suppresses changes that fall inside its own
/// action's execution.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FocusChanged {
    pub t: Num,
    pub app: String,
    pub window: String,
}

/// The model endpoint or the Mac bridge went down or came back. A bridge that comes back carries the lease the Mac
/// side minted for it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub t: Num,
    /// model | bridge
    pub name: String,
    pub up: bool,
    #[serde(default)]
    pub lease: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timer {
    pub t: Num,
    pub timer: String,
}

// ------------------------------------------------------------------- effects

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observe {
    pub request: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub request: String,
    pub version: i64,
    /// the user's utterances, those typed marked so
    pub transcript: Vec<Words>,
    pub observation: Observation,
    #[serde(default)]
    pub history: Vec<Record>,
    /// the last transcript entry is still being spoken
    #[serde(default)]
    pub partial: bool,
    /// how many utterances the session heard before the transcript's first: each utterance's number, so a planner
    /// tells a new one from more of the one before
    #[serde(default)]
    pub first: i64,
    /// what a second look found against the task the model last called done
    #[serde(default)]
    pub unfinished: String,
    /// how long before the screenshot the user's request and the screenshot before it were: the runtime's, as its clock
    /// has them (the trace keeps the times they are worked out from)
    #[serde(skip)]
    pub since: Since,
}

/// Seconds from the user's latest words for the request, and from the screenshot before this one that the model has,
/// to a plan's screenshot: None where there is none, or where the screenshot was taken before the words.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Since {
    pub request: Option<f64>,
    pub screenshot: Option<f64>,
}

/// Before a step planned from unfinished speech runs: how likely is it that the user, once finished, still wants it?
/// Asked with what has been said so far.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    pub request: String,
    pub version: i64,
    pub transcript: Vec<Words>,
    /// the last transcript entry is still being spoken
    pub partial: bool,
    pub observation: Observation,
    pub history: Vec<Record>,
    pub step: Step,
}

/// Before the model's word that the task is done goes to the user: a request of its own, with nothing of the
/// conversation, reads the user's words and the screen as it is (the planner's CHECK_QUESTION).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckDone {
    pub request: String,
    pub transcript: Vec<Words>,
    pub observation: Observation,
    /// the model's last words
    #[serde(default)]
    pub reply: String,
    /// it ended with words to the user, not done
    #[serde(default)]
    pub in_words: bool,
}

/// The user's words after a step was put to them for their yes: a request of its own, with nothing of the
/// conversation, reads whether they say yes to that step (the planner's YES_QUESTION).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckYes {
    pub request: String,
    /// why the step was put to them (judge's safety's reason)
    pub act: String,
    /// the step in the model's words
    pub step: String,
    /// what they were asked, as they saw it
    pub asked: String,
    /// what the user said
    pub answer: String,
}

/// Words an open microphone heard with nothing going on: a request of its own reads whether they were said to
/// somebody else (the planner's TALK_QUESTION).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckTalk {
    pub request: String,
    pub words: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelPlan {
    pub request: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dispatch {
    pub action: Action,
}

/// Executor gate state, sent over the local high-priority channel.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    pub session: String,
    pub lease: i64,
    pub version: i64,
    /// local controls the core has seen
    #[serde(default)]
    pub controls: i64,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub cancelled: bool,
}

/// The overlay's status lines. The core shows only these; each is the line's English, which the edge that shows it
/// puts in the user's language (lang's tr) and sends with this id as it is (the agent's state reads the id).
pub struct Overlay;

impl Overlay {
    pub const LISTENING: &'static str = "Listening";
    pub const ACTING: &'static str = "Acting";
    pub const CHOOSING: &'static str = "Choose";
    pub const DONE: &'static str = "Done";
    pub const PAUSED: &'static str = "Paused";
    pub const HALTED: &'static str = "All paused";
    pub const RESUMED: &'static str = "Resumed";
    pub const STOPPED: &'static str = "Stopped";
    pub const STUCK: &'static str = "Stuck";
    pub const OFFLINE: &'static str = "Offline, waiting to reconnect";
    pub const ONLINE: &'static str = "Back online";
}

pub const SHOW_STATUSES: &[&str] = &["Thinking", Overlay::LISTENING, Overlay::ACTING, Overlay::CHOOSING, Overlay::DONE,
    Overlay::PAUSED, Overlay::HALTED, Overlay::RESUMED, Overlay::STOPPED, Overlay::STUCK, Overlay::OFFLINE,
    Overlay::ONLINE];
/// A note's tone, for its colour and icon: how to, done, under way, went wrong.
pub const TONES: &[&str] = &["tip", "ok", "wait", "error"];

/// An overlay status, checked.
fn show_status<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let status = String::deserialize(d)?;
    if !SHOW_STATUSES.contains(&status.as_str()) {
        return Err(de::Error::custom(format!("unknown overlay status {}", py::repr_str(&status))));
    }
    Ok(status)
}

/// Overlay content: status, the target about to be acted on, candidates.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Show {
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub meta: Option<Value>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub ask: Option<Value>,
    /// one of SHOW_STATUSES
    #[serde(deserialize_with = "show_status")]
    pub status: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub frame: Option<Rect>,
    #[serde(default)]
    pub candidates: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Say {
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartTimer {
    pub timer: String,
    pub at: Num,
}

/// A plan's reply is a long one (the core's keep_long): the user is shown it being written. Words heard meanwhile wait
/// for it, but while it has only thought, where the runtime tells when a reply begins writing (Began): they start its
/// step again.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Long {
    pub request: String,
}

/// A plan reply the core acted on (its step sent, judged or kept for later, or its answer given). The planner keeps
/// that turn in its conversation; replies the core drops, holds or overtakes leave none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Accepted {
    pub request: String,
}

/// Bookkeeping for the runtime: a model reply the core threw away (Python's Drop, the name on the wire).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dropped {
    pub request: String,
    pub reason: String,
}

// ---------------------------------------------------------------------- wire

/// A kind of message: its kinds by the names the wire's "type" gives them, in Python's order (EVENTS, EFFECTS).
macro_rules! messages {
    ($(#[$doc:meta])* $kind:ident { $($name:ident($ty:ident)),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq)]
        pub enum $kind {
            $($name($ty)),*
        }

        impl $kind {
            /// Each kind's name, as the wire's "type" writes it, in Python's order.
            pub const NAMES: &'static [&'static str] = &[$(stringify!($name)),*];

            pub fn name(&self) -> &'static str {
                match self {
                    $($kind::$name(_) => stringify!($name)),*
                }
            }

            /// Its JSON form: Python's to_wire, its fields in their order, then "type".
            pub fn to_wire(&self) -> Value {
                let fields = match self {
                    $($kind::$name(m) => serde_json::to_value(m)),*
                };
                typed(self.name(), fields.unwrap_or_default())
            }

            /// One from its JSON form (Python's from_wire): a type of another kind, or a field the type does not
            /// have, is an error.
            pub fn from_wire(v: &Value) -> Result<$kind, String> {
                let (name, fields) = untyped(v)?;
                match name.as_str() {
                    $(stringify!($name) => serde_json::from_value::<$ty>(fields).map($kind::$name)
                        .map_err(|e| format!("{name}: {e}")),)*
                    _ => Err(format!("not a message of this kind: {}", py::repr_str(&name))),
                }
            }

            /// One line on the wire: json.dumps(to_wire(m), ensure_ascii=False).
            pub fn encode(&self) -> String {
                json::dumps(&self.to_wire(), json::WIRE)
            }

            pub fn decode(line: &str) -> Result<$kind, String> {
                $kind::from_wire(&serde_json::from_str(line).map_err(|e| e.to_string())?)
            }
        }

        $(impl From<$ty> for $kind {
            fn from(m: $ty) -> $kind {
                $kind::$name(m)
            }
        })*
    };
}

messages!(
    /// What goes into the core.
    Event {
        Start(Start), Speech(Speech), Typed(Typed), Control(Control), Choice(Choice), Observed(Observed),
        Coming(Coming), Began(Began), Planned(Planned), Probed(Probed), DoneChecked(DoneChecked),
        YesChecked(YesChecked), TalkChecked(TalkChecked), Executed(Executed), Settled(Settled),
        FocusChanged(FocusChanged), Link(Link), Timer(Timer),
    }
);

messages!(
    /// What comes out of the core.
    Effect {
        Observe(Observe), Plan(Plan), Probe(Probe), CheckDone(CheckDone), CheckYes(CheckYes), CheckTalk(CheckTalk),
        CancelPlan(CancelPlan), Dispatch(Dispatch), Gate(Gate), Show(Show), Say(Say), StartTimer(StartTimer),
        Long(Long), Accepted(Accepted), Drop(Dropped),
    }
);

/// Any message, an event or an effect, read by its type.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Event(Event),
    Effect(Effect),
}

impl Message {
    pub fn name(&self) -> &'static str {
        match self {
            Message::Event(e) => e.name(),
            Message::Effect(e) => e.name(),
        }
    }

    pub fn to_wire(&self) -> Value {
        match self {
            Message::Event(e) => e.to_wire(),
            Message::Effect(e) => e.to_wire(),
        }
    }

    /// Python's from_wire: whichever message the type names.
    pub fn from_wire(v: &Value) -> Result<Message, String> {
        let name = v.get("type").and_then(Value::as_str).unwrap_or_default();
        if Effect::NAMES.contains(&name) {
            return Effect::from_wire(v).map(Message::Effect);
        }
        Event::from_wire(v).map(Message::Event)
    }

    pub fn encode(&self) -> String {
        json::dumps(&self.to_wire(), json::WIRE)
    }

    pub fn decode(line: &str) -> Result<Message, String> {
        Message::from_wire(&serde_json::from_str(line).map_err(|e| e.to_string())?)
    }
}

impl From<Event> for Message {
    fn from(e: Event) -> Message {
        Message::Event(e)
    }
}

impl From<Effect> for Message {
    fn from(e: Effect) -> Message {
        Message::Effect(e)
    }
}

/// A message's fields with its type written after them.
fn typed(name: &str, fields: Value) -> Value {
    let mut out = match fields {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    out.insert("type".into(), Value::from(name));
    Value::Object(out)
}

/// A message's type and the fields beside it.
fn untyped(v: &Value) -> Result<(String, Value), String> {
    let mut fields = v.as_object().cloned().ok_or("a message that is no JSON object")?;
    match fields.shift_remove("type") {
        Some(Value::String(name)) => Ok((name, Value::Object(fields))),
        _ => Err("a message without its type".into()),
    }
}
