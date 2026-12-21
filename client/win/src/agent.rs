//! The agent's HTTP API, the same as the Mac agent's (client/mac/Sources/KalinoCore/Agent.swift), so the core's client
//! (kalino/desktop/mac.py) drives either:
//!
//!     POST /run      {"action": {...}, "settle": true}  -> {"ok": true, "waited": s, "changed": bool, "grabs": n}
//!                    ("show": {...} puts the overlay up as the action starts, as POST /show does)
//!                    {"watch": 2.0}                     a wait that ends as soon as the screen changes and rests
//!                    {"action": {...}, "look": true}     answers once the action has taken effect, with "look": the
//!                                                       screen as /observe gives it
//!     GET  /settled                                     -> {"moved": bool, ...} once the screen has come to rest
//!                                                          after the last look
//!     GET  /observe[?format=jpeg][&width=N][&elements=1] -> {"image", "format", "screen": [w, h], "scale",
//!                                                          "focused", "frontmost", "windows", "clock", "tz"}
//!     GET  /observe?tiles=1&base=F[&check=1]            the picture as the squares that changed since picture F
//!                                                       (all of them when the agent no longer has F): the JSON, a
//!                                                       newline, then the squares as one PNG
//!     GET  /watch[?width=N][&check=1]                   the pictures pushed as they change (push.rs)
//!     GET  /focus, /user?after=N, /esc?after=N, /health, /mic, /listen, /state; POST /listen, /show

use crate::action::Action;
use crate::desktop::Desktop;
use crate::frame::{changed, changed_tiles, rgb_sum, strip, tile_grid, written, Frame};
use crate::hand::{obj, Ear, Hand, MenuState};
use crate::http::{Request, Response, Writer};
use crate::lang;
use crate::picture::{format_of, Format};
use crate::push::Viewer;
use crate::rest::{self, Grab, Rest};
use crate::wire::{self, bad, base64, millis, monotonic, Error, Json};
use serde_json::{json, Value};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const VERSION: &str = "0.1";
pub const SQUARES: &str = "application/x-kalino-squares";
pub const PICTURES: &str = "application/x-kalino-pictures";

/// The screen still coming to rest after a look: once it has, the answer.
struct Resting {
    answer: Mutex<Option<Json>>,
    cond: Condvar,
}

impl Resting {
    fn finish(&self, a: Json) {
        *self.answer.lock().unwrap() = Some(a);
        self.cond.notify_all();
    }

    fn wait(&self, timeout: f64) -> Option<Json> {
        let g = self.answer.lock().unwrap();
        let (g, _) = self.cond.wait_timeout_while(g, Duration::from_secs_f64(timeout), |a| a.is_none()).unwrap();
        g.clone()
    }
}

/// What one action or reading at a time holds: the picture last sent in squares, and the next picture's number.
pub struct Work {
    sent: Option<(i64, Arc<Frame>)>,
    next_picture: i64,
}

#[derive(Default)]
struct State {
    resting: Option<Arc<Resting>>,
    seen: Option<(Arc<Frame>, usize)>,     // the screen as the last reading showed it, and the redraws it shows
    viewer: Option<Arc<Viewer>>,
}

/// How the host wants a picture: JPEG or PNG, shrunk to a width, or as the squares that changed since picture
/// `base`, with a sum to check them by, or pushed on the /watch stream.
#[derive(Default, Clone, Copy)]
pub struct PictureAsk {
    pub jpeg: bool,
    pub width: usize,
    pub tiles: bool,
    pub base: i64,
    pub check: bool,
    pub push: bool,
}

impl PictureAsk {
    pub fn from_query(r: &Request) -> PictureAsk {
        let n = |k: &str| r.q(k).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        let f = |k: &str| r.q(k).map_or(false, wire::text_flag);
        PictureAsk { jpeg: r.q("format") == Some("jpeg"), width: n("width").max(0) as usize, tiles: f("tiles"),
                     base: n("base"), check: f("check"), push: f("push") }
    }

    pub fn from_body(b: &Json) -> PictureAsk {
        let n = |k: &str| wire::number(b.get(k)).unwrap_or(0.0) as i64;
        PictureAsk { jpeg: b.get("format").and_then(Value::as_str) == Some("jpeg"), width: n("width").max(0) as usize,
                     tiles: wire::flag(b.get("tiles")), base: n("base"), check: wire::flag(b.get("check")),
                     push: wire::flag(b.get("push")) }
    }
}

type Answer = (Json, Option<Vec<u8>>);

pub struct Agent {
    desktop: Arc<dyn Desktop>,
    pub hand: Hand,
    pub ear: Ear,
    /// Called when what the tray icon shows may have changed (menu_state()), on the changer's thread.
    pub on_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    shown: Mutex<(String, String, i64)>,  // the core's last status line (/show), its state id, the open /mic streams
    work: Mutex<Work>,                    // one action or reading at a time, in the order they come
    state: Mutex<State>,
}

impl Agent {
    pub fn new(desktop: Arc<dyn Desktop>) -> Arc<Agent> {
        let start = (wire::epoch() * 1e6) as i64 ^ (std::process::id() as i64) << 20;
        let a = Arc::new(Agent {
            desktop,
            hand: Hand::new(),
            ear: Ear::new(true, Box::new(monotonic)),
            on_change: Mutex::new(None),
            shown: Mutex::new((String::new(), String::new(), 0)),
            work: Mutex::new(Work { sent: None, next_picture: start.rem_euclid(1 << 30) + 1 }),
            state: Mutex::new(State::default()),
        });
        let weak = Arc::downgrade(&a);
        *a.ear.changed.lock().unwrap() = Some(Box::new(move || {
            if let Some(a) = weak.upgrade() {
                a.changed();
            }
        }));
        a
    }

    fn changed(&self) {
        let f = self.on_change.lock().unwrap().clone();
        if let Some(f) = f {
            f();
        }
    }

    /// What the tray icon shows (GET /state answers it too).
    pub fn menu_state(&self) -> MenuState {
        let (line, state, streams) = self.shown.lock().unwrap().clone();
        MenuState::new(self.ear.listening(), self.ear.always(), streams > 0, &line, &state)
    }

    /// The core's status line from an overlay message, when it carries one (a subtitle or a conversation line does
    /// not).
    fn remember(&self, what: &Json) {
        if !(what.contains_key("status") || what.contains_key("label") || what.is_empty()) {
            return;
        }
        let line: Vec<&str> = ["status", "label"].iter().filter_map(|k| what.get(*k).and_then(Value::as_str))
            .filter(|s| !s.is_empty()).collect();
        let state = what.get("state").and_then(Value::as_str).unwrap_or("").to_string();
        {
            let mut shown = self.shown.lock().unwrap();
            (shown.0, shown.1) = (line.join(&lang::tr(": ", &[])), state);
        }
        self.changed();
    }

    fn streaming(&self, d: i64) {
        self.shown.lock().unwrap().2 += d;
        self.changed();
    }

    pub fn handle(self: &Arc<Self>, req: Request) -> Response {
        match self.route(req) {
            Ok(r) => r,
            Err(Error::Bad(why)) => Response::Json(json!({"ok": false, "error": why}), 400),
            Err(Error::Unable(why)) => Response::ok(json!({"ok": false, "error": why})),
        }
    }

    fn route(self: &Arc<Self>, req: Request) -> Result<Response, Error> {
        let after = |r: &Request| r.q("after").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        Ok(match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/run") => answer(self.run(wire::decode(&req.body)?)?),
            ("GET", "/observe") => {
                let mut work = self.work.lock().unwrap();
                let elements = req.q("elements").map_or(false, wire::text_flag);
                answer(self.reading(&mut work, None, PictureAsk::from_query(&req), elements)?)
            }
            ("GET", "/watch") => self.watch(&req)?,
            ("GET", "/settled") => Response::ok(Value::Object(self.rested())),
            ("GET", "/focus") => {
                let (window, app) = {
                    let _work = self.work.lock().unwrap();
                    self.desktop.focus()
                };
                Response::ok(json!({"window": window, "app": app}))
            }
            ("GET", "/user") => Response::ok(Value::Object(self.hand.wait(after(&req), 20.0))),
            ("GET", "/esc") => Response::ok(Value::Object(self.hand.wait_escapes(after(&req), 20.0))),
            ("GET", "/health") => {
                let mut h = obj(json!({"ok": true, "version": VERSION, "redraws": self.desktop.redraws().is_some()}));
                h.extend(self.desktop.health());
                Response::ok(Value::Object(h))
            }
            ("GET", "/mic") => {
                if !self.desktop.has_microphone() {
                    return Ok(Response::Json(json!({"ok": false, "error": "no microphone"}), 404));
                }
                let me = self.clone();
                Response::Stream("audio/L16; rate=16000; channels=1", Box::new(move |write: Writer| {
                    me.streaming(1);
                    let ear = &me.ear;
                    let _ = me.desktop.microphone(&mut |piece| write(&ear.pass(piece)));
                    me.streaming(-1);
                }))
            }
            ("GET", "/state") => Response::ok(Value::Object(self.menu_state().dict())),
            ("GET", "/listen") => Response::ok(Value::Object(self.ear.state())),
            ("POST", "/listen") => {
                let body = wire::decode(&req.body)?;
                let on = wire::flag(body.get("on"));
                match wire::number(body.get("unless_within")) {
                    Some(within) if !on => self.ear.stop_unless_asked_within(within),
                    _ => self.ear.set_listening(on),
                }
                Response::ok(Value::Object(self.ear.state()))
            }
            ("POST", "/show") => {
                let what = wire::decode(&req.body)?;
                self.remember(&what);
                self.desktop.show(&what);
                Response::ok(json!({"ok": true}))
            }
            _ => Response::Json(json!({"ok": false, "error": "not found"}), 404),
        })
    }

    fn watch(self: &Arc<Self>, req: &Request) -> Result<Response, Error> {
        let width = req.q("width").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        let v = Arc::new(Viewer::new(width, req.q("check").map_or(false, wire::text_flag)));
        {
            let mut work = self.work.lock().unwrap();
            self.push(&mut work, &v, true)?;       // the whole picture first, so the host starts from it
        }
        {
            let mut s = self.state.lock().unwrap();
            if let Some(old) = s.viewer.replace(v.clone()) {
                old.close();
            }
        }
        let (me, pv) = (self.clone(), v.clone());
        std::thread::spawn(move || me.pushing(pv));
        let me = self.clone();
        Ok(Response::Stream(PICTURES, Box::new(move |write: Writer| {
            while v.open() {
                if let Some(m) = v.take(5.0) {
                    let ok = write(&m);
                    v.done();
                    if !ok {
                        break;
                    }
                } else if !write(&[0, 0, 0, 0]) {     // a heartbeat: finds a host that has gone away
                    break;
                }
            }
            v.close();
            let mut s = me.state.lock().unwrap();
            if s.viewer.as_ref().map_or(false, |x| Arc::ptr_eq(x, &v)) {
                s.viewer = None;
            }
        })))
    }

    fn redraw_count(&self) -> usize {
        self.desktop.redraws().map_or(0, |r| r.now().0)
    }

    fn grabber(&self) -> Grab {
        let d = self.desktop.clone();
        Arc::new(move || d.grab())
    }

    /// The screen for the host: the picture, the screen's size, the windows, the focus and the clock. Called
    /// holding `work`.
    fn reading(&self, work: &mut Work, shot: Option<(Arc<Frame>, usize)>, ask: PictureAsk, elements: bool)
        -> Result<Answer, Error> {
        let t0 = monotonic();
        let (frame, shows) = match shot {
            Some(s) => s,
            None => {
                let count = self.redraw_count();
                (Arc::new(self.desktop.grab()?), count)
            }
        };
        self.state.lock().unwrap().seen = Some((frame.clone(), shows));
        let picture = Arc::new(self.desktop.composed(&frame, ask.width)?);
        let viewer = if ask.tiles && ask.push { self.watching(ask.width) } else { None };
        let (mut out, strip) = if let Some(v) = viewer {
            let base = work.sent.as_ref().map_or(0, |s| s.0);
            let (head, bytes) = self.squares(work, &picture, base, v.check)?;
            v.send(&head, &bytes);
            (obj(json!({"pushed": true, "frame": head["frame"]})), None)
        } else if ask.tiles {
            let (head, bytes) = self.squares(work, &picture, ask.base, ask.check)?;
            (head, Some(bytes))
        } else {
            (self.whole(&picture, ask.jpeg)?, None)
        };
        let t1 = monotonic();
        let (w, h, scale) = self.desktop.screen();
        let (focused, frontmost) = self.desktop.focus();
        let more = json!({"screen": [w, h], "scale": scale, "focused": focused, "frontmost": frontmost,
                          "windows": self.desktop.windows(), "picture_ms": millis(t1 - t0),
                          "clock": wire::wall_clock(), "tz": wire::time_zone()});
        for (k, v) in obj(more) {
            out.entry(k).or_insert(v);
        }
        if elements {
            out.insert("elements".into(), Value::Array(self.desktop.elements()));
        }
        out.insert("ms".into(), json!(millis(monotonic() - t0)));
        Ok((out, strip))
    }

    /// The whole picture as JPEG or PNG, base64 in the JSON.
    fn whole(&self, picture: &Frame, jpeg: bool) -> Result<Json, Error> {
        let image = self.desktop.encode(picture, if jpeg { Format::Jpeg } else { Format::Png })?;
        Ok(obj(json!({"image": base64(&image), "format": format_of(&image)})))
    }

    /// The squares of the picture that changed since picture `base` (all of them when that is not the one last
    /// sent, or is of another size), written in bands on several cores at once, with each band's length in
    /// "parts". None changed: the picture is the one sent, under its number. Called holding `work`.
    fn squares(&self, work: &mut Work, picture: &Arc<Frame>, base: i64, check: bool) -> Result<(Json, Vec<u8>), Error> {
        let size = json!([picture.width, picture.height]);
        let mut tiles = None;
        if let Some((id, sent)) = &work.sent {
            if *id == base && sent.width == picture.width && sent.height == picture.height {
                let t = changed_tiles(sent, picture);
                if t.is_empty() {
                    let mut head = obj(json!({"frame": base, "base": base, "format": "png", "tiles": [], "size": size}));
                    if check {
                        head.insert("sum".into(), json!(rgb_sum(picture)));
                    }
                    return Ok((head, Vec::new()));
                }
                tiles = Some(t);
            }
        }
        let (columns, rows) = tile_grid(picture.width, picture.height);
        let these = tiles.clone().unwrap_or_else(|| (0..columns * rows).collect());
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let desktop = &self.desktop;
        let (bytes, parts) = written(&strip(picture, &these), cores, &|b: &Frame| desktop.encode(b, Format::Png))?;
        let id = work.next_picture;
        work.next_picture += 1;
        work.sent = Some((id, picture.clone()));
        let mut head = obj(json!({"frame": id, "base": if tiles.is_none() { 0 } else { base }, "format": format_of(&bytes),
                                  "parts": parts, "size": size}));
        head.insert("tiles".into(), tiles.map_or(json!("all"), |t| json!(t)));
        if check {
            head.insert("sum".into(), json!(rgb_sum(picture)));
        }
        Ok((head, bytes))
    }

    /// The host watching, when it takes pictures of this width.
    fn watching(&self, width: usize) -> Option<Arc<Viewer>> {
        let s = self.state.lock().unwrap();
        s.viewer.as_ref().filter(|v| v.open() && v.width == width).cloned()
    }

    /// The screen now, pushed to a watching host as the squares that changed (every square with `all`); nothing
    /// when none did. Called holding `work`.
    fn push(&self, work: &mut Work, v: &Viewer, all: bool) -> Result<(), Error> {
        let picture = Arc::new(self.desktop.composed(&self.desktop.grab()?, v.width)?);
        let base = if all { 0 } else { work.sent.as_ref().map_or(0, |s| s.0) };
        let (head, bytes) = self.squares(work, &picture, base, v.check)?;
        if all || head["tiles"].as_array().map_or(false, |t| !t.is_empty()) {
            v.send(&head, &bytes);
        }
        Ok(())
    }

    /// While a host watches: each time the screen is redrawn and then holds still for rest::LOOK_REST (or has gone
    /// on being redrawn for rest::PUSH_EVERY), the squares that changed go to it, once the last picture is through.
    /// Without redraws the screen is looked at every rest::PUSH_EVERY.
    fn pushing(self: Arc<Self>, v: Arc<Viewer>) {
        let mut count = self.redraw_count();
        while v.open() {
            if let Some(redraws) = self.desktop.redraws() {
                if redraws.now().0 == count {
                    redraws.wait(count, 1.0);
                    continue;
                }
                let first = monotonic();
                while v.open() {
                    let (c, at) = redraws.now();
                    let t = monotonic();
                    if t - at >= rest::LOOK_REST || t - first >= rest::PUSH_EVERY {
                        count = c;
                        break;
                    }
                    redraws.wait(c, (at + rest::LOOK_REST).min(first + rest::PUSH_EVERY) - t);
                }
            } else {
                std::thread::sleep(Duration::from_secs_f64(rest::PUSH_EVERY));
            }
            v.drained(5.0);
            if !v.open() || !self.watching(v.width).map_or(false, |w| Arc::ptr_eq(&w, &v)) {
                return;
            }
            let mut work = self.work.lock().unwrap();
            let _ = self.push(&mut work, &v, false);
        }
    }

    /// Run an action's steps in order: a wait inside a seq is a pause.
    fn perform(&self, a: &Action) -> Result<(), Error> {
        for step in a.steps() {
            if step.kind == "wait" {
                std::thread::sleep(Duration::from_secs_f64(step.number("seconds").unwrap_or(0.0).clamp(0.0, 60.0)));
            } else {
                self.desktop.perform(&step)?;
            }
        }
        Ok(())
    }

    fn run(self: &Arc<Self>, req: Json) -> Result<Answer, Error> {
        let watch = wire::number(req.get("watch")).unwrap_or(0.0);
        let action = match req.get("action") {
            Some(v) if !v.is_null() => Some(Action::from_json(v)?),
            _ => None,
        };
        if action.as_ref().map_or(false, |a| a.kind == "wait") {
            return bad(r#"a wait is {"watch": seconds}"#);
        }
        if let Some(Value::Object(show)) = req.get("show") {   // the overlay goes up as the action starts, in one call
            self.desktop.show(show);
        }
        let mut work = self.work.lock().unwrap();
        self.rested();                                        // a screen still coming to rest after a look ends first
        if wire::flag(req.get("look")) && watch == 0.0 {
            return self.act_and_look(&mut work, action.as_ref(), PictureAsk::from_body(&req));
        }
        let settle = wire::flag(req.get("settle"));
        let last = self.state.lock().unwrap().seen.clone();
        let before = match last {
            Some(seen) if watch > 0.0 => Some(seen),          // a wait runs from the picture the model decided on
            _ if settle || watch > 0.0 => {
                let count = self.redraw_count();
                Some((Arc::new(self.desktop.grab()?), count))
            }
            _ => None,
        };
        if let Some(a) = &action {
            self.perform(a)?;
        }
        let mut out = obj(json!({"ok": true, "waited": 0.0, "changed": false}));
        if let Some((frame, count)) = before {
            let mut r = Rest::new(frame, count, self.desktop.redraws(), self.grabber());
            let waited = if watch > 0.0 {
                r.until(rest::REST, watch, watch + rest::LONGEST)?
            } else {
                r.until(rest::REST, rest::NO_CHANGE, rest::LONGEST)?
            };
            out.insert("waited".into(), json!(waited));
            out.insert("changed".into(), json!(r.changed));
            out.insert("grabs".into(), json!(r.grabs));
        }
        Ok((out, None))
    }

    /// Run an action and look at the screen as soon as it has taken effect: once it has changed and held still for
    /// rest::LOOK_REST, or not changed for rest::LOOK_NO_CHANGE. A thread goes on watching until the screen comes
    /// to rest, and /settled says whether it moved on from the look. Called holding `work`.
    fn act_and_look(self: &Arc<Self>, work: &mut Work, action: Option<&Action>, ask: PictureAsk) -> Result<Answer, Error> {
        let t0 = monotonic();
        let count = self.redraw_count();
        let before = Arc::new(self.desktop.grab()?);
        let t1 = monotonic();
        if let Some(a) = action {
            self.perform(a)?;
        }
        let t2 = monotonic();
        let mut r = Rest::new(before, count, self.desktop.redraws(), self.grabber());
        let waited = r.until(rest::LOOK_REST, rest::LOOK_NO_CHANGE, rest::LONGEST)?;
        let look = r.latest.clone();                          // small changes too: a ticked box, a digit typed
        let (grabs, was_changed) = (r.grabs, r.changed);
        let (reading, strip) = self.reading(work, Some((look.clone(), r.seen)), ask, false)?;
        let resting = Arc::new(Resting { answer: Mutex::new(None), cond: Condvar::new() });
        self.state.lock().unwrap().resting = Some(resting.clone());
        std::thread::spawn(move || {
            let answer = match r.until(rest::REST, rest::AFTER_LOOK_NO_CHANGE, rest::LONGEST) {
                Ok(more) => json!({"moved": changed(&r.latest, &look, rest::SMALL), "waited": more,
                                   "changed": r.changed, "grabs": r.grabs}),
                Err(_) => json!({"moved": true, "waited": 0.0, "changed": true}),
            };
            resting.finish(obj(answer));
        });
        let out = json!({"ok": true, "waited": waited, "changed": was_changed, "grabs": grabs, "look": reading,
                         "phases": {"before": millis(t1 - t0), "act": millis(t2 - t1)}});
        Ok((obj(out), strip))
    }

    /// The answer for the last look, once its screen has come to rest (at once when there is none).
    fn rested(&self) -> Json {
        let r = self.state.lock().unwrap().resting.clone();
        r.and_then(|r| r.wait(10.0)).unwrap_or_else(|| obj(json!({"moved": false, "waited": 0.0, "changed": false})))
    }
}

/// An answer carrying squares goes as its JSON, a newline and the squares' bytes as they are, with no base64; any
/// other as JSON.
fn answer((d, strip): Answer) -> Response {
    match strip {
        Some(bytes) => {
            let mut body = wire::encode(&Value::Object(d));
            body.push(b'\n');
            body.extend(bytes);
            Response::Bytes(SQUARES, body)
        }
        None => Response::ok(Value::Object(d)),
    }
}
