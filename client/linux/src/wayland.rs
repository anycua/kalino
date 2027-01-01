//! The desktop on Wayland (GNOME): one portal session for the screen and EIS or portal input (portal, eis),
//! whose stream PipeWire hands over (pipewire); the controls through AT-SPI as on X11 (access), each window's place
//! on the screen from GNOME Shell's stage (stage), and an action by a control's ref done by AT-SPI itself where it can
//! be (access::Way::Named). Text the keyboard may lack goes through AT-SPI where the field supports it. Kalino's
//! own window runs under XWayland (main), where it can be placed and kept above; no ring marks a click here.
//!
//! What it cannot do without a GNOME Shell extension: hear Esc (Kalino's window has its Stop), or bring another
//! application's window to the front. The user's hand on the mouse or keyboard between Kalino's actions is seen all
//! the same (the pointer on the stream, Mutter's idle monitor for keys and buttons).

use crate::access::{self, Access, Acted, Atspi, Dbus, Focus, Node, Placing, Top};
use crate::apps;
use crate::audio;
use crate::ime;
use crate::keysyms::{modifier, symbol};
use crate::pipewire::{Capture, Pointer};
use crate::portal::{self, Refused, Session};
use crate::stage::{self, Box4};
use kalino_agent_core::{
    action::{notches, Action},
    agent::Agent,
    app::App,
    desktop::Desktop,
    display::Display,
    frame::{shrink, Frame},
    hand::obj,
    keys::{self, Typed},
    lang,
    picture::{encode, Format},
    rest::Redraws,
    wire::{bad, unable, Error, Json},
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicU64, Ordering::SeqCst},
    Arc, Mutex, MutexGuard, OnceLock, Weak,
};
use std::time::{Duration, Instant};
use xkeysym::{key, Keysym};
use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

/// The one display's name: the portal's stream of the monitor the user picked.
const DISPLAY: &str = "portal";
/// evdev's buttons, as the portal takes them.
const LEFT: i32 = 0x110;
const RIGHT: i32 = 0x111;
const MIDDLE: i32 = 0x112;
/// How long the windows are read for (tops, the stage).
const WINDOWS_BUDGET: Duration = Duration::from_millis(600);
/// How long a reading of the windows stands for them (one look asks for them and for the focus apart); none past an
/// action.
const FRESH: Duration = Duration::from_millis(100);
/// How often the user's hand is looked for.
const WATCH: Duration = Duration::from_millis(100);
/// How far the idle monitor's answers wander from the time between them.
const WANDER: u64 = 100;
/// Input the idle monitor says came within this of Kalino's own is Kalino's: the portal hands it to the compositor a
/// while after Kalino sends it, longer on a busy machine.
const OWN: Duration = Duration::from_millis(400);
/// How long an application takes to hear that the clipboard is another's.
const HEARD: Duration = Duration::from_millis(150);
/// How long Mutter's word on the monitors stands.
const MONITORS_FRESH: Duration = Duration::from_secs(2);
/// Applications whose paste is Ctrl+Shift+V (terminals), by a word of their name.
const TERMINALS: [&str; 9] = ["terminal", "kgx", "console", "ptyxis", "konsole", "tilix", "alacritty", "kitty", "xterm"];

// What the user is told, in English: each is put into the user's language where it is said (lang::tr).
pub const ASK: &str = "GNOME now asks to share the screen with Kalino: pick the screen, switch on \"Allow Remote \
                       Interaction\", keep \"Remember This Selection\" ticked, and press Share.";
pub const SAID_NO: &str = "Screen sharing was not allowed, so Kalino cannot work on this desktop. Restart Kalino to be \
                           asked again.";
pub const NO_ANSWER: &str = "The GNOME screen sharing dialog was not answered. Restart Kalino to be asked again.";
pub const NO_PORTAL: &str = "Kalino could not open screen sharing on this desktop ({why}). It needs GNOME 46 or later \
                             with xdg-desktop-portal-gnome and PipeWire; or log in with an Xorg session.";
pub const NO_HANDS: &str = "Kalino can see the screen but cannot use the mouse and keyboard: \"Allow Remote \
                            Interaction\" was off. Restart Kalino and turn it on.";

/// A key or a button Kalino holds down.
#[derive(Clone, Copy, PartialEq)]
enum Held {
    Key(u32),
    Button(i32),
}

/// The portal session and the stream of its monitor.
struct Live {
    session: Session,
    capture: Capture,
}

#[derive(Default)]
enum Target {
    #[default]
    Current,
    Field(Node),
    // A Tab should work without accessibility. Keep even a failed probe so a subsequent
    // Unicode write cannot silently use whichever field still has focus.
    AfterTab(Result<Focus, Error>),
}

impl Target {
    fn resolve(self, access: &Access) -> Result<Option<Node>, Error> {
        match self {
            Self::Current => Ok(None),
            Self::Field(node) => Ok(Some(node)),
            Self::AfterTab(from) => access.after_tab(from?).map(Some),
        }
    }

    fn before_tab(self, access: &Access, window: &str) -> Result<Focus, Error> {
        access.before_tab(window, self.resolve(access)?.as_ref())
    }
}

#[derive(Default)]
struct Actions {
    observed: AtomicU64,
    next: Mutex<Target>,
}

impl Actions {
    // A read-ahead observation can land between a click or Tab and the next type.
    fn observed(&self, generation: u64) {
        if self.observed.swap(generation, SeqCst) != generation {
            *self.next.lock().unwrap() = Target::Current;
        }
    }

    fn act(&self, a: &Action, by_ref: impl FnOnce() -> Result<Option<Node>, Error>,
           direct: impl FnOnce(Target) -> Result<Target, Error>) -> Result<(), Error> {
        let mut next = self.next.lock().unwrap();
        let mut previous = std::mem::take(&mut *next);
        if !a.target.is_empty() && matches!(a.kind.as_str(), "click" | "type" | "press" | "select" | "set_value") {
            // The planner sends type(control, text) as click(ref) followed by type(text).
            previous = by_ref()?.map_or(Target::Current, Target::Field);
            if a.kind != "type" {
                *next = previous;
                return Ok(());
            }
        }
        *next = direct(previous)?;
        Ok(())
    }
}

pub struct Wayland {
    bus: Connection,
    live: Mutex<Option<Live>>,
    pub access: Access,
    stage: Mutex<Option<Node>>,
    tops: Mutex<Option<(Instant, Vec<Top>)>>,
    monitor: Mutex<Option<(Instant, (i32, i32), Option<(f64, bool)>)>>,
    redraws: Arc<Redraws>,
    pub app: OnceLock<Arc<App>>,
    agent: OnceLock<Weak<Agent>>,
    generation: AtomicU64,
    actions: Actions,
    held: Mutex<Vec<Held>>,
    sent: Mutex<Instant>,
    pointed: Mutex<Instant>,                    // when Kalino last moved the pointer
    placed: Mutex<Option<(f64, f64)>>,
    starting: Mutex<()>,                        // held while the session is opened again
}

impl Wayland {
    /// The desktop, with its portal session started (GNOME's dialog the first time, then the kept token); the line
    /// the user is told where it cannot be.
    pub fn open() -> Result<Wayland, String> {
        let bus = Connection::session().map_err(|e| lang::tr(NO_PORTAL, &[("why", &e.to_string())]))?;
        let w = Wayland {
            bus, live: Mutex::new(None), access: Access::windowed(), stage: Mutex::new(None), tops: Mutex::new(None),
            monitor: Mutex::new(None),
            redraws: Arc::new(Redraws::new()), app: OnceLock::new(), agent: OnceLock::new(),
            generation: AtomicU64::new(0),
            actions: Actions::default(), held: Mutex::default(), sent: Mutex::new(Instant::now()),
            pointed: Mutex::new(Instant::now()), placed: Mutex::new(None),
            starting: Mutex::new(()),
        };
        w.start(true)?;
        Ok(w)
    }

    /// Open the session, the kept token first (no dialog where it holds), told on the terminal where the dialog is to
    /// come; its stream started.
    fn start(&self, first: bool) -> Result<(), String> {
        let token = portal::kept_token();
        let ask = || {
            if token.is_none() && first {
                eprintln!("{}", lang::tr(ASK, &[]))
            }
        };
        let (session, fd, new) = Session::open(self.bus.clone(), token.as_deref(), &ask).map_err(|e| match e {
            Refused::No => lang::tr(SAID_NO, &[]),
            Refused::Late => lang::tr(NO_ANSWER, &[]),
            Refused::Failed(why) => lang::tr(NO_PORTAL, &[("why", &why)]),
        })?;
        if !session.drives() {
            portal::keep_token(None);
            return Err(lang::tr(NO_HANDS, &[]));
        }
        portal::keep_token(new.as_deref().or(token.as_deref()));
        let capture = Capture::start(fd, session.stream.node, self.redraws.clone())
            .map_err(|why| lang::tr(NO_PORTAL, &[("why", &why)]))?;
        *self.live.lock().unwrap() = Some(Live { session, capture });
        Ok(())
    }

    // The input socket can go away while the stream is still live. End both together, and
    // invalidate actions from the previous observation even if they race the watcher.
    fn retire_closed(&self) {
        let mut live = self.live.lock().unwrap();
        if !live.as_ref().is_some_and(|l| l.session.closed()) {
            return;
        }
        self.generation.fetch_add(1, SeqCst);
        self.held.lock().unwrap().clear();
        *self.placed.lock().unwrap() = None;
        // A request can find the disconnect before the watcher. Report the takeover once,
        // while the same lock still prevents another caller from replacing the session.
        if let Some(agent) = self.agent.get().and_then(Weak::upgrade) {
            agent.hand.moved(true);
        }
        *live = None;
    }

    /// The session, opened again (with the kept token, so no dialog) where the user ended the last one; by one
    /// caller at a time, the others then finding it open.
    fn live(&self) -> Result<MutexGuard<'_, Option<Live>>, Error> {
        let ended = || self.live.lock().unwrap().as_ref().map_or(true, |l| l.session.closed());
        if ended() {
            let _one = self.starting.lock().unwrap();
            if ended() {
                self.retire_closed();
                self.start(false).map_err(Error::Unable)?;
            }
        }
        Ok(self.live.lock().unwrap())
    }

    /// The size of the stream's frames: the space actions are in, a pixel each (Mutter takes the pointer in them).
    fn size(&self) -> (f64, f64) {
        self.live.lock().unwrap().as_ref().map_or((0.0, 0.0), size_of)
    }

    fn check(&self) -> Result<(), Error> {
        if self.generation.load(SeqCst) != self.actions.observed.load(SeqCst) {
            return unable("user took over; observe again");
        }
        Ok(())
    }

    /// The windows the applications show (Access::tops), read again where the last reading is older than FRESH.
    fn tops(&self) -> Vec<Top> {
        let mut kept = self.tops.lock().unwrap();
        if let Some((_, tops)) = kept.as_ref().filter(|(at, _)| at.elapsed() < FRESH) {
            return tops.clone();
        }
        let tops = self.access.tops(WINDOWS_BUDGET);
        *kept = Some((Instant::now(), tops.clone()));
        tops
    }

    /// The windows' reading forgotten: an action may have changed them.
    fn forget_tops(&self) {
        *self.tops.lock().unwrap() = None;
    }

    /// The windows the applications show, each with where it is on the screen where the stage tells it (its box in
    /// the frames' pixels, and how its own coordinates are placed there), the frontmost first; Kalino's own left out.
    fn placed_tops(&self) -> Vec<(Top, Option<(Box4, Placing)>)> {
        let mine = std::process::id();
        let tops: Vec<Top> = self.tops().into_iter().filter(|t| t.pid != Some(mine)).collect();
        let boxes = self.boxes();
        let on = self.stage_on_frames();
        // the active window first, so two of one size give it the frontmost box
        let mut order: Vec<usize> = (0..tops.len()).collect();
        order.sort_by_key(|&i| !tops[i].active);
        let frames: Vec<Box4> = tops.iter().map(|t| Placing { by: (0.0, 0.0), k: on.app }.place(t.frame)).collect();
        let found: Vec<Option<(usize, (Box4, Placing))>> = stage::place(&frames, &order, &boxes).into_iter()
            .map(|f| f.map(|(b, at)| (b, (on.place(boxes[b]), on.window(at))))).collect();
        let mut out: Vec<(usize, Top, Option<(Box4, Placing)>)> = tops.into_iter().zip(found)
            .map(|(t, f)| (f.map_or(usize::MAX, |f| f.0), t, f.map(|f| f.1))).collect();
        out.sort_by_key(|(b, t, _)| (*b, !t.active));
        out.into_iter().map(|(_, t, f)| (t, f)).collect()
    }

    /// How the stage's coordinates come to the frames' pixels (OnFrames): the monitor's place on the stage and its
    /// size there are the stream's; its scale, and whether the stage counts physical pixels, Mutter's.
    fn stage_on_frames(&self) -> OnFrames {
        let Some((at, logical, frame)) = self.live.lock().unwrap().as_ref()
            .map(|l| (l.session.stream.position.unwrap_or_default(), l.session.stream.size, size_of(l))) else {
            return OnFrames::plain();
        };
        let mut kept = self.monitor.lock().unwrap();
        let said = match kept.as_ref() {
            Some((when, was, said)) if *was == at && when.elapsed() < MONITORS_FRESH => *said,
            _ => {
                let said = monitor(&self.bus, at);
                *kept = Some((Instant::now(), at, said));
                said
            }
        };
        OnFrames::of(at, logical, frame, said)
    }

    /// The windows' boxes on GNOME Shell's stage, the frontmost first.
    fn boxes(&self) -> Vec<Box4> {
        let mut group = self.stage.lock().unwrap();
        self.access.with_bus(|bus| {
            let bus = &Dbus(bus.0, access::SCREEN);        // the shell's boxes are the screen's own
            if group.is_none() {
                let apps = bus.children(&access::registry()).ok()?;
                *group = stage::group(bus, &apps);
            }
            // An absent stage does not invalidate the accessibility connection or its focus registration.
            let Some(node) = group.as_ref() else { return Some(Vec::new()) };
            let found = stage::boxes(bus, node);
            if found.is_empty() {
                *group = None;
            }
            Some(found)
        }).unwrap_or_default()
    }

    fn pressed(&self, s: &Session, held: Held, down: bool) -> Result<(), Error> {
        self.check()?;
        let sent = match held {
            Held::Key(k) => s.key(k, down),
            Held::Button(b) => s.button(b, down),
        };
        *self.sent.lock().unwrap() = Instant::now();
        sent.map_err(Error::Unable)?;
        let mut all = self.held.lock().unwrap();
        all.retain(|h| *h != held);
        if down {
            all.push(held);
        }
        Ok(())
    }

    fn tap(&self, s: &Session, sym: u32) -> Result<(), Error> {
        self.pressed(s, Held::Key(sym), true)?;
        self.pressed(s, Held::Key(sym), false)
    }

    fn pointer_to(&self, s: &Session, x: f64, y: f64, size: (f64, f64)) -> Result<(), Error> {
        self.check()?;
        let sent = s.pointer(x, y, size);
        *self.sent.lock().unwrap() = Instant::now();
        *self.pointed.lock().unwrap() = Instant::now();
        *self.placed.lock().unwrap() = Some((x, y));
        sent.map_err(Error::Unable)
    }

    /// Let go of all Kalino holds (a takeover, an action that failed).
    fn release_all(&self) {
        let held: Vec<Held> = std::mem::take(&mut *self.held.lock().unwrap());
        self.let_go(held, &self.live.lock().unwrap());
    }

    fn let_go(&self, held: Vec<Held>, live: &Option<Live>) {
        if let Some(live) = live.as_ref() {
            for h in held.into_iter().rev() {
                let _ = match h {
                    Held::Key(k) => live.session.key(k, false),
                    Held::Button(b) => live.session.button(b, false),
                };
            }
        }
    }

    /// Input of Kalino's own just now that the portal did not carry: the idle monitor's answer to it is not the user's.
    fn own_input(&self) {
        let now = Instant::now();
        *self.sent.lock().unwrap() = now;
        *self.pointed.lock().unwrap() = now;
    }

    /// Printable ASCII and navigation use the session's keyboard. Unicode runs go through Access.
    fn type_text(&self, s: &Session, a: &Action, text: &str, mut next: Target) -> Result<Target, Error> {
        let check = || {
            self.check()?;
            if s.closed() || !s.drives() {
                return unable("remote control is no longer available");
            }
            Ok(())
        };
        for (part, before_unicode) in typing_steps(text) {
            if matches!(part, Typed::Key("tab")) && !before_unicode {
                next = Target::AfterTab(next.before_tab(&self.access, &a.window));
                self.tap(s, key::Tab)?;
                continue;
            }
            let mut target = if before_unicode || matches!(&part, Typed::Text(t) if !keyed(t)) {
                next.resolve(&self.access)?
            } else { None };
            match part {
                Typed::Key("tab") if before_unicode => {
                    let from = self.access.before_tab(&a.window, target.as_ref())?;
                    self.tap(s, key::Tab)?;
                    target = Some(self.access.after_tab(from)?);
                }
                Typed::Key("return") if before_unicode => {
                    target = Some(self.access.return_before_unicode(&a.window, target.as_ref(), || self.tap(s, key::Return))?);
                }
                Typed::Key(k) => self.tap(s, symbol(k)?)?,
                Typed::Text(t) if keyed(&t) => {
                    let _off = ime::off();
                    s.preflight(&t).map_err(Error::Unable)?;
                    let send = || t.chars().try_for_each(|ch| self.tap(s, Keysym::from_char(ch).raw()));
                    if before_unicode {
                        target = Some(self.access.ascii_before_unicode(&a.window, target.as_ref(), t.len(), send)?);
                    } else {
                        send()?;
                    }
                }
                Typed::Text(t) => {
                    self.own_input();                   // an AT-SPI write is Kalino's input, not the user's hand
                    let done = self.access.insert_unicode(&a.window, target.as_ref(), &t, before_unicode, check,
                        |verify| self.paste(s, &t, verify));
                    self.own_input();
                    done?;
                }
            }
            next = target.map_or(Target::Current, Target::Field);
        }
        Ok(if matches!(next, Target::AfterTab(_)) { next } else { Target::Current })
    }

    /// Text put in by the clipboard and Ctrl+V (Ctrl+Shift+V in a terminal), the text the user had on it offered again
    /// after; fails where the application did not take it.
    fn paste(&self, s: &Session, text: &str, verify: &dyn Fn() -> Result<(), Error>) -> Result<(), Error> {
        let terminal = self.tops().into_iter().find(|t| t.active)
            .is_some_and(|t| TERMINALS.iter().any(|w| t.app_name.to_lowercase().contains(w)));
        let combo: &[u32] = if terminal { &[key::Control_L, key::Shift_L, key::v] } else { &[key::Control_L, key::v] };
        s.check_paste(combo).map_err(Error::Unable)?;
        let theirs = s.clipboard_text();
        verify()?;
        s.offer(text).map_err(Error::Unable)?;
        // the application that owned the clipboard hears it lost it a moment later: a paste before then puts in its
        // own old text (trials of 12-29)
        std::thread::sleep(HEARD);
        let before = s.taken();
        let pressed = (|| {
            verify()?; // focus may have changed while the clipboard owner was notified
            for &k in combo {
                self.pressed(s, Held::Key(k), true)?;
            }
            for &k in combo.iter().rev() {
                self.pressed(s, Held::Key(k), false)?;
            }
            Ok::<(), Error>(())
        })();
        let took = pressed.is_ok() && s.taken_after(before);
        if let Some(t) = theirs {
            let _ = s.give_back(&t);
        }
        pressed?;
        if !took {
            return unable("the application did not take the pasted text");
        }
        Ok(())
    }

    fn direct(&self, a: &Action, target: Target) -> Result<Target, Error> {
        let live = self.live()?;
        self.check()?;
        let Some(l) = live.as_ref() else { return unable("no screen") };
        let done = self.hands(a, &l.session, size_of(l), target);
        drop(live);
        if done.is_err() {
            self.release_all();
        }
        done
    }

    /// One action of the pointer and keyboard (act's), on a screen `size` wide and high.
    fn hands(&self, a: &Action, s: &Session, size: (f64, f64), target: Target) -> Result<Target, Error> {
        let text = |k| a.string(k).unwrap_or_default();
        let kind = a.kind.as_str();
        if (a.args.contains_key("x") || a.args.contains_key("y")) && a.point().is_none() {
            return bad("expected both x and y");
        }
        match kind {
            "type" => return self.type_text(s, a, &text("text"), target),
            "key_down" | "key_up" => {
                self.pressed(s, Held::Key(symbol(&text("key"))?), kind == "key_down")?;
                return Ok(Target::Current);
            }
            "activate_app" => return apps::open(&text("app"), self).map(|()| Target::Current),
            "click" | "move" | "drag" | "mouse_down" | "mouse_up" | "keys" | "scroll" => (),
            _ => return unable(format!("unsupported Wayland action: {kind}")),
        }
        let (mods, names) = keys::combo(&text(if kind == "keys" { "combo" } else { "hold" }));
        let syms = names.iter().map(|n| symbol(n)).collect::<Result<Vec<_>, _>>()?;
        let held: Vec<u32> = mods.iter().filter_map(|m| modifier(*m)).collect();
        let point = match a.point() {
            Some((x, y)) => {
                let (w, h) = size;
                if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
                    return bad("point outside screen");
                }
                Some((x, y))
            }
            None => None,
        };
        let button = match text("button").as_str() {
            "" | "left" => LEFT,
            "right" => RIGHT,
            "middle" => MIDDLE,
            _ => return bad("unknown button"),
        };
        let next = if kind == "keys" && tab_combo(&mods, &syms) {
            Target::AfterTab(target.before_tab(&self.access, &a.window))
        } else { Target::Current };
        for &m in &held {
            self.pressed(s, Held::Key(m), true)?;
        }
        if kind == "keys" {
            for &sym in &syms {
                self.pressed(s, Held::Key(sym), true)?;
            }
            for &sym in syms.iter().rev() {
                self.pressed(s, Held::Key(sym), false)?;
            }
        } else {
            if kind == "drag" {
                self.pressed(s, Held::Button(button), true)?;
            }
            if let Some((x, y)) = point {
                if kind == "drag" {
                    let from = self.placed.lock().unwrap().unwrap_or((x, y));
                    for i in 1..=24 {
                        let at = |v: f64, to: f64| v + (to - v) * f64::from(i) / 24.0;
                        self.pointer_to(s, at(from.0, x), at(from.1, y), size)?;
                        std::thread::sleep(Duration::from_millis(12));
                    }
                } else {
                    self.pointer_to(s, x, y, size)?;
                }
            }
            match kind {
                "drag" | "mouse_up" => self.pressed(s, Held::Button(button), false)?,
                "mouse_down" => self.pressed(s, Held::Button(button), true)?,
                "click" => {
                    for i in 0..a.int("count").unwrap_or(1).clamp(1, 10) {
                        if i > 0 {
                            std::thread::sleep(Duration::from_millis(70));
                        }
                        self.pressed(s, Held::Button(button), true)?;
                        self.pressed(s, Held::Button(button), false)?;
                    }
                }
                "scroll" => {
                    let amount = a.int("amount").unwrap_or(0);
                    // the host's amount is up (or right) where more than none; the portal's steps are down (or right)
                    let (axis, steps) = if text("axis") == "h" { (1, notches(amount)) } else { (0, -notches(amount)) };
                    self.check()?;
                    s.scroll(axis, steps as i32).map_err(Error::Unable)?;
                    *self.sent.lock().unwrap() = Instant::now();
                }
                _ => (),
            }
        }
        for &m in held.iter().rev() {
            self.pressed(s, Held::Key(m), false)?;
        }
        Ok(next)
    }

    /// An action on a control of the list, found again by its ref (Access::act_in): what AT-SPI does to it, or a click
    /// where its window's place is known; typing then goes where the keyboard is.
    fn by_ref(&self, a: &Action) -> Result<Option<Node>, Error> {
        let (sw, sh) = self.live()?.as_ref().map_or((0.0, 0.0), size_of);
        self.check()?;
        let tops = self.placed_tops();
        let clear = |x: f64, y: f64, title: &str| clear(&tops, x, y, title);
        let (acted, field) = self.access.act_in(a, (sw, sh), &clear)?;
        if let Acted::At(x, y) = acted {
            let mut click = Action::new("click", "", if a.kind == "click" { a.args.clone() } else { Json::new() });
            click.args.insert("x".into(), json!(x.round()));
            click.args.insert("y".into(), json!(y.round()));
            click.window = a.window.clone();
            self.direct(&click, Target::Current)?;
        }
        // Both GrabFocus and a portal click can return while the old field still has the keyboard.
        if let Some(target) = &field {
            self.access.confirm_focus(target)?;
            self.check()?;
        }
        Ok(field)
    }

    /// Watch for the user's hand and the session's end, and for the signals that end the agent: the takeovers as the
    /// X11 agent's (control::Control::watch) tells them, as far as Wayland lets them be seen.
    pub fn watch(self: Arc<Self>, agent: Arc<Agent>) {
        use signal_hook::{
            consts::{SIGHUP, SIGINT, SIGTERM},
            iterator::Signals,
        };
        let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])
            .unwrap_or_else(|e| kalino_agent_core::launch::fail(&e.to_string()));
        // The agent owns this desktop. Link back before the watcher or the server starts.
        let _ = self.agent.set(Arc::downgrade(&agent));
        let me = self.clone();
        std::thread::spawn(move || {
            if signals.forever().next().is_some() {
                me.generation.fetch_add(1, SeqCst);
                // what an action under way holds is let go of where it can be had at once: the agent ends either way
                if let (Ok(mut held), Ok(live)) = (me.held.try_lock(), me.live.try_lock()) {
                    me.let_go(std::mem::take(&mut *held), &live);
                }
                std::process::exit(0);
            }
        });
        std::thread::spawn(move || {
            let mut before: Option<(u64, Instant)> = None;
            let mut seen: Option<(f64, f64)> = None;           // the pointer at the last look
            loop {
                std::thread::sleep(WATCH);
                self.retire_closed();
                let quiet = self.pointed.lock().unwrap().elapsed() > OWN;        // Kalino's keys move it not
                // the pointer where Kalino did not put it: the user's hand on the mouse, which takes nothing over (the
                // idle monitor counts a move alone at times, and at times not: trials of 12-29)
                let at = self.live.lock().unwrap().as_ref().and_then(|l| l.capture.pointer().at);
                let at = at.map(|(x, y)| (f64::from(x), f64::from(y)));
                let apart = |a: Option<(f64, f64)>, b: Option<(f64, f64)>| match (a, b) {
                    (Some((x, y)), Some((u, v))) => (x - u).abs() > 2.0 || (y - v).abs() > 2.0,
                    _ => false,
                };
                let moving = apart(at, seen);
                seen = at;
                if quiet && apart(at, *self.placed.lock().unwrap()) {
                    *self.placed.lock().unwrap() = at;
                    agent.hand.moved(false);
                }
                let Some(idle) = idle_time(&self.bus) else { continue };
                // input came since the last look where the idle time went down, or where it is less than the time
                // since that look by more than the monitor's answers wander (some 70 ms on a busy machine)
                let came = before.is_some_and(|(b, t)| {
                    let between = t.elapsed().as_millis() as u64;
                    idle < b || (idle < between && idle + WANDER < b + between)
                });
                before = Some((idle, Instant::now()));
                if came && !moving && Duration::from_millis(idle) + OWN < self.sent.lock().unwrap().elapsed() {
                    // keys or buttons of the user's, the pointer still: Kalino's work is theirs now
                    self.generation.fetch_add(1, SeqCst);
                    self.release_all();
                    agent.hand.moved(true);
                }
            }
        });
    }
}

/// The size of a session's frames (Wayland::size).
fn size_of(l: &Live) -> (f64, f64) {
    match l.capture.newest() {
        Ok(f) => (f.width as f64, f.height as f64),
        Err(_) => (f64::from(l.session.stream.size.0), f64::from(l.session.stream.size.1)),
    }
}

fn tab_combo(mods: &[keys::Modifier], syms: &[u32]) -> bool {
    syms == [key::Tab] && matches!(mods, [] | [keys::Modifier::Shift])
}

// Wait for every navigation leading up to an insertion. A trailing Tab can precede a separate type.
pub(crate) fn typing_steps(text: &str) -> impl Iterator<Item = (Typed, bool)> {
    let parts = keys::typing(text);
    let last = parts.iter().rposition(|p| matches!(p, Typed::Text(t) if !keyed(t))).unwrap_or(0);
    parts.into_iter().enumerate().map(move |(i, part)| (part, i < last))
}

/// Whether text goes by keysyms: printable ASCII alone, which every Latin keyboard map has.
pub fn keyed(text: &str) -> bool {
    text.chars().all(|c| (' '..='~').contains(&c))
}

/// How long since the last input of any kind (Mutter's idle monitor), in milliseconds.
fn idle_time(bus: &Connection) -> Option<u64> {
    bus.call_method(Some("org.gnome.Mutter.IdleMonitor"), "/org/gnome/Mutter/IdleMonitor/Core",
                    Some("org.gnome.Mutter.IdleMonitor"), "GetIdletime", &()).ok()?
        .body().deserialize().ok()
}

/// How the stage's coordinates come to the stream's frames' pixels: less the monitor's place on the stage, times `k`;
/// and how many of the stage's units an application's own unit is (`app`: the monitor's scale where the stage counts
/// physical pixels, Mutter's physical layout; one where it counts logical ones, as the applications do).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OnFrames {
    pub at: (f64, f64),
    pub k: f64,
    pub app: f64,
}

impl OnFrames {
    fn plain() -> OnFrames {
        OnFrames { at: (0.0, 0.0), k: 1.0, app: 1.0 }
    }

    /// The monitor at `at` on the stage, `logical` big there as the stream says, its frames `frame` pixels; with its
    /// scale and whether the stage is physical where Mutter says (in the logical layout the frames are the monitor's
    /// pixels, the stream's size its logical one; in the physical layout the two are one).
    pub fn of(at: (i32, i32), logical: (i32, i32), frame: (f64, f64), said: Option<(f64, bool)>) -> OnFrames {
        let k = if logical.0 > 0 { frame.0 / f64::from(logical.0) } else { 1.0 };
        let app = match said {
            Some((scale, true)) if scale > 0.0 => scale,
            _ => 1.0,
        };
        OnFrames { at: (f64::from(at.0), f64::from(at.1)), k, app }
    }

    /// A box of the stage in the frames' pixels.
    pub fn place(&self, b: Box4) -> Box4 {
        Placing { by: (-self.at.0 * self.k, -self.at.1 * self.k), k: self.k }.place(b)
    }

    /// How a window whose own coordinates begin at `at` on the stage is placed on the frames.
    pub fn window(&self, at: (i32, i32)) -> Placing {
        Placing { by: ((f64::from(at.0) - self.at.0) * self.k, (f64::from(at.1) - self.at.1) * self.k),
                  k: self.app * self.k }
    }
}

/// Mutter's logical monitors and properties, as its DisplayConfig's GetCurrentState gives them (its physical monitors
/// besides, read past).
type Monitors = (u32, Vec<((String, String, String, String), Vec<(String, i32, i32, f64, f64, Vec<f64>,
                 HashMap<String, OwnedValue>)>, HashMap<String, OwnedValue>)>,
                 Vec<(i32, i32, f64, u32, bool, Vec<(String, String, String, String)>, HashMap<String, OwnedValue>)>,
                 HashMap<String, OwnedValue>);

/// The scale of the monitor at `at` on the stage, and whether the stage counts physical pixels (Mutter's layout-mode
/// 2, and where it says none); None where Mutter does not answer.
fn monitor(bus: &Connection, at: (i32, i32)) -> Option<(f64, bool)> {
    let state: Monitors = bus.call_method(Some("org.gnome.Mutter.DisplayConfig"), "/org/gnome/Mutter/DisplayConfig",
                                          Some("org.gnome.Mutter.DisplayConfig"), "GetCurrentState", &()).ok()?
        .body().deserialize().ok()?;
    let physical = state.3.get("layout-mode").and_then(|v| u32::try_from(v).ok()).map_or(true, |m| m != 1);
    let scale = state.2.iter().find(|m| (m.0, m.1) == at).or_else(|| state.2.first()).map(|m| m.2)?;
    Some((scale, physical))
}

/// Whether a click at (x, y) lands in the window of that title: the frontmost placed window there is one of that title;
/// where that window's place is not known, nothing says otherwise.
fn clear(tops: &[(Top, Option<(Box4, Placing)>)], x: f64, y: f64, title: &str) -> bool {
    if tops.iter().any(|(t, p)| t.title == title && p.is_none()) {
        return true;
    }
    let holds = |(l, t, w, h): Box4| (l as f64..(l + w) as f64).contains(&x) && (t as f64..(t + h) as f64).contains(&y);
    tops.iter().filter_map(|(t, p)| p.map(|(b, _)| (t, b))).find(|(_, b)| holds(*b)).is_some_and(|(t, _)| t.title == title)
}

/// A frame with the pointer drawn in where the stream says it is, alpha over what is there.
pub fn with_pointer(f: &Frame, pointer: &Pointer) -> Frame {
    let mut out = f.clone();
    let (Some((px, py)), Some(picture)) = (pointer.at, pointer.picture.as_ref()) else { return out };
    let (w, h, (hx, hy), pixels) = &**picture;
    for row in 0..*h {
        for col in 0..*w {
            let (x, y) = (px - hx + col as i32, py - hy + row as i32);
            if x < 0 || y < 0 || x as usize >= out.width || y as usize >= out.height {
                continue;
            }
            let s = &pixels[(row * w + col) * 4..(row * w + col) * 4 + 4];
            let j = (y as usize * out.width + x as usize) * 4;
            for i in 0..3 {
                let d = &mut out.pixels[j + i];
                *d = ((u16::from(s[i]) * u16::from(s[3]) + u16::from(*d) * (255 - u16::from(s[3]))) / 255) as u8;
            }
        }
    }
    out
}

impl apps::Windows for Wayland {
    fn windows(&self) -> Vec<Value> {
        Desktop::windows(self)
    }
    /// A window in front already is; another cannot be brought there: Wayland lets no program do that to another's.
    fn activate(&self, target: &str) -> Result<(), Error> {
        let named = |t: &Top| [&t.app_name, &t.title, &id(t)].iter().any(|s| s.eq_ignore_ascii_case(target));
        let tops = self.tops();
        match tops.iter().find(|t| named(t)) {
            Some(t) if t.active => Ok(()),
            Some(_) => unable(format!("{target} has a window, but Wayland lets no program bring another's window to \
                                       the front: click it, or its icon in the dock")),
            None => unable("application window not found"),
        }
    }
}

/// A window's id in the list: its object on the accessibility bus.
fn id(t: &Top) -> String {
    format!("{}{}", t.window.0, t.window.1.as_str())
}

impl Desktop for Wayland {
    fn generation(&self) -> u64 {
        self.retire_closed();
        self.generation.load(SeqCst)
    }
    fn observed(&self, generation: u64) {
        self.actions.observed(generation);
    }
    fn check_input(&self, generation: u64) -> Result<(), Error> {
        if self.generation() != generation {
            return unable("input interrupted");
        }
        self.check()
    }
    fn redraws(&self) -> Option<Arc<Redraws>> {
        Some(self.redraws.clone())
    }
    /// The one display: the monitor the portal's stream shows (a preview of one display; GNOME's dialog picks it). A
    /// session the user ended is opened again here too: no display shown, nothing would ever ask for the screen again.
    fn displays(&self) -> Vec<Display> {
        let (w, h) = self.live().ok().and_then(|l| l.as_ref().map(size_of)).unwrap_or((0.0, 0.0));
        if w <= 0.0 || h <= 0.0 {
            return Vec::new();
        }
        vec![Display::plain(DISPLAY, 0.0, 0.0, w, h, true)]
    }
    fn pointer(&self) -> Option<(f64, f64)> {
        let at = self.live.lock().unwrap().as_ref().and_then(|l| l.capture.pointer().at)?;
        Some((f64::from(at.0), f64::from(at.1)))
    }
    fn grab(&self, _on: &Display) -> Result<Frame, Error> {
        let live = self.live()?;
        let frame = live.as_ref().map(|l| l.capture.newest()).ok_or_else(|| Error::Unable("no screen".into()))??;
        Ok((*frame).clone())
    }
    fn perform(&self, a: &Action) -> Result<(), Error> {
        self.forget_tops();
        let done = self.actions.act(a, || self.by_ref(a), |target| self.direct(a, target));
        self.forget_tops();
        done
    }
    fn composed(&self, f: &Frame, _on: &Display, width: usize) -> Result<Frame, Error> {
        let pointer = self.live.lock().unwrap().as_ref().map(|l| l.capture.pointer()).unwrap_or_default();
        let out = with_pointer(f, &pointer);
        Ok(if width > 0 && width < f.width { shrink(&out, width) } else { out })
    }
    fn encode(&self, f: &Frame, fmt: Format) -> Result<Vec<u8>, Error> {
        encode(f, fmt).map_err(Error::Unable)
    }
    /// The windows front to back, each where the stage places it (at none where it does not).
    fn windows(&self) -> Vec<Value> {
        self.placed_tops().into_iter().map(|(t, p)| {
            let (x, y, w, h) = p.map_or((0, 0, t.frame.2, t.frame.3), |(_, on)| on.place(t.frame));
            json!({"id": id(&t), "app": t.app_name, "title": t.title, "x": x, "y": y, "w": w, "h": h,
                   "pid": t.pid.unwrap_or(0)})
        }).collect()
    }
    fn focus(&self) -> (String, String) {
        let mine = std::process::id();
        self.tops().into_iter().find(|t| t.active && t.pid != Some(mine))
            .map_or((String::new(), String::new()), |t| (id(&t), t.app_name))
    }
    fn reads_elements(&self) -> bool {
        true
    }
    /// The active window's controls (Access::elements_in), each box where its window is on the screen where the stage
    /// tells it; none where the active window is Kalino's own, or none is.
    fn elements(&self) -> (Vec<Value>, bool) {
        let tops = self.placed_tops();
        let Some((top, placed)) = tops.iter().find(|(t, _)| t.active) else {
            return (Vec::new(), false);
        };
        let (sw, sh) = self.size();
        let clear = |x: f64, y: f64, title: &str| clear(&tops, x, y, title);
        self.access.elements_in(top, placed.map(|(_, at)| at), (sw, sh), &clear)
    }
    fn health(&self) -> Json {
        let (input, drives, clipboard) = self.live.lock().unwrap().as_ref()
            .map_or(("portal", false, false), |l| (l.session.input(), !l.session.closed() && l.session.drives(), l.session.clipboard));
        obj(json!({"platform": "Linux", "session": "wayland", "apps": true, "dock": apps::dock(), "input": input,
                   "missing": [], "permissions": {"screen": true, "input": drives, "clipboard": clipboard,
                                                  "microphone": self.has_microphone()}}))
    }
    fn show(&self, what: &Json, _on: &Display) {
        if let Some(app) = self.app.get() {
            app.show(what)
        }
    }
    fn open(&self, url: &str) -> bool {
        apps::browse(url)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_survives_observation_for_one_type_but_not_a_takeover() {
        let actions = Actions::default();
        let node: Node = (":1.3".into(), "/field".try_into().unwrap());
        let click = Action::new("click", "e2", Json::new());
        let typing = Action::new("type", "", obj(json!({"text": "中文"})));
        let focus = || actions.act(&click, || Ok(Some(node.clone())), |_| panic!("unexpected direct click")).unwrap();
        let type_once = || actions.act(&typing, || panic!("no ref"), |target| {
            assert!(matches!(target, Target::Current));
            Ok(Target::Current)
        }).unwrap();
        focus();
        actions.observed(0);
        actions.act(&typing, || panic!("no ref"), |target| {
            assert!(matches!(target, Target::Field(n) if n == node));
            Ok(Target::Current)
        }).unwrap();
        type_once();
        focus();
        actions.observed(1);
        type_once();
    }

    #[test]
    fn missing_tab_origin_cannot_default_to_the_old_field_after_observation() {
        let actions = Actions::default();
        let tab = Action::new("keys", "", obj(json!({"combo": "tab"})));
        actions.act(&tab, || unreachable!(), |_| Ok(Target::AfterTab(unable("no unique focus")))).unwrap();
        actions.observed(0);
        let typing = Action::new("type", "", obj(json!({"text": "中文"})));
        let result = actions.act(&typing, || unreachable!(), |target| {
            target.resolve(&Access::windowed())?;
            panic!("must stop before typing")
        });
        assert!(matches!(result, Err(Error::Unable(_))));
    }

    #[test]
    fn only_tab_and_shift_tab_expect_a_focus_change() {
        for combo in ["Tab", " Shift + TAB ", "ctrl+tab", "alt+tab", "super+tab", "ctrl+shift+tab", "a+tab"] {
            let (mods, names) = keys::combo(combo);
            let syms = names.iter().map(|n| symbol(n).unwrap()).collect::<Vec<_>>();
            assert_eq!(tab_combo(&mods, &syms), matches!(combo, "Tab" | " Shift + TAB "), "{combo}");
        }
    }
}
