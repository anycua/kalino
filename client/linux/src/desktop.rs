use crate::access::{self, Access, Acted, Near};
use crate::apps;
use crate::audio;
use crate::control::Control;
use crate::input;
use crate::marks::Marks;
use crate::screen::Screen;
use crate::wayland::Wayland;
use kalino_agent_core::{
    action::Action,
    app::App,
    controls,
    desktop::Desktop,
    frame::{shrink, Frame},
    hand::obj,
    picture::{encode, Format},
    rest::Redraws,
    wire::{unable, Error, Json},
};
use serde_json::{json, Value};
use std::process::{Command, Stdio};
use std::sync::{atomic::Ordering::SeqCst, Arc, OnceLock};
use std::time::Duration;

pub struct X11 {
    pub screen: Arc<Screen>,
    pub marks: Marks,
    pub control: Arc<Control>,
}

pub enum Backend {
    X11(X11),
    Wayland(Arc<Wayland>),
}

pub struct Linux {
    pub backend: Backend,
    pub access: Access,
    pub app: OnceLock<Arc<App>>,
}

impl Desktop for Linux {
    fn window_focused(&self, focused: bool) {
        if let Backend::Wayland(w) = &self.backend {
            w.panel_focused.store(focused, SeqCst);
        }
    }
    fn monitors_hand(&self) -> bool {
        matches!(self.backend, Backend::X11(_))
    }
    fn interrupt(&self) {
        if let Backend::Wayland(w) = &self.backend {
            w.interrupt();
        }
    }
    fn generation(&self) -> u64 {
        match &self.backend {
            Backend::X11(x) => x.control.generation.load(SeqCst),
            Backend::Wayland(w) => w.generation.load(SeqCst),
        }
    }
    fn observed(&self, generation: u64) {
        match &self.backend {
            Backend::X11(x) => x.control.observed.store(generation, SeqCst),
            Backend::Wayland(w) => w.observed.store(generation, SeqCst),
        }
    }
    fn check_input(&self, generation: u64) -> Result<(), Error> {
        if self.generation() != generation {
            return unable("input interrupted");
        }
        match &self.backend {
            Backend::X11(x) => x.control.check(),
            Backend::Wayland(w) => w.check_input(),
        }
    }
    fn redraws(&self) -> Option<Arc<Redraws>> {
        match &self.backend {
            Backend::X11(x) => x.screen.redraws.clone(),
            Backend::Wayland(_) => None,
        }
    }
    fn grab(&self) -> Result<Frame, Error> {
        match &self.backend {
            Backend::X11(x) => x.screen.grab(),
            Backend::Wayland(w) => w.grab(),
        }
    }
    fn perform_in(&self, a: &Action, run: kalino_agent_core::desktop::Run<'_>) -> Result<(), Error> {
        match &self.backend {
            Backend::Wayland(w) => w.perform_in(a, &self.access, run),
            Backend::X11(_) => self.perform(a),
        }
    }
    fn perform(&self, a: &Action) -> Result<(), Error> {
        let x = match &self.backend {
            Backend::Wayland(w) => return w.perform(a, &self.access),
            Backend::X11(x) => x,
        };
        if !a.target.is_empty() && matches!(a.kind.as_str(), "click" | "type" | "press" | "select" | "set_value") {
            return self.by_ref(a);
        }
        let mut lent = x.control.action.lock().unwrap();
        let mut run = || input::perform(a, &x.control, &mut lent, &x.screen);
        let r = match a.kind.as_str() {
            "click" | "move" | "drag" | "scroll" | "mouse_down" | "mouse_up" => {
                x.screen.through(run)
            }
            _ => run(),
        };
        if lent.any() {
            x.control.give_keys_back_later()
        }
        if r.is_err() {
            x.control.release_all()
        } else if a.kind == "click" {
            x.marks.click(a.point());
        }
        r
    }
    fn composed(&self, f: &Frame, width: usize) -> Result<Frame, Error> {
        Ok(match &self.backend {
            Backend::X11(x) => x.screen.compose(f, width),
            Backend::Wayland(w) => {
                let logical = w.size.0 as usize;
                shrink(f, if width == 0 { logical } else { width.min(logical) })
            }
        })
    }
    fn encode(&self, f: &Frame, fmt: Format) -> Result<Vec<u8>, Error> {
        encode(f, fmt).map_err(Error::Unable)
    }
    fn windows(&self) -> Vec<Value> {
        match &self.backend {
            Backend::X11(x) => x.screen.windows(),
            Backend::Wayland(_) => Vec::new(), // no global z-order or window bounds
        }
    }
    fn focus(&self) -> (String, String) {
        match &self.backend {
            Backend::X11(x) => x.screen.focus(),
            Backend::Wayland(_) => self.access.active(),
        }
    }
    fn reads_elements(&self) -> bool {
        matches!(self.backend, Backend::X11(_))
    }
    /// The focused window's controls, with its app's open menus and popups, read through AT-SPI as the walk of
    /// kalino_agent_core::controls reads them (Access::elements); nothing where the window cannot be told apart by
    /// its title, as for GET /near.
    fn elements(&self) -> (Vec<Value>, bool) {
        let windows = self.windows();
        let Some(window) = self.focused(&windows) else {
            return (Vec::new(), false);
        };
        let title = window["title"].as_str().unwrap_or_default();
        if title.is_empty() || windows.iter().filter(|w| w["title"] == title).count() != 1 {
            return (Vec::new(), false);
        }
        let (sw, sh, _) = self.screen();
        let middle = |p: &str, l: &str| (window[p].as_i64().unwrap_or(0) + window[l].as_i64().unwrap_or(0) / 2) as i32;
        self.access.elements((middle("x", "w"), middle("y", "h"), title), (sw, sh), &|x, y, t| lands(&windows, x, y, t))
    }
    fn reads_controls(&self) -> bool {
        matches!(self.backend, Backend::X11(_))
    }
    fn element_at(&self, x: i32, y: i32) -> Option<Value> {
        if !self.reads_controls() { return None; }
        let windows = self.windows();
        let title = front(&windows, x, y)
            .and_then(|w| w["title"].as_str())
            .unwrap_or_default();
        Some(self.access.read(x, y, title, None))
    }
    /// A reach that covers the screen reads the window with the keyboard's focus whole
    /// (controls::covers), from any point, NO_POINT too; never one of the agent's own.
    fn near(&self, x: i32, y: i32, reach: i32, budget: Option<Duration>) -> Option<Value> {
        if !self.reads_controls() { return None; }
        let windows = self.windows();
        let (sw, sh, _) = self.screen();
        let empty = || Some(json!({"near":[],"ms":0}));
        let whole = controls::covers(x.into(), y.into(), reach.into(), sw, sh);
        let found = if whole {
            self.focused(&windows)
        } else {
            front(&windows, x, y)
        };
        let Some(window) = found else {
            return empty();
        };
        let title = window["title"].as_str().unwrap_or_default();
        if title.is_empty()
            || (!whole && (x < 0 || y < 0 || x as f64 >= sw || y as f64 >= sh || reach as f64 > sw))
            || windows.iter().filter(|w| w["title"] == title).count() != 1
        {
            return empty();
        }
        // read whole from the window's middle, which the reach takes in all of it from
        let middle = |p: &str, l: &str| (window[p].as_i64().unwrap_or(0) + window[l].as_i64().unwrap_or(0) / 2) as i32;
        let (u, v) = if whole { (middle("x", "w"), middle("y", "h")) } else { (x, y) };
        let ask = Near { reach, budget, screen: (sw as i32, sh as i32), whole };
        let mut answer = self.access.read(u, v, title, Some(ask));
        let current = self.windows();
        let still = if whole { current.contains(window) } else { front(&current, u, v) == Some(window) };
        if !still {
            return empty();
        }
        if let Some(items) = answer["near"].as_array_mut() {
            items.retain(|item| {
                if item[access::POPUP] == true {
                    return true; // over the windows of X, where they cannot be told apart
                }
                let f = &item["frame"];
                let center = |p: &str, w: &str| {
                    (f[p].as_f64().unwrap_or_default() + f[w].as_f64().unwrap_or_default() * 0.5)
                        .round_ties_even() as i32
                };
                let (u, v) = (center("x", "w"), center("y", "h"));
                u >= 0
                    && v >= 0
                    && (u as f64) < sw
                    && (v as f64) < sh
                    && front(&current, u, v) == Some(window)
            });
            for item in items.iter_mut().filter_map(Value::as_object_mut) {
                item.shift_remove(access::POPUP);
            }
        }
        Some(answer)
    }
    fn screen(&self) -> (f64, f64, f64) {
        match &self.backend {
            Backend::X11(x) => {
                let (w, h) = x.screen.size().unwrap_or_default();
                (w.into(), h.into(), 1.)
            }
            Backend::Wayland(w) => w.size,
        }
    }
    fn health(&self) -> Json {
        let (session, input, ready) = match &self.backend {
            Backend::X11(_) => ("x11", "xtest", true),
            Backend::Wayland(w) => ("wayland", w.input(), w.check().is_ok()),
        };
        let missing = if ready { vec![] } else { vec!["screen", "input"] };
        let mut health = obj(json!({"platform":"Linux", "session":session, "apps":true, "dock":apps::dock(),
                   "input":input, "missing":missing, "input_monitoring":self.monitors_hand(),
                   "permissions":{"screen":ready, "input":ready, "microphone":self.has_microphone()}}));
        if let Backend::Wayland(w) = &self.backend {
            health.insert("screen_streams".into(), json!(w.stream_count()));
            if let Some(bounds) = w.monitor_bounds() {
                health.insert("monitor_bounds".into(), json!(bounds));
            }
        }
        health
    }
    fn show(&self, what: &Json) {
        if let Some(app) = self.app.get() {
            // A portal capture includes our own window. Only show it when the
            // user requests it (--app, tray or relaunch), never on a chat update.
            match self.backend {
                Backend::Wayland(_) => app.update(what),
                Backend::X11(_) => app.show(what),
            }
        }
    }
    fn open(&self, url: &str) -> bool {
        Command::new("xdg-open").arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
    }
    fn has_microphone(&self) -> bool {
        audio::has_microphone()
    }
    fn microphone(&self, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
        audio::microphone(take)
    }
    fn has_playing(&self) -> bool {
        audio::has_playing()
    }
    fn playing(&self, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
        audio::playing(take)
    }
}

impl Linux {
    /// The focused window; where that is none listed (a popup of its own has the focus), the frontmost one; never one
    /// of the agent's own.
    fn focused<'w>(&self, windows: &'w [Value]) -> Option<&'w Value> {
        let (focused, _) = self.focus();
        let listed = windows.iter().filter(|w| !mine(w));
        listed.clone().find(|w| w["id"] == focused.as_str()).or_else(|| listed.clone().next())
    }

    /// An action on a control of the list, found again by its ref (the action's target, Access::act): a click where
    /// it shows (a press, a select or typing that AT-SPI cannot do there clicks it too, plainly), or what AT-SPI does
    /// to it; typing then goes where the keyboard is.
    fn by_ref(&self, a: &Action) -> Result<(), Error> {
        let windows = self.windows();
        let (sw, sh, _) = self.screen();
        if let Acted::At(x, y) = self.access.act(a, (sw, sh), &|x, y, t| lands(&windows, x, y, t))? {
            let mut click = Action::new("click", "", if a.kind == "click" { a.args.clone() } else { Json::new() });
            click.args.insert("x".into(), json!(x.round()));
            click.args.insert("y".into(), json!(y.round()));
            click.window = a.window.clone();
            self.perform(&click)?;
        }
        if a.kind == "type" {
            let mut typing = a.clone();
            typing.target.clear();
            return self.perform(&typing);
        }
        Ok(())
    }
}

/// Whether a window is one of the agent's own.
fn mine(w: &&Value) -> bool {
    w["pid"].as_u64() == Some(std::process::id().into())
}

/// Whether a click at (x, y) lands in the window of that title: the first window there, front to back, the agent's own
/// looked through (a click goes through them).
fn lands(windows: &[Value], x: f64, y: f64, title: &str) -> bool {
    windows.iter().filter(|w| !mine(w)).find(|w| holds(w, x as i64, y as i64)).map_or(false, |w| w["title"] == title)
}

fn front(windows: &[Value], x: i32, y: i32) -> Option<&Value> {
    windows.iter().find(|w| holds(w, x.into(), y.into()))
}

/// Whether a window's box holds the point (x, y).
fn holds(w: &Value, x: i64, y: i64) -> bool {
    let pos = |k: &str| w[k].as_i64().unwrap_or(0);
    (pos("x")..pos("x") + pos("w")).contains(&x) && (pos("y")..pos("y") + pos("h")).contains(&y)
}
