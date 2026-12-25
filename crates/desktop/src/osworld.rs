//! The Ubuntu desktop of an OSWorld guest, reached through its server: where runs and benchmarks are made.
//!
//! The server (port 5000 in the guest, forwarded to this machine) returns screenshots and runs commands. Window
//! information comes from wmctrl and xprop, actions from pyautogui, run in the guest exactly as OSWorld's own agents
//! run them. Text that is not plain ASCII goes through the clipboard, because pyautogui only types keys it can name.
//! With the resident agent (client/linux/agent.py) the same picture and window list come back in one call, actions run
//! without starting a Python, and with `settle` an action returns once the screen has changed and come to rest
//! instead of after a fixed pause.

use crate::drive::{done, failed, unbase64, Desktop, Notes, Outcome, Trouble};
use crate::link::Link;
use kalino_agent_core::wire::{self, Json};
use kalino_base::frames::picture_size;
use kalino_base::protocol::{element_path, esc_counts, hand_counts, step_parts, Action, Element, Num, Observation, Rect,
                            Screen, Window};
use kalino_base::{json as pyjson, keys, py};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

pub const PRELUDE: &str = "import pyautogui, time\npyautogui.FAILSAFE = False\n";
/// pyautogui's names for the keys it calls otherwise than the core does (base's keys).
pub const KEY_NAMES: &[(&str, &str)] = &[("cmd", "win"), ("super", "win"), ("menu", "apps")];
/// How long reading the controls under a point may take.
const LOOKUP_WITHIN: Duration = Duration::from_secs(5);
/// How long the agent may hold a question about the user's hand (it answers within 20 s).
const HAND_WITHIN: Duration = Duration::from_secs(60);

/// One spelling for a window id: xprop writes 0x2a00003, wmctrl 0x02a00003; "" for none.
pub fn hex(wid: &str) -> String {
    let t = wid.trim();
    let digits = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t).replace('_', "");
    match u64::from_str_radix(&digits, 16) {
        Ok(n) if n != 0 => format!("0x{n:08x}"),
        _ => String::new(),
    }
}

/// A number as Python's float() reads a value.
fn float_of(v: &Value) -> Result<f64, Trouble> {
    match v {
        Value::Bool(b) => Ok(*b as u8 as f64),
        other => wire::number(Some(other)).ok_or_else(|| Trouble::Value(format!("float() of {}", py::repr(other)))),
    }
}

/// A float as Python writes it in code (repr).
fn float_text(x: f64) -> String {
    match x {
        x if x.is_nan() => "nan".into(),
        x if x.is_infinite() => if x > 0.0 { "inf" } else { "-inf" }.into(),
        x => pyjson::float(x),
    }
}

fn int_of(v: Option<&Value>, name: &str) -> Result<i64, Trouble> {
    py::int_of(v.ok_or_else(|| Trouble::Missing(format!("no {name}")))?).map_err(Trouble::Value)
}

/// A window as wmctrl -lxG lists it: the class is "instance.Class", the app is the class.
fn window(wid: &str, class: &str, title: &str, at: [&Value; 4]) -> Result<Window, Trouble> {
    let app = class.rsplit('.').next().unwrap_or(class);
    let n = |v: &Value| -> Result<Num, Trouble> {
        match v {
            Value::String(s) => s.trim().parse::<f64>().map(Num::Float)
                .map_err(|_| Trouble::Value(format!("not a number: {s:?}"))),
            other => float_of(other).map(Num::Float),
        }
    };
    Ok(Window { id: hex(wid), app: app.into(), title: title.into(),
                frame: Rect { x: n(at[0])?, y: n(at[1])?, w: n(at[2])?, h: n(at[3])? }, ..Window::default() })
}

/// Words split on runs of white space as Python's str.split(None, most) splits them: the rest of the line, as it is,
/// the last of them once `most` splits are made.
fn split_words(line: &str, most: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() {
        if out.len() == most {
            out.push(rest);
            break;
        }
        match rest.find(char::is_whitespace) {
            Some(end) => {
                out.push(&rest[..end]);
                rest = rest[end..].trim_start();
            }
            None => {
                out.push(rest);
                break;
            }
        }
    }
    out
}

/// The focused window xprop names, "" for none.
fn active(xprop: &str) -> String {
    xprop.split("window id # ").nth(1).map_or(String::new(), |rest| {
        let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if id.len() > 2 && id[..2].eq_ignore_ascii_case("0x") && id[2..].chars().all(|c| c.is_ascii_hexdigit()) {
            hex(&id)
        } else {
            String::new()
        }
    })
}

/// A key's name as pyautogui knows it.
pub fn key(name: &str) -> String {
    let k = keys::names(name).concat();
    let k = if k.is_empty() { name.trim().to_lowercase() } else { k };
    KEY_NAMES.iter().find(|(core, _)| *core == k).map_or(k.clone(), |(_, theirs)| theirs.to_string())
}

/// The pyautogui code that runs an action in the guest; None for a kind this desktop does not do. `typing_agent`: the
/// guest's agent types text its own way (its type_text).
pub fn code(kind: &str, g: &Json, typing_agent: bool) -> Result<Option<String>, Trouble> {
    if kind == "seq" {                                    // several steps of one reply, one after another
        let mut parts = String::new();
        for (kind, args) in step_parts(kind, g) {
            if kind == "wait" {
                let seconds = args.get("seconds").map_or(Ok(0.0), float_of)?;
                parts += &format!("import time\ntime.sleep({})\n", float_text(seconds));
                continue;
            }
            match code(&kind, &args, typing_agent)? {
                Some(c) => parts += &c,
                None => return Ok(None),
            }
        }
        return Ok((!parts.is_empty()).then_some(parts));
    }
    let held: Vec<String> = g.get("hold").map_or(String::new(), py::str_of).split('+').filter(|k| !k.is_empty()).map(key)
        .collect();
    let down: String = held.iter().map(|k| format!("pyautogui.keyDown({})\n", py::repr_str(k))).collect();
    let up: String = held.iter().rev().map(|k| format!("pyautogui.keyUp({})\n", py::repr_str(k))).collect();
    let point = g.contains_key("x") && g.contains_key("y");
    let at = if point { format!("{}, {}, ", int_of(g.get("x"), "x")?, int_of(g.get("y"), "y")?) } else { String::new() };
    let to = || -> Result<String, Trouble> { Ok(format!("{}, {}", int_of(g.get("x"), "x")?, int_of(g.get("y"), "y")?)) };
    Ok(Some(match kind {
        "click" => {
            // pyautogui.click sleeps its interval after every click, the last one too: one call per click, and the
            // pause between clicks only
            let button = g.get("button").map_or("left".to_string(), py::str_of);
            let one = format!("pyautogui.click({at}button={})\n", py::repr_str(&button));
            let count = g.get("count").map_or(Ok(1), |c| py::int_of(c).map_err(Trouble::Value))?;
            down + &one + &format!("import time\ntime.sleep(0.08)\n{one}").repeat((count - 1).max(0) as usize) + &up
        }
        "mouse_down" | "mouse_up" => {
            let moved = if point { format!("pyautogui.moveTo({})\n", at.trim_end_matches([',', ' '])) } else { String::new() };
            moved + &format!("pyautogui.{}(button='left')\n", if kind == "mouse_down" { "mouseDown" } else { "mouseUp" })
        }
        "key_down" | "key_up" => {
            let k = key(&py::str_of(g.get("key").ok_or_else(|| Trouble::Missing("no key".into()))?));
            format!("pyautogui.{}({})\n", if kind == "key_down" { "keyDown" } else { "keyUp" }, py::repr_str(&k))
        }
        "move" => format!("pyautogui.moveTo({}, duration=0.2)\n", to()?),
        "drag" => format!("pyautogui.dragTo({}, duration=0.5, button='left')\n", to()?),
        "keys" => {
            let combo = py::str_of(g.get("combo").ok_or_else(|| Trouble::Missing("no combo".into()))?);
            let named: Vec<String> = combo.split('+').filter(|k| !k.is_empty()).map(key).collect();
            if named.is_empty() {
                return Ok(None);
            }
            format!("pyautogui.hotkey(*{})\n", py::repr_list(&named))
        }
        "type" => {
            let text = py::str_of(g.get("text").ok_or_else(|| Trouble::Missing("no text".into()))?);
            if typing_agent {                             // the agent knows how its input types (its type_text)
                format!("type_text({})\n", py::repr_str(&text))
            } else if text.is_ascii() {
                // pyautogui types '<' as '>' here: it holds shift over the key X names "less", which this keymap shifts
                // to '>'. Every other printable ASCII character comes out as given; '<' goes as shift+comma.
                let mut lines = String::new();
                for (k, piece) in text.split('<').enumerate() {
                    if k > 0 {
                        lines += "pyautogui.hotkey('shift', ',')\n";
                    }
                    if !piece.is_empty() {
                        lines += &format!("pyautogui.typewrite({})\n", py::repr_str(piece));
                    }
                }
                if lines.is_empty() { "pyautogui.typewrite('')\n".to_string() } else { lines }
            } else {
                format!("import pyperclip\npyperclip.copy({})\npyautogui.hotkey('ctrl', 'v')\n", py::repr_str(&text))
            }
        }
        "scroll" => {
            let moved = if point { format!("pyautogui.moveTo({})\n", to()?) } else { String::new() };
            let axis = if g.get("axis") == Some(&json!("h")) { "hscroll" } else { "scroll" };
            down + &moved + &format!("pyautogui.{axis}({})\n", int_of(g.get("amount"), "amount")?) + &up
        }
        _ => return Ok(None),
    }))
}

/// How the core reaches an OSWorld guest.
#[derive(Clone, Debug)]
pub struct Options {
    /// Let the screen redraw for this long before the core looks again.
    pub after: Duration,
    pub timeout: Duration,
    /// client/linux/agent.py in the guest: actions without starting a Python each time ("" for none).
    pub agent: String,
    /// The text of the file the agent was started with (--token-file), if any.
    pub agent_token: String,
    /// Instead of `after`: the agent waits for the screen to change and come to rest.
    pub settle: bool,
    /// The agent sends the screen as JPEG, not PNG.
    pub jpeg: bool,
    /// The agent shrinks the picture to this width (0: as it is).
    pub width: u32,
}

impl Default for Options {
    fn default() -> Options {
        Options { after: Duration::from_millis(500), timeout: Duration::from_secs(60), agent: String::new(),
                  agent_token: String::new(), settle: false, jpeg: false, width: 0 }
    }
}

pub struct OSWorldDesktop {
    server: Link,
    agent: Option<Link>,
    shots: PathBuf,
    after: Duration,
    timeout: Duration,
    settle: bool,
    jpeg: bool,
    width: u32,
    waits: Notes,                // with settle: per action, how long it waited, whether the screen changed, how many
    //                              times the agent grabbed the screen meanwhile, and for a look how long reading it took
    rests: Notes,                // with look: per look, the agent's answer once the screen had come to rest
    lookups: Mutex<Vec<Value>>,  // per click, how long reading the objects under it took (ms; null without AT-SPI)
}

impl OSWorldDesktop {
    pub fn new(url: &str, shots: &Path, o: Options) -> std::io::Result<OSWorldDesktop> {
        std::fs::create_dir_all(shots)?;
        let agent = o.agent.trim_end_matches('/');
        let has = !agent.is_empty();
        Ok(OSWorldDesktop { server: Link::new(url.trim_end_matches('/'), 80, "", o.timeout),
                            agent: has.then(|| Link::new(agent, 80, &o.agent_token, o.timeout)), shots: shots.into(),
                            after: o.after, timeout: o.timeout, settle: o.settle && has, jpeg: o.jpeg && has,
                            width: if has { o.width } else { 0 }, waits: Notes::default(), rests: Notes::default(),
                            lookups: Mutex::new(Vec::new()) })
    }

    /// A GET to the guest's agent (a POST when there is a body): its answer.
    fn ask_agent(&self, path: &str, body: Option<&Value>, within: Duration) -> Result<Json, Trouble> {
        let agent = self.agent.as_ref().ok_or_else(|| Trouble::Answer("no agent in the guest".into()))?;
        Ok(agent.once(if body.is_some() { "POST" } else { "GET" }, path, body, within)?.json()?)
    }

    fn post(&self, path: &str, body: &Value) -> Result<Json, Trouble> {
        Ok(self.server.once("POST", path, Some(body), self.timeout)?.json()?)
    }

    /// What a shell command printed, and its errors after.
    pub fn shell(&self, command: &str) -> Result<String, Trouble> {
        let d = self.post("/execute", &json!({"command": command, "shell": true}))?;
        Ok(said(&d))
    }

    /// Python code run in the guest after PRELUDE: its exit code, and what it printed.
    pub fn python(&self, code: &str) -> Result<(i64, String), Trouble> {
        let d = self.post("/execute", &json!({"command": ["python3", "-c", format!("{PRELUDE}{code}")], "shell": false}))?;
        let rc = d.get("returncode").map_or(Ok(1), py::int_of).map_err(Trouble::Value)?;
        Ok((rc, said(&d).trim().to_string()))
    }

    pub fn screenshot(&self) -> Result<Vec<u8>, Trouble> {
        Ok(self.server.once("GET", "/screenshot", None, self.timeout)?.body)
    }

    fn code(&self, a: &Action) -> Result<Option<String>, Trouble> {
        code(&a.kind, &a.args, self.agent.is_some())
    }

    /// An observation from the agent's reading of the screen (/observe, or the look after an action).
    fn reading(&self, obs_id: &str, t: f64, d: &Json) -> Result<Observation, Trouble> {
        let field = |v: &Value, k: &str| v.get(k).cloned().ok_or_else(|| Trouble::Missing(format!("a window without {k}")));
        let mut windows = Vec::new();
        for v in d.get("windows").and_then(Value::as_array).ok_or_else(|| Trouble::Missing("no windows".into()))? {
            let (x, y, w, h) = (field(v, "x")?, field(v, "y")?, field(v, "w")?, field(v, "h")?);
            windows.push(window(&py::str_of(&field(v, "id")?), &py::str_of(&field(v, "class")?),
                                &py::str_of(&field(v, "title")?), [&x, &y, &w, &h])?);
        }
        let focused = d.get("focused").filter(|f| py::truthy(f)).map_or("0".to_string(), py::str_of);
        let text = |k: &str| d.get(k).map(py::str_of).ok_or_else(|| Trouble::Missing(format!("a reading without {k}")));
        let picture = unbase64(d.get("image").and_then(Value::as_str).unwrap_or(""))?;
        self.observation(obs_id, t, picture, hex(&focused), windows, &text("clock")?, &text("tz")?, d.get("screen"))
    }

    /// The observation, its screen the size the agent reports (the picture may be shrunk), else the picture's.
    #[allow(clippy::too_many_arguments)]
    fn observation(&self, obs_id: &str, t: f64, picture: Vec<u8>, focused: String, mut windows: Vec<Window>, clock: &str,
                   tz: &str, screen: Option<&Value>) -> Result<Observation, Trouble> {
        let path = self.shots.join(format!("{obs_id}{}", if picture.starts_with(&[0xFF, 0xD8]) { ".jpg" } else { ".png" }));
        std::fs::write(&path, &picture)?;
        let (w, h) = match screen.filter(|s| py::truthy(s)).and_then(Value::as_array) {
            Some(s) if s.len() == 2 => (float_of(&s[0])?, float_of(&s[1])?),
            _ => {
                let (w, h) = picture_size(&picture).map_err(Trouble::Picture)?;
                (w as f64, h as f64)
            }
        };
        let front = windows.iter().find(|w| w.id == focused).map_or(String::new(), |w| w.app.clone());
        windows.sort_by_key(|w| w.id != focused);
        Ok(Observation { obs_id: obs_id.into(), t: Num::Float(t), clock: clock.trim().into(), tz: tz.trim().into(),
                         frontmost: front, focused, windows, elements: vec![],
                         screen: Screen { width: Num::Float(w), height: Num::Float(h), scale: Num::Float(1.0),
                                          origin: "top-left".into() },
                         image: path.display().to_string() })
    }

    fn agent_run(&self, code: &str, how: Json) -> Result<Outcome, Trouble> {
        let mut body = json!({"code": code}).as_object().cloned().unwrap_or_default();
        let waited = !how.is_empty();
        body.extend(how);
        let d = self.ask_agent("/run", Some(&Value::Object(body)), self.timeout)?;
        if !d.get("ok").map_or(false, py::truthy) {
            return Ok(failed(&d.get("error").map_or(String::new(), py::str_of)));
        }
        if waited {
            self.waits.note(&waits(&d, None));
        }
        Ok(done())
    }
}

/// What a command printed: its output, then its errors.
fn said(d: &Json) -> String {
    let text = |k: &str| d.get(k).filter(|v| py::truthy(v)).map_or(String::new(), py::str_of);
    text("output") + &text("error")
}

/// What an action's answer says of the wait after it.
fn waits(d: &Json, look: Option<&Json>) -> Json {
    let mut w = json!({"waited": d.get("waited").map_or(Ok(0.0), float_of).unwrap_or(0.0),
                       "changed": d.get("changed").map_or(false, py::truthy),
                       "grabs": d.get("grabs").cloned().unwrap_or(Value::Null)});
    if let Some(look) = look {
        w["ms"] = look.get("ms").cloned().unwrap_or(Value::Null);
        if let Some(Value::Object(phases)) = d.get("phases") {
            for (k, v) in phases {
                w[k] = v.clone();
            }
        }
    }
    w.as_object().cloned().unwrap_or_default()
}

impl Desktop for OSWorldDesktop {
    fn observe(&self, obs_id: &str, t: f64) -> Result<Observation, Trouble> {
        if self.agent.is_some() {
            let mut how = Vec::new();
            if self.jpeg {
                how.push("format=jpeg".to_string());
            }
            if self.width > 0 {
                how.push(format!("width={}", self.width));
            }
            let path = if how.is_empty() { "/observe".to_string() } else { format!("/observe?{}", how.join("&")) };
            return self.reading(obs_id, t, &self.ask_agent(&path, None, self.timeout)?);
        }
        let png = self.screenshot()?;
        let out = self.shell("xprop -root _NET_ACTIVE_WINDOW; echo ---; wmctrl -lxG; echo ---; date -Iseconds; \
                              cat /etc/timezone")?;
        let mut sections: Vec<&str> = out.split("---\n").collect();
        sections.resize(sections.len().max(3), "");
        let (xprop, listing, rest) = (sections[0], sections[1], sections[2]);
        let mut windows = Vec::new();
        for row in listing.lines() {
            let f = split_words(row, 8);
            if f.len() < 8 || !f[0].starts_with("0x") {
                continue;
            }
            let at = [json!(f[2]), json!(f[3]), json!(f[4]), json!(f[5])];
            windows.push(window(f[0], f[6], f.get(8).copied().unwrap_or(""), [&at[0], &at[1], &at[2], &at[3]])?);
        }
        let mut lines: Vec<&str> = rest.trim().lines().collect();
        lines.resize(lines.len().max(2), "");
        self.observation(obs_id, t, png, active(xprop), windows, lines[0], lines[1], None)
    }

    fn focused_id(&self) -> Result<String, Trouble> {
        Ok(self.focused()?.0)
    }

    fn focused(&self) -> Result<(String, String), Trouble> {
        if self.agent.is_some() {
            let d = self.ask_agent("/focus", None, self.timeout)?;
            let w = d.get("window").ok_or_else(|| Trouble::Answer("a focus without its window".into()))?;
            let app = d.get("app").and_then(Value::as_str).unwrap_or("").to_string();
            return Ok((hex(&if py::truthy(w) { py::str_of(w) } else { "0".into() }), app));
        }
        Ok((active(&self.shell("xprop -root _NET_ACTIVE_WINDOW")?), String::new()))
    }

    /// Runs one action and, with `rest`, waits for the screen to come to rest.
    fn execute(&self, a: &Action, rest: bool) -> Result<Outcome, Trouble> {
        if a.kind == "wait" {
            let seconds = a.args.get("seconds").map_or(Ok(1.0), float_of)?;
            if self.settle {                     // "wait for the change to happen": over as soon as the screen changes
                return self.agent_run("", json!({"watch": seconds}).as_object().cloned().unwrap_or_default());
            }
            // As Python's time.sleep refuses them (a NaN made Duration panic); a longer wait than an hour is an hour.
            if seconds.is_nan() {
                return Err(Trouble::Value("Invalid value NaN (not a number)".into()));
            }
            if seconds < 0.0 {
                return Err(Trouble::Value("sleep length must be non-negative".into()));
            }
            std::thread::sleep(Duration::from_secs_f64(seconds.min(3600.0)));
            return Ok(done());
        }
        let Some(code) = self.code(a)? else {
            return Ok(failed(&format!("this desktop does not support {}", a.kind)));
        };
        if self.settle {
            return self.agent_run(&code, json!({"settle": rest}).as_object().cloned().unwrap_or_default());
        }
        if self.agent.is_some() {
            let outcome = self.agent_run(&code, Json::new())?;
            if outcome.0 != "done" {
                return Ok(outcome);
            }
        } else {
            let (rc, out) = self.python(&code)?;
            if rc != 0 {
                return Ok(failed(&out));
            }
        }
        if rest {
            std::thread::sleep(self.after);
        }
        Ok(done())
    }

    fn serves(&self, name: &str) -> bool {
        ["execute_look", "settled", "elements_at", "user_hand", "user_escapes"].contains(&name)
    }

    /// Runs one action and looks at the screen as soon as it has taken effect, before it has come to rest (settled()
    /// then says whether it moved on from that look). A wait, or a desktop without the agent's settle, runs as
    /// execute() runs it, with no look.
    fn execute_look(&self, a: &Action, obs_id: &str, t: f64) -> Result<(Outcome, Option<Observation>), Trouble> {
        if a.kind == "wait" || !self.settle {
            return Ok((self.execute(a, true)?, None));
        }
        let Some(code) = self.code(a)? else {
            return Ok((failed(&format!("this desktop does not support {}", a.kind)), None));
        };
        let mut body = json!({"code": code, "look": true});
        if self.jpeg {
            body["format"] = json!("jpeg");
        }
        if self.width > 0 {
            body["width"] = json!(self.width);
        }
        let d = self.ask_agent("/run", Some(&body), self.timeout)?;
        if !d.get("ok").map_or(false, py::truthy) {
            return Ok((failed(&d.get("error").map_or(String::new(), py::str_of)), None));
        }
        let look = d.get("look").and_then(Value::as_object).cloned()
            .ok_or_else(|| Trouble::Answer("an action's answer without its look".into()))?;
        self.waits.note(&waits(&d, Some(&look)));
        Ok((done(), Some(self.reading(obs_id, t, &look)?)))
    }

    /// Once the screen has come to rest after the last look: whether it moved on from what the look showed.
    fn settled(&self) -> Result<bool, Trouble> {
        let d = self.ask_agent("/settled", None, self.timeout)?;
        let rest: Json = ["moved", "waited", "changed", "grabs"].iter()
            .map(|k| (k.to_string(), d.get(*k).cloned().unwrap_or(Value::Null))).collect();
        self.rests.note(&rest);
        Ok(d.get("moved").map_or(true, py::truthy))
    }

    /// The accessible objects at a point of the screen, the deepest first, up to its window, as the agent reads them
    /// from AT-SPI; none without the agent, or on a desktop without AT-SPI.
    fn elements_at(&self, x: f64, y: f64) -> Result<Vec<Element>, Trouble> {
        if self.agent.is_none() {
            return Ok(Vec::new());
        }
        let d = self.ask_agent(&format!("/element?x={}&y={}", x as i64, y as i64), None, LOOKUP_WITHIN)?;
        self.lookups.lock().unwrap().push(d.get("ms").cloned().unwrap_or(Value::Null));
        element_path(&d).map_err(Trouble::Answer)
    }

    /// How many times the user has moved the pointer, as the agent counts them between actions, and how many of those
    /// took over (this agent counts every move): answered once the first is more than `after` (at once for -1), or
    /// when the agent's 20 s wait is over. None without the agent.
    fn user_hand(&self, after: i64) -> Result<Option<(i64, i64)>, Trouble> {
        if self.agent.is_none() {
            return Ok(None);
        }
        let d = self.ask_agent(&format!("/user?after={after}"), None, HAND_WITHIN)?;
        Ok(Some(hand_counts(&d).map_err(Trouble::Answer)?))
    }

    /// How many times the user has pressed Esc, as the agent hears them (its own presses left out), and how many of
    /// those presses were the second of two in quick succession (Esc twice): answered once the presses are more than
    /// `after` (at once for -1), or when the agent's 20 s wait is over. None without the agent, or when it cannot hear
    /// keys.
    fn user_escapes(&self, after: i64) -> Result<Option<(i64, i64)>, Trouble> {
        if self.agent.is_none() {
            return Ok(None);
        }
        let d = self.ask_agent(&format!("/esc?after={after}"), None, HAND_WITHIN)?;
        esc_counts(&d).map_err(Trouble::Answer)
    }

    fn waits(&self) -> Vec<Json> {
        self.waits.all()
    }

    fn rests(&self) -> Vec<Json> {
        self.rests.all()
    }

    fn lookups(&self) -> Vec<Value> {
        self.lookups.lock().unwrap().clone()
    }
}
