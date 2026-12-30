//! A computer reached through its kalino-agent (client/mac, client/win, client/linux), whichever system it runs: what
//! the agent serves (/health's routes) and what it says of its platform are all the core knows of that.
//!
//! The agent answers in the shapes crates/agent's API gives: /observe gives the picture, the windows, the focused
//! window and the clock in one call; an action goes as itself (kind, target, args) and with settle comes back once
//! the screen has changed and come to rest, with look as soon as it has taken effect (settled() then says whether the
//! screen moved on from that look). The overlay goes up in the same call as the action. Each thread keeps its own
//! connection open between calls (link). Every request carries the agent's token.
//!
//! A picture comes as the squares that changed since the one before (tiles): the agent sends them losslessly (WebP
//! where it can write it, else PNG), the core puts them back into the whole picture it keeps (frames::Canvas) and
//! writes that as the model gets it, JPEG at quality 95 with no chroma subsampling, the same as the agents write
//! theirs. The squares are a fraction of a whole picture's bytes, which is what a picture costs over a slow link.
//!
//! With push the core keeps the agent's /watch stream open while it may want the screen: from when the user begins to
//! speak (or a look, whichever comes first) until the run waits for the user again (Desktop::pictures). Meanwhile the
//! agent pushes the squares each time the screen comes to rest, so they travel while the model thinks, and when the
//! core asks for the screen the agent puts that picture's squares (usually none by then) on the stream and answers with
//! its number alone. The stream is the one ordered way the squares come, so each goes onto the picture before it.
//! Closed, it costs the agent nothing however the screen changes (a video, a blinking caret): the agent takes no
//! picture; opened again, it starts from every square.

use crate::drive::{done, failed, unbase64, Controls, Desktop, Notes, Outcome, Trouble, INPUT_UNCERTAIN, STALE};
use crate::link::{exactly, object, Ender, Fault, Link};
use kalino_base::frames::{jpeg_bytes, png_bytes, Canvas};
use kalino_base::lexicon::caption;
use kalino_base::places::AGENT_PORT;
use kalino_base::protocol::{element_path, esc_counts, hand_counts, scrolled, step_parts, Action, Element, Num,
                            Observation, Overlay, Rect, Screen, Show, Window};
use kalino_base::{lang, py};
use kalino_wire::action::{may_write_text, notches, PRESSES, SCROLLED};
use kalino_wire::controls::{secret, BUDGET, ELEMENTS_PARTIAL, PARTIAL};
use kalino_wire::frame::{rgb_sum, Frame};
use kalino_wire::route;
use kalino_wire::wire::{self, Json, SQUARES};
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// How long to wait for the /watch stream's first picture before asking without it.
const FIRST_PICTURE: Duration = Duration::from_secs(5);
/// How many of the last pictures that came in squares are kept (squares): what the tests read of them is within the
/// first few or the last.
pub const SQUARES_KEPT: usize = 64;
/// How long a picture named in an answer may take to come on the stream.
const ON_THE_STREAM: Duration = Duration::from_secs(10);
/// How long the stream may be silent: the agent sends a heartbeat every 5 s.
const STREAM_QUIET: Duration = Duration::from_secs(30);
/// The subtitle shows at most the last this many characters of what was heard.
pub const SUBTITLE_CHARS: usize = 40;
/// The route each method asks the agent on, for the methods not every agent serves (the Windows agent reads the
/// controls at a point and near it, and gives no list of the front window's: GET /elements): one the agent's /health
/// does not list is not offered (serves).
pub const ROUTES: &[(&str, &str)] = &[("elements_at", route::ELEMENT), ("near", route::NEAR),
    ("user_hand", route::USER), ("user_escapes", route::ESC), ("listen", route::LISTEN), ("hears", route::HEARS),
    ("inbox", route::INBOX), ("sign_in", route::SIGN_IN), ("providers", route::SHOW), ("show", route::SHOW),
    ("chat", route::SHOW), ("subtitle", route::SHOW), ("voice", route::SHOW), ("elements", route::ELEMENTS)];

/// The permissions an agent still needs by its /health: the microphone's only when it is to be listened to.
pub fn lacks(health: &Json, voice: bool) -> Vec<String> {
    let missing = health.get("missing").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    missing.iter().map(py::str_of).filter(|p| voice || p != "microphone").collect()
}

/// How the core asks an agent for things.
#[derive(Clone, Debug)]
pub struct Options {
    pub token: String,
    /// For connecting, and for each wait on an answer.
    pub timeout: Duration,
    /// The picture as JPEG, not PNG.
    pub jpeg: bool,
    /// The picture shrunk to this width (0: as it is, one pixel a point).
    pub width: u32,
    /// Also read the focused window's controls (slower: the Accessibility tree).
    pub elements: bool,
    /// A ring where each action lands, and the core's status line.
    pub overlay: bool,
    /// Pictures as the squares that changed (else whole, written by the agent).
    pub tiles: bool,
    /// The agent sends a sum of each picture, checked against the one put back.
    pub check: bool,
    /// Keep the /watch stream open and take the squares from it.
    pub push: bool,
    /// How the squares are written: webp is smaller, png ten times quicker.
    pub codec: String,
    /// The agent is on this computer, not at the end of a link. Its pictures are then asked for as they are needed,
    /// written the quick way: the stream and the smaller squares are for a link that is slow, and would have the agent
    /// write pictures all along, whatever the user watches meanwhile.
    pub here: bool,
    /// The list of the front window's controls where the agent reads it (it lists GET /elements). Off, the agent is
    /// taken for one that does not: its /health is read without that route (kalino live --controls off).
    pub list: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options { token: String::new(), timeout: REQUEST_TIMEOUT, jpeg: true, width: 0, elements: false,
                  overlay: true, tiles: true, check: false, push: true, codec: "webp".into(), here: false, list: true }
    }
}

/// The query of a URL, its values written as Python's str() writes them and escaped as its urlencode escapes them.
fn query(pairs: &[(&str, Value)]) -> String {
    let escape = |s: &str| -> String {
        s.bytes().map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        }).collect()
    };
    pairs.iter().map(|(k, v)| format!("{}={}", escape(k), escape(&py::str_of(v)))).collect::<Vec<_>>().join("&")
}

fn float(v: Option<&Value>, default: f64) -> f64 {
    v.map_or(Some(default), |v| wire::number(Some(v))).unwrap_or(default)
}

fn number(v: Option<&Value>) -> Result<f64, Trouble> {
    wire::number(v).ok_or_else(|| Trouble::Value(format!("not a number: {}", v.map_or("nothing".into(), py::repr))))
}

fn rect(f: &Value) -> Result<Rect, Trouble> {
    let n = |k: &str| number(f.get(k)).map(Num::Float);
    Ok(Rect { x: n("x")?, y: n("y")?, w: n("w")?, h: n("h")? })
}

/// A control as the agent writes it.
fn element(e: &Value) -> Result<Element, Trouble> {
    let s = |k: &str| e.get(k).map_or(String::new(), py::str_of);
    let frame = match e.get("frame") {
        Some(f) if py::truthy(f) => Some(rect(f)?),
        _ => None,
    };
    let actions = e.get("actions").and_then(Value::as_array).map(|a| a.iter().map(py::str_of).collect()).unwrap_or_default();
    let mut read = Element { r#ref: e.get("ref").map_or(String::new(), py::str_of), role: s("role"), label: s("label"),
                             value: s("value"), frame, actions, selected: e.get("selected").map_or(false, py::truthy),
                             ..Element::default() };
    if secret(&read.role) {
        read.value.clear();                     // a password field's value is not kept, whatever the agent sent
    }
    Ok(read)
}

/// The /watch stream as the core keeps it: opened by a look that wants a picture, or when the user begins to speak (a
/// look follows); closed while the run waits for the user, as the agent then takes no picture. Opened again, the agent
/// starts it from every square.
#[derive(Default)]
struct Watch {
    open: bool,                 // kept open: read, or opened again after it breaks
    opening: u64,               // which opening it is, from 1: the reader of an older one stops
    first: bool,                // this opening's first picture has come
    ender: Option<Ender>,       // the connection now, to end it
}

/// What the core keeps of an agent, shared with the threads that read its stream and send its panel's lines.
struct Inner {
    link: Link,
    shots: PathBuf,
    o: Options,
    push: AtomicBool,
    wayland: AtomicBool,
    canvas: Mutex<Canvas>,
    painted: Condvar,                       // with canvas: the stream's reader put squares in
    stream: Mutex<Watch>,                   // the /watch stream: kept open or not, its opening, the connection now
    squares: Mutex<VecDeque<Json>>,         // the last SQUARES_KEPT pictures in squares: how many came ("all"), their bytes
    squared: AtomicUsize,                   // pictures that came in squares, in all
    received: AtomicUsize,                  // bytes in the last answer's body, as they came over the link
    pictures: Mutex<()>,                    // one picture asked for and put back at a time: each against the last
    changes: AtomicUsize,                   // answers that changed the canvas, under its lock
    written: Mutex<Option<(usize, Vec<u8>)>>,   // the canvas last written out: as of which change, and its bytes
    waits: Notes,
    lookups: Mutex<Vec<Value>>,
    rests: Notes,
    routes: Mutex<Option<HashSet<String>>>, // the routes the agent serves, once its /health has listed them
    closed: AtomicBool,
    quiet: (Mutex<()>, Condvar),            // woken at close
    lines: Mutex<Option<Sender<Value>>>,    // the panel's lines, sent in order by a thread of their own
    pending: AtomicUsize,                   // lines not sent yet
    subtitle: Mutex<Option<String>>,        // the subtitle waiting to go out while one is on its way
}

/// A computer driven through its agent.
pub struct AgentDesktop {
    inner: Arc<Inner>,
}

impl Inner {
    /// One request on this thread's connection: the answer's JSON, and the squares it carries (an answer in squares
    /// is its JSON, a newline, then the squares as one picture).
    fn exchange_at(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(Json, Vec<u8>), Trouble> {
        let answer = self.link.call(method, path, body)?;
        self.received.store(answer.body.len(), Ordering::SeqCst);
        if answer.kind == SQUARES {
            let cut = answer.body.iter().position(|&b| b == b'\n').unwrap_or(answer.body.len());
            let strip = answer.body.get(cut + 1..).unwrap_or_default().to_vec();
            return Ok((object(&answer.body[..cut])?, strip));
        }
        Ok((answer.json()?, Vec::new()))
    }

    /// A request on one of the agent's routes (agent::route) with its query ("" for none), as exchange_at.
    fn exchange(&self, on: &'static str, query: &str, body: Option<&Value>) -> Result<(Json, Vec<u8>), Trouble> {
        let (method, path) = route::parts(on);
        if query.is_empty() { self.exchange_at(method, path, body) } else {
            self.exchange_at(method, &format!("{path}?{query}"), body) }
    }

    fn call(&self, on: &'static str, query: &str, body: Option<&Value>) -> Result<Json, Trouble> {
        Ok(self.exchange(on, query, body)?.0)
    }

    /// GET /near's answer to `query`: what says something near the point, each with its frame, and whether the agent
    /// read it in part (PARTIAL); its ms kept with the lookups.
    fn near(&self, query: &str) -> Result<(Vec<Element>, bool), Trouble> {
        let d = self.call(route::NEAR, query, None)?;
        self.lookups.lock().unwrap().push(d.get("ms").cloned().unwrap_or(Value::Null));
        let near = d.get("near").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        let found = near.iter().map(|e| {
            let mut e = e.as_object().cloned().unwrap_or_default();
            e.insert("ref".into(), json!(""));
            element(&Value::Object(e))
        }).collect::<Result<Vec<Element>, Trouble>>()?;
        Ok((found, d.get(PARTIAL).map_or(false, py::truthy)))
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn canvas(&self) -> MutexGuard<'_, Canvas> {
        self.canvas.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Squares onto the canvas, checked by their sum when they carry one.
    fn put(&self, d: &Json, strip: &[u8], via: &str) -> Result<(), Trouble> {
        let mut canvas = self.canvas();
        if !matches!(d.get("tiles"), Some(Value::Array(t)) if t.is_empty()) {
            self.changes.fetch_add(1, Ordering::SeqCst);        // some square, or all of them, may differ now
        }
        let pixels = canvas.put(d, strip).map_err(Trouble::Picture)?;
        let tiles = match d.get("tiles") {
            Some(Value::String(all)) => json!(all),
            Some(Value::Array(t)) => json!(t.len()),
            _ => Value::Null,
        };
        let mut squares = self.squares.lock().unwrap();
        if squares.len() == SQUARES_KEPT {
            squares.pop_front();
        }
        squares.push_back(json!({"tiles": tiles, "bytes": strip.len(), "via": via}).as_object().unwrap().clone());
        drop(squares);
        self.squared.fetch_add(1, Ordering::SeqCst);
        if let Some(sum) = d.get("sum") {
            if Some(rgb_sum(&pixels) as u64) != sum.as_u64() {
                canvas.frame = 0;
                self.changes.fetch_add(1, Ordering::SeqCst);
                return Err(Trouble::Answer("the squares put back do not make the agent's picture".into()));
            }
        }
        self.painted.notify_all();
        Ok(())
    }

    fn watch(&self) -> MutexGuard<'_, Watch> {
        self.stream.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The stream kept open, a reader of its own reading it (opened when it is not): its opening.
    fn open_stream(self: &Arc<Self>) -> u64 {
        let mut w = self.watch();
        if !w.open && !self.closed() {
            (w.open, w.first) = (true, false);
            w.opening += 1;
            let (reader, opening) = (self.clone(), w.opening);
            std::thread::Builder::new().name("mac-watch".into()).spawn(move || reader.read_stream(opening)).ok();
        }
        w.opening
    }

    /// The stream closed: its connection ends, and so does the agent's looking at the screen for it. Ended while
    /// squares are on their way, they do not go in (a picture goes onto the canvas once read whole); a look that waits
    /// for a picture from it stops waiting.
    fn close_stream(&self) {
        let ender = {
            let mut w = self.watch();
            w.open = false;
            w.ender.take()
        };
        if let Some(e) = ender {
            e.end();
        }
        {
            let _quiet = self.quiet.0.lock().unwrap();
            self.quiet.1.notify_all();
        }
        let _canvas = self.canvas();
        self.painted.notify_all();
    }

    /// Whether `opening` is the stream kept open now.
    fn reading_on(&self, opening: u64) -> bool {
        let w = self.watch();
        w.open && w.opening == opening && !self.closed()
    }

    /// The stream open, and the first picture of this opening in (FIRST_PICTURE at most): a look then gets its
    /// picture from it.
    fn watched(self: &Arc<Self>) {
        let opening = self.open_stream();
        let canvas = self.canvas();
        let _ = self.painted.wait_timeout_while(canvas, FIRST_PICTURE, |_| {
            let w = self.watch();
            w.open && w.opening == opening && !w.first && self.push.load(Ordering::SeqCst) && !self.closed()
        });
    }

    /// Reads opening `opening` of the stream until it is closed, opening it again a second after it breaks (the agent
    /// then starts again from every square). An agent without the stream: pictures come in the answers.
    fn read_stream(&self, opening: u64) {
        let mut q = Vec::new();
        if self.o.width > 0 {
            q.push(("width", json!(self.o.width)));
        }
        q.push(("codec", json!(self.codec())));
        if self.o.check {
            q.push(("check", json!(1)));
        }
        let path = format!("{}?{}", route::parts(route::WATCH).1, query(&q));
        while self.reading_on(opening) {
            match self.follow(&path, opening) {
                Ok(true) => return,                     // no stream here, or closed
                Ok(false) | Err(_) => {}
            }
            {
                let mut w = self.watch();
                if w.opening == opening {
                    w.ender = None;
                }
            }
            let quiet = self.quiet.0.lock().unwrap();
            let _ = self.quiet.1.wait_timeout_while(quiet, Duration::from_secs(1), |_| self.reading_on(opening));
        }
    }

    /// One connection of the stream, read until it breaks; true when it is not to be opened again.
    fn follow(&self, path: &str, opening: u64) -> Result<bool, Trouble> {
        let mut s = self.link.stream(path, STREAM_QUIET)?;
        {
            let mut w = self.watch();
            if !(w.open && w.opening == opening) || self.closed() {
                return Ok(true);                        // closed while it was opened: the connection ends here
            }
            w.ender = Some(s.ender()?);
        }
        if s.status == 404 {
            let _canvas = self.canvas();
            self.push.store(false, Ordering::SeqCst);
            self.painted.notify_all();
            return Ok(true);
        }
        if s.status != 200 {
            return Err(Trouble::Answer(format!("{} answered {}", route::parts(route::WATCH).1, s.status)));
        }
        let mut first = true;
        while self.reading_on(opening) {
            let n = u32::from_be_bytes(exactly(&mut s.body, 4)?.try_into().unwrap_or_default()) as usize;
            if n > 0 {
                let message = exactly(&mut s.body, n)?;
                let cut = message.iter().position(|&b| b == b'\n').unwrap_or(message.len());
                self.put(&object(&message[..cut])?, message.get(cut + 1..).unwrap_or_default(), "push")?;
                if first {
                    first = false;
                    let mut w = self.watch();
                    if w.opening == opening {
                        w.first = true;
                    }
                    drop(w);
                    let _canvas = self.canvas();
                    self.painted.notify_all();
                }
            }
        }
        Ok(true)
    }

    fn codec(&self) -> &str {
        if self.o.here { "png" } else { &self.o.codec }
    }

    /// Whether the agent serves what a method of the desktop asks (one of ROUTES): its /health lists that route. Until
    /// /health has been read, every route is served (an agent of 0.2.0 lists none), but the list of the front window's
    /// controls, newer than the list of routes: an agent reads that only where it says so.
    fn serves(&self, name: &str) -> bool {
        let routes = self.routes.lock().unwrap();
        match (routes.as_ref(), ROUTES.iter().find(|(n, _)| *n == name)) {
            (Some(listed), Some((_, route))) => listed.contains(*route),
            _ => name != "elements",
        }
    }

    /// How the picture is wanted, for /observe's query and a look's body: the front window's controls with it where
    /// the agent reads them (it lists GET /elements), for the list beside the picture.
    fn ask(self: &Arc<Self>) -> Vec<(&'static str, Value)> {
        if self.push.load(Ordering::SeqCst) {
            self.watched();
        }
        let mut q = Vec::new();
        if self.o.jpeg {
            q.push(("format", json!("jpeg")));
        }
        if self.o.width > 0 {
            q.push(("width", json!(self.o.width)));
        }
        if self.o.tiles {
            q.extend([("tiles", json!(1)), ("base", json!(self.canvas().frame)), ("codec", json!(self.codec()))]);
        }
        if self.push.load(Ordering::SeqCst) {
            q.push(("push", json!(1)));
        }
        if self.o.check {
            q.push(("check", json!(1)));
        }
        if self.serves("elements") {
            q.push(("elements", json!(1)));
        }
        q
    }

    /// The picture an answer carries: whole as the agent wrote it, its squares put back here, or (pushed) the canvas
    /// once the stream has brought that picture; written as the model gets it. A canvas no square has changed since it
    /// was last written is not written again: the same pixels make the same bytes.
    fn picture(&self, d: &Json, strip: &[u8]) -> Result<Vec<u8>, Trouble> {
        if !d.contains_key("tiles") && !d.get("pushed").map_or(false, py::truthy) {
            return unbase64(d.get("image").and_then(Value::as_str).unwrap_or(""));
        }
        if d.contains_key("tiles") {
            self.put(d, strip, "answer")?;
        }
        let want = d.get("frame").map(py::int_of).transpose().map_err(Trouble::Value)?.unwrap_or(0);
        let canvas = self.canvas();
        let (canvas, _) = self.painted
            .wait_timeout_while(canvas, ON_THE_STREAM, |c| c.frame < want && !self.closed() && self.watch().open)
            .unwrap_or_else(|e| e.into_inner());
        if canvas.frame < want {
            return Err(Trouble::Picture(format!("picture {want} did not come on the stream")));
        }
        let now = self.changes.load(Ordering::SeqCst);
        if let Some((_, bytes)) = self.written.lock().unwrap().as_ref().filter(|(at, _)| *at == now) {
            return Ok(bytes.clone());
        }
        let pixels: Frame = canvas.pixels();
        drop(canvas);
        let bytes = if self.o.jpeg { jpeg_bytes(&pixels) } else { png_bytes(&pixels) }.map_err(Trouble::Picture)?;
        *self.written.lock().unwrap() = Some((now, bytes.clone()));
        Ok(bytes)
    }

    fn reading(&self, obs_id: &str, t: f64, d: &Json, strip: &[u8]) -> Result<Observation, Trouble> {
        let picture = self.picture(d, strip)?;
        let path = self.shots.join(format!("{obs_id}{}", if picture.starts_with(&[0xFF, 0xD8]) { ".jpg" } else { ".png" }));
        std::fs::write(&path, &picture)?;
        let s = |k: &str| d.get(k).map_or(String::new(), py::str_of);
        let windows = d.get("windows").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default().iter()
            .map(|v| Ok(Window { id: v.get("id").map_or(String::new(), py::str_of),
                                 app: v.get("app").map_or(String::new(), py::str_of),
                                 title: v.get("title").map_or(String::new(), py::str_of), frame: rect(v)?,
                                 ..Window::default() }))
            .collect::<Result<Vec<_>, Trouble>>()?;
        let elements = d.get("elements").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default().iter()
            .map(element).collect::<Result<Vec<_>, Trouble>>()?;
        let screen = d.get("screen").and_then(Value::as_array).filter(|s| s.len() == 2)
            .ok_or_else(|| Trouble::Missing("a reading without its screen".into()))?;
        Ok(Observation { obs_id: obs_id.into(), t: Num::Float(t), clock: s("clock"), tz: s("tz"), frontmost: s("frontmost"),
                         focused: s("focused"), windows, elements,
                         elements_partial: d.get(ELEMENTS_PARTIAL).is_some_and(py::truthy),
                         screen: Screen { width: Num::Float(number(screen.first())?), height: Num::Float(number(screen.get(1))?),
                                          scale: Num::Float(float(d.get("scale"), 1.0)), origin: "top-left".into() },
                         image: path.display().to_string() })
    }

    /// The overlay for an action: its label, and a ring where it lands when it lands on a point.
    fn shown(&self, a: &Action) -> Json {
        let mut out = Json::new();
        if !self.o.overlay {
            return out;
        }
        let mut show = json!({"state": Overlay::ACTING, "status": lang::tr(Overlay::ACTING, &[]),
                              "label": caption(&a.kind, &a.target, &a.args, &a.label)});
        let at = (wire::number(a.args.get("x")), wire::number(a.args.get("y")));
        if let (true, true, (Some(x), Some(y))) = (a.args.contains_key("x"), a.args.contains_key("y"), at) {
            show["ring"] = json!([x, y]);
        } else if let Some(f) = &a.frame {
            show["box"] = json!([f.x, f.y, f.w, f.h]);
        }
        out.insert("show".into(), show);
        out
    }

    fn guarded_write(&self, a: &Action) -> bool {
        self.wayland.load(Ordering::SeqCst) && may_write_text(&a.kind, &a.args)
    }

    // Send one non-retried POST. A dedicated connection lets the agent see
    // the peer close and lets Link distinguish a failed connect from a lost reply.
    fn write(&self, a: &Action, mut body: Json) -> Result<Outcome, Trouble> {
        let timeout = write_timeout(a, self.o.timeout);
        let margin = (timeout / 4).min(Duration::from_secs(5));
        body.insert(wire::INPUT_BUDGET_MS.into(), json!((timeout - margin).as_millis() as u64));
        let (method, path) = route::parts(route::RUN);
        let reply = match self.link.request_once(method, path, Some(&Value::Object(body)), timeout) {
            Err(e @ Fault::Unsent(_)) => return Err(e.into()),
            Ok(answer) if answer.status == 401 => return Err(Fault::Token.into()),
            Ok(answer) if answer.status == 400 => return Ok(failed(&error(&answer.json()?))),
            Ok(answer) if answer.status == 200 => {
                self.received.store(answer.body.len(), Ordering::SeqCst);
                answer.json().ok()
            }
            _ => None,
        };
        match reply {
            Some(d) if d.get("ok").is_some_and(Value::is_boolean) => {
                self.note_run(&d);
                Ok(outcome(a, &d))
            }
            _ => Ok((INPUT_UNCERTAIN.into(), "The agent did not confirm the write.".into())),
        }
    }

    fn run(&self, body: Json) -> Result<(Json, Vec<u8>), Trouble> {
        let (d, strip) = self.exchange(route::RUN, "", Some(&Value::Object(body)))?;
        self.note_run(&d);
        Ok((d, strip))
    }

    fn note_run(&self, d: &Json) {
        if ok(d) {
            let mut wait = json!({"waited": float(d.get("waited"), 0.0), "changed": d.get("changed").map_or(false, py::truthy),
                                  "grabs": d.get("grabs").cloned().unwrap_or(Value::Null)});
            if let Some(look) = d.get("look") {
                wait["ms"] = look.get("ms").cloned().unwrap_or(Value::Null);
            }
            if let Some(Value::Object(phases)) = d.get("phases") {
                for (k, v) in phases {
                    wait[k] = v.clone();
                }
            }
            if let Value::Object(w) = &wait {
                self.waits.note(w);
            }
        }
    }

    fn send_in_order(self: &Arc<Self>, what: Value) {
        if !self.o.overlay || self.closed() {
            return;
        }
        let mut lines = self.lines.lock().unwrap();
        if lines.is_none() {
            let (tx, rx) = channel::<Value>();
            let sender = self.clone();
            let started = std::thread::Builder::new().name("send-chats".into()).spawn(move || {
                while let Ok(what) = rx.recv() {
                    if sender.closed() {
                        return;
                    }
                    let _ = sender.call(route::SHOW, "", Some(&what));
                    sender.pending.fetch_sub(1, Ordering::SeqCst);
                }
            });
            if started.is_err() {
                return;
            }
            *lines = Some(tx);
        }
        if let Some(tx) = lines.as_ref() {
            self.pending.fetch_add(1, Ordering::SeqCst);
            let _ = tx.send(what);
        }
    }
}

/// Long runs can require a focus check and a compositor round trip per key.
/// Honor a shorter configured timeout. Reserve time for settling and the reply.
fn write_timeout(a: &Action, configured: Duration) -> Duration {
    let mut timeout = configured;
    if configured == REQUEST_TIMEOUT && a.kind == "type" {
        if let Some(text) = a.args.get("text").and_then(Value::as_str) {
            timeout = timeout.max(Duration::from_millis((text.chars().count() as u64).saturating_mul(50)));
        }
    }
    timeout.min(Duration::from_millis(wire::MAX_INPUT_MS))
}

/// An action as the agent takes it: what to do, and for a step whose keys reach whatever window is in front (PRESSES)
/// the window they are for, which the agent has in front before it presses them (or runs nothing: window_changed).
fn wired(a: &Action) -> Value {
    let mut wire = json!({"kind": a.kind, "target": a.target, "args": a.args});
    if PRESSES.contains(&a.kind.as_str()) && !a.window.is_empty() {
        wire["window"] = json!(a.window);
    }
    wire
}

fn ok(d: &Json) -> bool {
    d.get("ok").map_or(false, py::truthy)
}

fn error(d: &Json) -> String {
    d.get("error").map_or(String::new(), py::str_of)
}

/// How an action the agent ran went: done, saying how far a scroll it cut short went (SCROLLED); or failed, and why;
/// STALE when the agent no longer knows its target, or INPUT_UNCERTAIN when typing may have taken effect.
fn outcome(a: &Action, d: &Json) -> Outcome {
    if !ok(d) && d.get(STALE).is_some_and(py::truthy) {
        return (STALE.into(), error(d));
    }
    if !ok(d) {
        // Recognize the agent's explicit marker before failed() truncates long messages. Never infer
        // uncertainty from the wording of an ordinary error or from text quoted inside one.
        if d.get("ok") == Some(&Value::Bool(false)) && may_write_text(&a.kind, &a.args) {
            let msg = d.get("error").and_then(Value::as_str).unwrap_or("");
            let detail = msg.strip_prefix(INPUT_UNCERTAIN).and_then(|s| s.strip_prefix(": "));
            if let Some(why) = detail.filter(|s| !s.trim().is_empty()) {
                return (INPUT_UNCERTAIN.into(), failed(why).1);
            }
        }
        return failed(&error(d));
    }
    let Some(went) = wire::number(d.get(SCROLLED)).map(|n| n as i64) else { return done() };
    let asked = step_parts(&a.kind, &a.args).into_iter().filter(|(kind, _)| kind == "scroll")
        .filter_map(|(_, args)| wire::number(args.get("amount")).map(|n| n as i64))
        .filter(|n| notches(*n) != *n).last();
    ("done".into(), scrolled(went, asked.unwrap_or(went)))
}

#[test]
fn uncertain_input_only_for_an_explicit_write_error() {
    let outcome_of = |kind: &str, reply: Value| {
        outcome(&Action { kind: kind.into(), ..Action::default() }, reply.as_object().unwrap())
    };
    let reply = json!({"ok": false, "error": "input_uncertain: verification timed out"});
    assert_eq!(outcome_of("type", reply.clone()), (INPUT_UNCERTAIN.into(), "verification timed out".into()));
    for (kind, args, expected) in [
        ("keys", json!({"combo":"a+b"}), INPUT_UNCERTAIN),
        ("keys", json!({"combo":"ctrl+v"}), INPUT_UNCERTAIN),
        ("keys", json!({"combo":"shift+insert"}), INPUT_UNCERTAIN),
        ("key_down", json!({"key":"x"}), INPUT_UNCERTAIN),
        ("click", json!({"hold":"x"}), INPUT_UNCERTAIN),
        ("keys", json!({"combo":"ctrl+shift"}), "failed"),
        ("keys", json!({"combo":"ctrl+a"}), "failed"),
        ("keys", json!({"combo":"shift+"}), "failed"),
        ("keys", json!({"combo":"cmd + v"}), INPUT_UNCERTAIN),
        ("key_down", json!({"key":"shift"}), "failed"),
        ("key_up", json!({"key":"x"}), "failed"),
        ("click", json!({"hold":"ctrl"}), "failed"),
        ("click", json!({}), "failed"),
    ] {
        let a = Action { kind: kind.into(), args: args.as_object().unwrap().clone(), ..Action::default() };
        assert_eq!(outcome(&a, reply.as_object().unwrap()).0, expected, "{kind} {args}");
    }
    assert_eq!(outcome_of("type", json!({"ok": false, "stale": true, "error": "input_uncertain: ignored"})).0, STALE);
    assert_eq!(outcome_of("type", json!({"ok": true, "error": "input_uncertain: ignored"})), done());
    for msg in ["input_uncertain", "input_uncertain: ", "other: input_uncertain: quoted"] {
        assert_eq!(outcome_of("type", json!({"ok": false, "error": msg})), failed(msg));
    }
    let long = format!("input_uncertain: {}", "中".repeat(310));
    assert_eq!(outcome_of("type", json!({"ok": false, "error": long})), (INPUT_UNCERTAIN.into(), "中".repeat(300)));
}

impl AgentDesktop {
    /// The agent at `url` (http://host:port, or host:port; its port AGENT_PORT when it names none), its pictures kept
    /// in `shots`.
    pub fn new(url: &str, shots: &Path, o: Options) -> std::io::Result<AgentDesktop> {
        std::fs::create_dir_all(shots)?;
        let link = Link::new(url, AGENT_PORT, &o.token, o.timeout);
        let push = o.push && o.tiles && !o.here;
        Ok(AgentDesktop { inner: Arc::new(Inner {
            link, shots: shots.into(), push: AtomicBool::new(push), canvas: Mutex::new(Canvas::new()),
            // A local launch can continue if the second /health request fails.
            // Never infer a remote agent's session from the host environment.
            wayland: AtomicBool::new(o.here && wire::wayland_here()),
            painted: Condvar::new(), stream: Mutex::new(Watch::default()),
            squares: Mutex::new(VecDeque::new()), squared: AtomicUsize::new(0), received: AtomicUsize::new(0),
            pictures: Mutex::new(()),
            changes: AtomicUsize::new(0), written: Mutex::new(None),
            waits: Notes::default(), lookups: Mutex::new(Vec::new()), rests: Notes::default(),
            routes: Mutex::new(None), closed: AtomicBool::new(false), quiet: (Mutex::new(()), Condvar::new()),
            lines: Mutex::new(None), pending: AtomicUsize::new(0), subtitle: Mutex::new(None), o,
        }) })
    }

    pub fn host(&self) -> &str {
        &self.inner.link.host
    }

    pub fn port(&self) -> u16 {
        self.inner.link.port
    }

    /// A request to the agent as it is, for what has no method of its own: its JSON answer.
    pub fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Json, Trouble> {
        Ok(self.inner.exchange_at(method, path, body)?.0)
    }

    /// The last pictures that came in squares, SQUARES_KEPT at most, the oldest first: how many squares came ("all":
    /// every one), their bytes, and how (pushed, or in an answer). The run's record leaves them out; a long session
    /// keeps the last few.
    pub fn squares(&self) -> Vec<Json> {
        self.inner.squares.lock().unwrap().iter().cloned().collect()
    }

    /// How many pictures have come in squares.
    pub fn squared(&self) -> usize {
        self.inner.squared.load(Ordering::SeqCst)
    }

    /// Bytes in the last answer's body, as they came over the link.
    pub fn received(&self) -> usize {
        self.inner.received.load(Ordering::SeqCst)
    }

    /// The number of the picture the canvas holds (0: none); set to another, the next picture comes whole.
    pub fn frame(&self) -> i64 {
        self.inner.canvas().frame
    }

    pub fn forget_frame(&self, frame: i64) {
        self.inner.canvas().frame = frame;
    }

    /// Whether the conversation panel's lines have all gone out, waiting up to `within` for them.
    pub fn lines_sent(&self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while self.inner.pending.load(Ordering::SeqCst) > 0 {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }
}

impl Desktop for AgentDesktop {
    fn observe(&self, obs_id: &str, t: f64) -> Result<Observation, Trouble> {
        let i = &self.inner;
        let _one = i.pictures.lock().unwrap_or_else(|e| e.into_inner());
        for attempt in 0..2 {
            let mut q = i.ask();
            if i.o.elements && !q.iter().any(|(k, _)| *k == "elements") {     // asked for, of /observe alone
                q.push(("elements", json!(1)));
            }
            let (d, strip) = i.exchange(route::OBSERVE, &query(&q), None)?;
            match i.reading(obs_id, t, &d, &strip) {
                Err(Trouble::Picture(_)) if attempt == 0 => continue,   // squares for a picture no longer held: all
                done => return done,
            }
        }
        unreachable!("the second attempt returns")
    }

    fn focused_id(&self) -> Result<String, Trouble> {
        Ok(self.focused()?.0)
    }

    fn focused(&self) -> Result<(String, String), Trouble> {
        let d = self.inner.call(route::FOCUS, "", None)?;
        Ok((d.get("window").map_or(String::new(), py::str_of), d.get("app").and_then(Value::as_str).unwrap_or("").into()))
    }

    fn observe_after_launch(&self) -> bool {
        self.inner.wayland.load(Ordering::SeqCst)
    }

    fn execute(&self, a: &Action, rest: bool) -> Result<Outcome, Trouble> {
        let i = &self.inner;
        let (d, _) = if a.kind == "wait" {
            i.run(json!({"watch": float(a.args.get("seconds"), 1.0)}).as_object().cloned().unwrap_or_default())?
        } else {
            let mut body = json!({"action": wired(a), "settle": rest}).as_object().cloned().unwrap_or_default();
            body.extend(i.shown(a));
            if i.guarded_write(a) {
                if !a.window.is_empty() {
                    body.get_mut("action").unwrap()["window"] = json!(a.window);
                }
                return i.write(a, body);
            }
            i.run(body)?
        };
        Ok(outcome(a, &d))
    }

    fn serves(&self, name: &str) -> bool {
        self.inner.serves(name)
    }

    fn execute_look(&self, a: &Action, obs_id: &str, t: f64) -> Result<(Outcome, Option<Observation>), Trouble> {
        // A screenshot failure after a successful edit must not turn the edit
        // into a failed action. Acknowledge it first and observe independently.
        if a.kind == "wait" || self.inner.guarded_write(a) {
            return Ok((self.execute(a, true)?, None));
        }
        let i = &self.inner;
        let went;
        {
            let _one = i.pictures.lock().unwrap_or_else(|e| e.into_inner());
            let mut body = json!({"action": wired(a), "look": true}).as_object().cloned().unwrap_or_default();
            body.extend(i.ask().into_iter().map(|(k, v)| (k.to_string(), v)));
            body.extend(i.shown(a));
            let (d, strip) = i.run(body)?;
            if !ok(&d) {
                return Ok((outcome(a, &d), None));    // one that names a control the agent no longer knows: STALE
            }
            let look = d.get("look").and_then(Value::as_object).cloned().unwrap_or_default();
            match i.reading(obs_id, t, &look, &strip) {
                Err(Trouble::Picture(_)) => i.canvas().frame = 0,     // the look's squares no longer fit: the screen now
                read => return Ok((outcome(a, &d), Some(read?))),
            }
            went = outcome(a, &d);
        }
        Ok((went, Some(self.observe(obs_id, t)?)))
    }

    fn settled(&self) -> Result<bool, Trouble> {
        let d = self.inner.call(route::SETTLED, "", None)?;
        let rest: Json = ["moved", "waited", "changed", "grabs"].iter()
            .map(|k| (k.to_string(), d.get(*k).cloned().unwrap_or(Value::Null))).collect();
        self.inner.rests.note(&rest);
        Ok(d.get("moved").map_or(true, py::truthy))
    }

    /// The controls at a point of the screen, the deepest first, up to their window, as the agent reads them from
    /// Accessibility; none when it may not.
    fn elements_at(&self, x: f64, y: f64) -> Result<Vec<Element>, Trouble> {
        let d = self.inner.call(route::ELEMENT, &format!("x={}&y={}", x as i64, y as i64), None)?;
        self.inner.lookups.lock().unwrap().push(d.get("ms").cloned().unwrap_or(Value::Null));
        element_path(&d).map_err(Trouble::Value)
    }

    /// What says something (a text, a title, a description) within `reach` points of a point of the screen, with its
    /// frame, as the agent reads it from Accessibility; none when it may not, nor where it read in part (PARTIAL):
    /// with one of two buttons of a name missing, the other would look like the one meant (judge's aim).
    fn near(&self, x: f64, y: f64, reach: f64) -> Result<Vec<Element>, Trouble> {
        let (found, partial) = self.inner.near(&format!("x={}&y={}&reach={}", x as i64, y as i64, reach as i64))?;
        Ok(if partial { Vec::new() } else { found })
    }

    /// near() read for no longer than `budget` (BUDGET), and whether the agent says it read in part (PARTIAL);
    /// an agent that knows no budget reads all within reach, or nothing.
    fn near_within(&self, x: f64, y: f64, reach: f64, budget: Duration) -> Result<(Vec<Element>, bool), Trouble> {
        self.inner.near(&format!("x={}&y={}&reach={}&{BUDGET}={}", x as i64, y as i64, reach as i64,
                                 budget.as_millis()))
    }

    /// How many times the user has moved the pointer, clicked, scrolled or typed while the agent was not acting, and
    /// how many of those were clicks, scrolls or keys: answered once the first is more than `after` (at once for -1),
    /// or when the agent's 20 s wait is over.
    fn user_hand(&self, after: i64) -> Result<Option<(i64, i64)>, Trouble> {
        let d = self.inner.call(route::USER, &format!("after={after}"), None)?;
        if !d.contains_key("moves") {                  // Python reads answer["moves"]: a KeyError, not a bad number
            return Err(Trouble::Missing("an answer without moves".into()));
        }
        Ok(Some(hand_counts(&d).map_err(Trouble::Value)?))
    }

    /// How many times the user has pressed Esc (the agent's own presses left out) and how many of those presses were
    /// the second of two within half a second (Esc twice): answered once the presses are more than `after` (at once
    /// for -1), or when the agent's 20 s wait is over. None when the agent cannot hear keys (Input Monitoring not
    /// allowed).
    fn user_escapes(&self, after: i64) -> Result<Option<(i64, i64)>, Trouble> {
        let d = self.inner.call(route::ESC, &format!("after={after}"), None)?;
        esc_counts(&d).map_err(Trouble::Value)
    }

    /// The core's overlay content: its status line (its id, which the agent's state reads, and the line in the
    /// user's language), and the target it is about to act on. An agent that is gone (quit from the menu bar) is
    /// nothing to report: the run learns of it on its own and ends.
    fn show(&self, e: &Show) -> Result<(), Trouble> {
        if !self.inner.o.overlay {
            return Ok(());
        }
        let mut body = json!({"state": e.status, "status": lang::tr(&e.status, &[]), "label": e.label});
        if let Some(f) = &e.frame {
            body["box"] = json!([f.x, f.y, f.w, f.h]);
        }
        match self.inner.call(route::SHOW, "", Some(&body)) {
            Err(Trouble::Link(Fault::Link(_))) => Ok(()),
            said => said.map(|_| ()),
        }
    }

    /// A line in the conversation panel on the screen: the user's words ("user", each piece of talk with a `key` of
    /// its own, sent again as more words come), what the assistant does or says ("assistant", with `detail` under it;
    /// the same `key` again rewrites that line where it is), or how things stand ("note", its `tone` one of TONES or
    /// none). Lines go out in order, on a thread of their own.
    fn chat(&self, who: &str, text: &str, key: &str, detail: &str, tone: &str) {
        let line: Json = [("who", who), ("text", text), ("key", key), ("detail", detail), ("tone", tone)].iter()
            .filter(|(_, v)| !v.is_empty()).map(|(k, v)| (k.to_string(), json!(v))).collect();
        self.inner.send_in_order(json!({"chat": line}));
    }

    /// The subtitle at the bottom of the screen: the words heard so far. Only the latest goes out: words that come
    /// while one is on its way replace each other.
    fn subtitle(&self, text: &str) {
        let i = &self.inner;
        if !i.o.overlay {
            return;
        }
        {
            let mut waiting = i.subtitle.lock().unwrap();
            let sending = waiting.is_some();
            *waiting = Some(text.to_string());
            if sending {
                return;
            }
        }
        loop {
            let text = i.subtitle.lock().unwrap().clone().unwrap_or_default();
            let n = text.chars().count();
            let tail: String = text.chars().skip(n.saturating_sub(SUBTITLE_CHARS)).collect();
            let _ = i.call(route::SHOW, "", Some(&json!({"caption": tail})));
            let mut waiting = i.subtitle.lock().unwrap();
            if waiting.as_deref() == Some(text.as_str()) {
                *waiting = None;
                return;
            }
        }
    }

    /// Whether the user is speaking, as the recognizer hears them apart from what the computer plays: the agent's
    /// icon moves with their voice alone.
    fn voice(&self, speaking: bool) {
        self.inner.send_in_order(json!({"voice": speaking}));
    }

    fn listen(&self, on: bool, unless_within: Option<f64>) -> Result<(), Trouble> {
        let body = match unless_within {
            Some(s) => json!({"on": on, "unless_within": s}),
            None => json!({"on": on}),
        };
        self.inner.call(route::LISTEN, "", Some(&body)).map(|_| ())
    }

    fn hears(&self) -> Result<bool, Trouble> {
        Ok(self.inner.call(route::HEARS, "", None)?.get("hears") != Some(&Value::Bool(false)))
    }

    fn ear(&self) -> Result<(bool, bool), Trouble> {
        let got = self.inner.call(route::HEARS, "", None)?;
        Ok((got.get("hears") != Some(&Value::Bool(false)), got.get("always") != Some(&Value::Bool(false))))
    }

    /// The front window's controls as the agent reads them now (GET /elements), with whether the reading was cut short
    /// and the window and app in front; None from an agent that does not list that route.
    fn elements(&self) -> Result<Option<Controls>, Trouble> {
        if !self.inner.serves("elements") {
            return Ok(None);
        }
        let d = self.inner.call(route::ELEMENTS, "", None)?;
        let read = d.get("elements").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default().iter()
            .map(element).collect::<Result<Vec<_>, Trouble>>()?;
        let s = |k: &str| d.get(k).map_or(String::new(), py::str_of);
        Ok(Some(Controls { elements: read, partial: d.get(ELEMENTS_PARTIAL).is_some_and(py::truthy),
                           focused: s("focused"), frontmost: s("frontmost") }))
    }

    /// What the user did in the agent's menu since event `after` (-1: none yet, from now on), waiting a while for some:
    /// (the last event's number, the events). None from an agent without a menu to read (an older one).
    fn inbox(&self, after: i64) -> Result<Option<(i64, Vec<Value>)>, Trouble> {
        let d = match self.inner.call(route::INBOX, &format!("after={after}"), None) {
            Err(Trouble::Link(Fault::NotJson(_))) => return Ok(None),
            d => d?,
        };
        let Some(events) = d.get("events") else { return Ok(None) };
        let seq = d.get("seq").ok_or_else(|| Trouble::Missing("an inbox without its seq".into()))?;
        Ok(Some((py::int_of(seq).map_err(Trouble::Value)?, events.as_array().cloned().unwrap_or_default())))
    }

    fn providers(&self, status: &Value) -> Result<(), Trouble> {
        self.inner.call(route::SHOW, "", Some(&json!({"providers": status}))).map(|_| ())
    }

    fn config(&self, items: &Value, language: &str) -> Result<(), Trouble> {
        self.inner.call(route::SHOW, "", Some(&json!({"config": items, "language": language}))).map(|_| ())
    }

    /// Opens a sign-in page in the browser on the agent's machine, its answer caught there on 127.0.0.1:port at `path`
    /// and handed on through the inbox ({"kind": "signin", "query"}).
    fn sign_in(&self, url: &str, port: u16, path: &str) -> Result<(), Trouble> {
        let d = self.inner.call(route::SIGN_IN, "", Some(&json!({"url": url, "port": port, "path": path})))?;
        if ok(&d) {
            return Ok(());
        }
        let why = error(&d);
        Err(Trouble::Answer(if why.is_empty() { "the agent could not open the sign-in page".into() } else { why }))
    }

    /// What the agent can and may do: its permissions ("missing" names the ones not granted), whether it is capturing
    /// the screen, the routes it serves (serves reads them).
    fn health(&self) -> Result<Json, Trouble> {
        let d = self.inner.call(route::HEALTH, "", None)?;
        self.inner.wayland.store(d.get("session").and_then(Value::as_str) == Some("wayland"), Ordering::SeqCst);
        if let Some(Value::Array(routes)) = d.get("routes") {
            let served = routes.iter().map(py::str_of).filter(|r| self.inner.o.list || r != route::ELEMENTS);
            *self.inner.routes.lock().unwrap() = Some(served.collect());
        }
        Ok(d)
    }

    /// Done with the agent: the /watch stream's reader stops at once, a wait for a picture from the stream ends, and
    /// lines for the conversation panel stop going out.
    fn close(&self) {
        let i = &self.inner;
        i.closed.store(true, Ordering::SeqCst);
        if let Some(tx) = i.lines.lock().unwrap().take() {
            let _ = tx.send(Value::Null);
        }
        i.close_stream();                              // a wait for a picture sees closed set, or is woken
    }

    fn pictures(&self, on: bool) {
        if !self.inner.push.load(Ordering::SeqCst) {
            return;
        }
        if on {
            self.inner.open_stream();
        } else {
            self.inner.close_stream();
        }
    }

    fn waits(&self) -> Vec<Json> {
        self.inner.waits.all()
    }

    fn rests(&self) -> Vec<Json> {
        self.inner.rests.all()
    }

    fn lookups(&self) -> Vec<Value> {
        self.inner.lookups.lock().unwrap().clone()
    }
}

impl Drop for AgentDesktop {
    fn drop(&mut self) {
        self.close();
    }
}

#[test]
fn a_lost_write_reply_is_never_replayed_or_read_as_an_ordinary_failure() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    for mode in ["timeout", "closed", "malformed", "ok", "refused", "invalid", "server error"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let host = format!("http://{addr}");
        let options = Options { timeout: Duration::from_millis(150), overlay: false, ..Options::default() };
        let client = AgentDesktop::new(&host, &std::env::temp_dir(), options).unwrap();
        let mut a = Action { kind: "type".into(), ..Action::default() };
        a.args.insert("text".into(), json!("a".repeat(4000)));
        assert!(!client.inner.guarded_write(&a)); // other platforms keep the original protocol
        assert!(!client.observe_after_launch());
        assert!(write_timeout(&a, REQUEST_TIMEOUT) > Duration::from_secs(64));
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            let mut health = BufReader::new(socket);
            let mut line = String::new();
            while !line.ends_with("\r\n\r\n") {
                assert!(health.read_line(&mut line).unwrap() > 0);
            }
            assert!(line.starts_with("GET /health "));
            let body = r#"{"session":"wayland"}"#;
            write!(health.get_mut(), "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            drop(health);
            let (socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut r = BufReader::new(socket);
            let mut size = None;
            loop {
                let mut line = String::new();
                assert!(r.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" { break; }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = Some(n.trim().parse::<usize>().unwrap());
                }
            }
            let mut bytes = vec![0; size.unwrap()];
            r.read_exact(&mut bytes).unwrap();
            let posted: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(posted["action"]["args"]["text"].as_str().unwrap().len(), 4000);
            assert!(posted[wire::INPUT_BUDGET_MS].as_u64().unwrap() < 150);
            assert!(posted.get("look").is_none());
            // The complete write has arrived. Lose its reply in several ways.
            let body = match mode {
                "timeout" => { std::thread::sleep(Duration::from_millis(350)); return; }
                "closed" => return,
                "malformed" => "{}",
                "refused" => r#"{"ok":false,"error":"protected field"}"#,
                "invalid" => r#"{"ok":false,"error":"unsupported control character"}"#,
                _ => r#"{"ok":true}"#,
            };
            let code = match mode { "invalid" => 400, "server error" => 500, _ => 200 };
            write!(r.get_mut(), "HTTP/1.1 {code} Test\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        });
        client.health().unwrap();
        assert!(client.inner.guarded_write(&a) && client.observe_after_launch());
        let ((status, why), look) = client.execute_look(&a, "test", 0.).unwrap();
        server.join().unwrap();
        assert!(look.is_none());
        if mode == "invalid" {
            assert_eq!(why, "unsupported control character");
        }
        assert_eq!(status, match mode { "ok" => "done", "refused" | "invalid" => "failed", _ => INPUT_UNCERTAIN }, "{mode}");
        // A new request to the now closed listener never got sent.
        assert!(matches!(client.execute(&a, false), Err(Trouble::Link(Fault::Unsent(_)))));
    }
}
