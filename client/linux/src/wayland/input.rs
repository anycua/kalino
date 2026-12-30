//! Interpret the same structured actions as XTEST. Validate the entire gesture
//! before pressing anything. Keep the lock for one event, never for a delay.
use super::{layout::Layout, Event, Wayland};
use crate::{
    access::{Access, Insertion, KeyFocus},
    apps, ime,
    input::{modifier, symbol},
};
use kalino_agent_core::{
    action::{notches, Action},
    desktop::Run,
    keys::{self, Typed},
    wire::{bad, input_uncertain, stale, unable, Error, INPUT_UNCERTAIN},
};
use std::{
    sync::atomic::Ordering::SeqCst,
    thread::sleep,
    time::{Duration, Instant},
};
use xkeysym::{key, Keysym};

#[derive(Default)]
pub(super) struct State {
    held: Vec<Event>,
    position: Option<(f64, f64)>,
    navigation: Option<Navigation>,
}

struct Navigation {
    origin: KeyFocus,
    count: Option<i32>,
    sent: Instant,
}

impl Event {
    fn release(self) -> Option<Self> {
        match self {
            Self::Key(k, true) => Some(Self::Key(k, false)),
            Self::Button(b, true) => Some(Self::Button(b, false)),
            _ => None,
        }
    }
}

impl State {
    fn record(&mut self, event: Event) {
        if let Event::Motion(x, y) = event {
            self.position = Some((x, y));
        } else if let Some(up) = event.release() {
            if !self.held.contains(&up) {
                self.held.push(up);
            }
        } else {
            self.held.retain(|&up| up != event);
        }
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Send(Event),
    Delay(u64),
}

// Give the source window time to take focus after the press. At the other
// end the browser may still be negotiating the drop after pointer motion
// stops. EIS reports no drop acknowledgement, so allow a short dwell.
const CROSS_SCREEN_PRESS_MS: u64 = 160;
const CROSS_SCREEN_DROP_MS: u64 = 500;
// The compositor and a browser renderer both process key events asynchronously.
// Give the resulting focus notification time to reach AT-SPI before the next key.
const FOCUS_SETTLE: Duration = Duration::from_millis(16);

fn gesture(a: &Action, size: (f64, f64, f64), state: &State, layout: Option<&Layout>) -> Result<Vec<Step>, Error> {
    use Event::*;
    use Step::*;
    let text = |k| a.string(k).unwrap_or_default();
    let kind = a.kind.as_str();
    let point = match a.point() {
        Some((x, y)) if (0.0..size.0).contains(&x) && (0.0..size.1).contains(&y) => Some((x / size.0, y / size.1)),
        Some(_) => return bad("point outside shared screen"),
        None if a.args.contains_key("x") || a.args.contains_key("y") || matches!(kind, "move" | "drag") => {
            return bad("expected both x and y")
        }
        None => None,
    };
    if matches!(kind, "key_down" | "key_up") {
        return Ok(vec![Send(Key(symbol(&text("key"))?, kind == "key_down"))]);
    }
    let (mods, names) = keys::combo(&text(if kind == "keys" { "combo" } else { "hold" }));
    let Some(mut held) = mods.into_iter().map(modifier).collect::<Option<Vec<_>>>() else {
        return bad("unsupported modifier");
    };
    for name in names {
        held.push(symbol(&name)?);
    }
    if kind == "keys" && held.is_empty() {
        return bad("empty key combination");
    }
    let mut steps = Vec::new();
    for &k in &held {
        steps.push(Send(Key(k, true)));
    }
    let button = match text("button").as_str() {
        "" | "left" => 0x110,
        "right" => 0x111,
        "middle" => 0x112,
        _ => return bad("unknown button"),
    };
    if kind == "drag" {
        steps.push(Send(Button(button, true)));
    }
    if let Some((x, y)) = point.filter(|_| kind != "keys") {
        // A drag may also arrive as mouse_down, move, mouse_up. A single
        // jump into another window can skip the source's drag threshold.
        let dragging = kind == "drag" || state.held.iter().any(|event| matches!(event, Button(_, false)));
        let mut crossing = false;
        if let Some((u, v)) = state.position.filter(|&pos| dragging && pos != (x, y)) {
            if let Some(layout) = layout {
                if !layout.covers_drag((u, v), (x, y)) {
                    return bad("drag leaves the shared displays");
                }
                crossing = layout.locate(u, v).map(|p| p.0) != layout.locate(x, y).map(|p| p.0);
            }
            let count = if crossing {
                steps.push(Delay(CROSS_SCREEN_PRESS_MS));
                let distance = ((x - u) * size.0).hypot((y - v) * size.1);
                (distance / 24.).ceil().clamp(24., 72.) as usize
            } else {
                24
            };
            for i in 1..count {
                let t = i as f64 / count as f64;
                let t = if crossing { t * t * (3. - 2. * t) } else { t };
                steps.push(Send(Motion(u + (x - u) * t, v + (y - v) * t)));
                steps.push(Delay(if crossing { 16 } else { 12 }));
            }
        }
        steps.push(Send(Motion(x, y)));
        if crossing {
            steps.push(Delay(CROSS_SCREEN_DROP_MS));
        }
    }
    match kind {
        "drag" | "mouse_up" => steps.push(Send(Button(button, false))),
        "mouse_down" => steps.push(Send(Button(button, true))),
        "click" => {
            for i in 0..a.int("count").unwrap_or(1).clamp(1, 10) {
                if i > 0 {
                    steps.push(Delay(70));
                }
                steps.extend([Send(Button(button, true)), Send(Button(button, false))]);
            }
        }
        "scroll" => {
            let h = text("axis") == "h";
            let n = notches(a.int("amount").unwrap_or(0)) as i32;
            if n != 0 {
                steps.push(Send(Scroll(h, if h { n } else { -n })));
            }
        }
        "keys" | "move" => (),
        _ => return unable(format!("unsupported Wayland action: {kind}")),
    }
    for &k in held.iter().rev() {
        steps.push(Send(Key(k, false)));
    }
    Ok(steps)
}

fn typing_error(error: Error, sent: bool) -> Error {
    if sent
        && !matches!(&error, Error::Unable(why) if why.strip_prefix(INPUT_UNCERTAIN).is_some_and(|s| s.starts_with(": ")))
    {
        return input_uncertain(error);
    }
    error
}

/// Printable keys can arrive as a combo, a held key on a pointer action or
/// a separate key_down. Keep navigation, shortcuts and releases available.
fn first_write(steps: &[Step], held: &[Event]) -> Option<usize> {
    let mut ctrl = held.contains(&Event::Key(key::Control_L, false));
    let mut shift = held.contains(&Event::Key(key::Shift_L, false));
    let mut shortcut = held.iter().any(|e| matches!(e, Event::Key(key::Super_L | key::Alt_L, false)));
    for (index, step) in steps.iter().enumerate() {
        let Step::Send(Event::Key(sym, true)) = *step else { continue };
        match sym {
            key::Control_L => ctrl = true,
            key::Shift_L => shift = true,
            key::Alt_L | key::Super_L => shortcut = true,
            key::Insert if shift => return Some(index),
            key::v | key::V if ctrl => return Some(index),
            key::u | key::U if ctrl && shift => return Some(index),
            _ if !ctrl && !shortcut && Keysym::new(sym).key_char().is_some_and(|c| !c.is_control()) => {
                return Some(index)
            }
            _ => (),
        }
    }
    None
}

/// Validate the focus before each press. Only a potentially delivered write
/// makes later failures uncertain, including a release or pointer event.
fn dispatch(
    steps: Vec<Step>,
    first: Option<usize>,
    mut check: impl FnMut() -> Result<(), Error>,
    mut emit: impl FnMut(Event, bool) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut written = false;
    for (index, step) in steps.into_iter().enumerate() {
        match step {
            Step::Delay(ms) => sleep(Duration::from_millis(ms)),
            Step::Send(event) => {
                if matches!(event, Event::Key(_, true)) {
                    if written {
                        sleep(FOCUS_SETTLE);
                    }
                    check().map_err(|e| typing_error(e, written))?;
                }
                let begins_write = first == Some(index);
                emit(event, begins_write).map_err(|e| typing_error(e, written))?;
                written |= begins_write;
            }
        }
    }
    Ok(())
}

fn codepoint(ch: char) -> Vec<Event> {
    use Event::Key;
    let mut events = vec![
        Key(key::Control_L, true),
        Key(key::Shift_L, true),
        Key(key::u, true),
        Key(key::u, false),
        Key(key::Shift_L, false),
        Key(key::Control_L, false),
    ];
    for sym in format!("{:x}", ch as u32).bytes().map(u32::from).chain([key::space]) {
        events.extend([Key(sym, true), Key(sym, false)]);
    }
    events
}

/// Some browsers fire an input event for the initial "u", then again for
/// each hex digit. Check between strokes, with all modifiers released.
fn compose(
    ch: char,
    mut check: impl FnMut() -> Result<(), Error>,
    mut send: impl FnMut(Event) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut composing = false;
    for event in codepoint(ch) {
        if composing && matches!(event, Event::Key(_, true)) {
            check()?;
        }
        send(event)?;
        if event == Event::Key(key::Control_L, false) {
            composing = true;
        }
    }
    Ok(())
}

// Check the same HTTP request for the whole action. Poll without consuming
// protocol bytes. Cleanup sends releases directly, even after a disconnect.
fn check_request(run: Run<'_>) -> Result<(), Error> {
    use rustix::event::{poll, PollFd, PollFlags};
    if Instant::now() >= run.until {
        return unable("input deadline reached");
    }
    if let Some(peer) = run.peer {
        let mut fds = [PollFd::new(peer, PollFlags::RDHUP)];
        if !matches!(poll(&mut fds, Some(&Default::default())), Ok(0)) {
            return unable("input client disconnected");
        }
    }
    Ok(())
}

impl Wayland {
    fn send(&self, event: Event) -> Result<(), Error> {
        match self.eis.lock().unwrap().as_mut() {
            Some(eis) => eis.send(event).map_err(Error::Unable),
            None => self.portal.notify(event).map_err(|e| Error::Unable(e.to_string())),
        }
    }

    fn emit(&self, event: Event, run: Run<'_>, begins_write: bool) -> Result<(), Error> {
        let mut state = self.state.lock().unwrap();
        self.check_input()?;
        if matches!(event, Event::Key(_, true)) {
            self.check_keyboard_target()?;
        }
        check_request(run)?;
        // Everything above is local validation. Only a backend send can
        // have reached the application, even if the send itself fails.
        self.send(event).map_err(|e| typing_error(e, begins_write))?;
        state.record(event);
        Ok(())
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap();
        for up in state.held.drain(..).rev() {
            let _ = self.send(up);
        }
        state.position = None;
        state.navigation = None;
    }

    pub fn interrupt(&self) {
        self.generation.fetch_add(1, SeqCst);
        self.release();
    }

    pub fn check_input(&self) -> Result<(), Error> {
        if self.generation.load(SeqCst) != self.observed.load(SeqCst) {
            return unable("input interrupted; observe again");
        }
        self.check()
    }

    // The panel can receive focus even when no accessibility bus is available.
    // Keep releases and pointer motion possible so the user can leave it.
    fn check_keyboard_target(&self) -> Result<(), Error> {
        if self.panel_focused.load(SeqCst) {
            return unable("window_changed: Kalino has keyboard focus");
        }
        Ok(())
    }

    /// A single sequence can send Tab, followed immediately by printable
    /// keys in a separate action. Wait only on the next text operation and
    /// outside the state lock, so releases and Stop are never held up.
    fn after_navigation(&self) -> Result<bool, Error> {
        let pending = self.state.lock().unwrap().navigation.take();
        let Some(nav) = pending.filter(|nav| KeyFocus::recent(nav.sent)) else { return Ok(false) };
        nav.origin.wait_for_navigation(nav.count).map_err(input_uncertain)?;
        self.check_input()?;
        Ok(true)
    }

    fn type_text(&self, text: &str, window: &str, access: &Access, run: Run<'_>) -> Result<(), Error> {
        let parts = keys::typing(text);
        let unicode = super::unicode_fallback();
        let mut sent = false;
        let result = (|| {
            if text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
                return bad("unsupported control character");
            }
            // Validate Return and Tab before typing anything. Each can change
            // the field, so decide how to insert each run only when we reach it.
            for part in &parts {
                if let Typed::Key(name) = part {
                    self.require_key(symbol(name)?)?;
                }
            }
            let mut off = None;
            let mut require_focus = self.after_navigation()?;
            let mut parts = parts.into_iter().peekable();
            while let Some(part) = parts.next() {
                check_request(run)?;
                self.check_input()?;
                let navigation = matches!(part, Typed::Key(_));
                let symbols = match &part {
                    Typed::Key(name) => vec![symbol(name)?],
                    Typed::Text(t) => {
                        let symbols: Vec<_> = t.chars().map(|ch| Keysym::from_char(ch).raw()).collect();
                        let direct = self
                            .eis
                            .lock()
                            .unwrap()
                            .as_ref()
                            .map_or_else(|| t.is_ascii(), |e| symbols.iter().all(|&k| e.can_type(k)));
                        if !direct {
                            // Never type a prefix and then replay the whole run.
                            // Restore the input method before checking the new field.
                            drop(off.take());
                            let target = access.prepare_insert(window)?;
                            if target.editable_text() {
                                access.insert_prepared(target, t, || {
                                    self.check_input()?;
                                    self.check_keyboard_target()?;
                                    check_request(run)
                                })?;
                            } else if unicode {
                                self.unicode(t, access, &target, &mut sent, run)?;
                            } else {
                                return unable("Unicode input (AT-SPI): focused control does not expose EditableText");
                            }
                            require_focus = true;
                            sent = true;
                            continue;
                        }
                        symbols
                    }
                };
                let focus = access.keyboard_target(window)?;
                if require_focus && focus.is_none() {
                    return unable("window_changed: lost the focused control during typing");
                }
                require_focus |= focus.is_some();
                // A few thousand direct strokes can outlast a request. Prefer
                // checked inserts for long runs, retaining keys for short edits,
                // non-editable controls and applications without EditableText.
                if let Typed::Text(t) = &part {
                    if t.len() >= 128 && t.is_ascii() {
                        if let Some(target) = focus.as_ref().and_then(KeyFocus::bulk_target) {
                            drop(off.take());
                            access.insert_prepared(target, t, || {
                                self.check_input()?;
                                self.check_keyboard_target()?;
                                check_request(run)
                            })?;
                            sent = true;
                            continue;
                        }
                    }
                }
                let before = if navigation { focus.as_ref().and_then(|t| t.multiline_count()) } else { None };
                off.get_or_insert_with(ime::off);
                for sym in symbols {
                    if let Some(target) = &focus {
                        target.check_keys()?;
                    } else if !window.is_empty() && !access.still_active(window) {
                        return unable("window_changed: focus changed during typing");
                    }
                    self.emit(Event::Key(sym, true), run, !sent)?;
                    sent = true;
                    self.emit(Event::Key(sym, false), run, false)?;
                    if focus.is_some() || navigation {
                        sleep(FOCUS_SETTLE);
                    }
                }
                // A form can move focus on the final character. Don't follow
                // it with Return or Tab from the same type action.
                if let Some(target) = &focus {
                    if !navigation {
                        target.check_keys()?;
                    } else if parts.peek().is_some() {
                        target.wait_for_navigation(before)?;
                    }
                }
                if navigation && parts.peek().is_none() {
                    self.state.lock().unwrap().navigation =
                        focus.map(|origin| Navigation { origin, count: before, sent: Instant::now() });
                }
            }
            Ok(())
        })();
        result.map_err(|e| typing_error(e, sent))
    }

    fn require_key(&self, sym: u32) -> Result<(), Error> {
        self.check_keyboard_target()?;
        if let Some(eis) = self.eis.lock().unwrap().as_ref() {
            eis.check_modifiers().map_err(Error::Unable)?;
            if !eis.has_key(sym) {
                return unable(format!("keysym {sym:#x} missing from EIS keymap"));
            }
        }
        Ok(())
    }

    fn unicode(
        &self,
        text: &str,
        access: &Access,
        target: &Insertion,
        sent: &mut bool,
        run: Run<'_>,
    ) -> Result<(), Error> {
        if !self.state.lock().unwrap().held.is_empty() {
            return unable("release held keys and buttons before Unicode input");
        }
        // A shortcut is application-dependent. Use it only when explicitly
        // enabled and the writable field can be checked without reading it.
        for ch in text.chars() {
            for event in codepoint(ch) {
                if let Event::Key(sym, true) = event {
                    self.require_key(sym)?;
                }
            }
        }
        for (i, ch) in text.char_indices() {
            if !access.still_focused(target) {
                return unable("window_changed: Unicode input lost focus");
            }
            compose(
                ch,
                || {
                    sleep(FOCUS_SETTLE);
                    target.focus.check_keys()
                },
                |event| {
                    // Ctrl and Shift alone cannot have inserted a character.
                    let starts = event == Event::Key(key::u, true);
                    self.emit(event, run, starts && !*sent)?;
                    *sent |= starts;
                    Ok(())
                },
            )?;
            // Never continue a run after an unsupported shortcut inserted hex
            // digits. Never use Enter as the terminator: it could submit a form.
            if !access.confirmed_key_text(target, &text[..i + ch.len_utf8()]) {
                return unable("could not confirm Unicode input");
            }
        }
        Ok(())
    }

    pub fn perform(&self, a: &Action, access: &Access) -> Result<(), Error> {
        self.perform_in(
            a,
            access,
            Run {
                generation: self.generation.load(SeqCst),
                until: Instant::now() + Duration::from_secs(55),
                peer: None,
            },
        )
    }

    pub fn perform_in(&self, a: &Action, access: &Access, run: Run<'_>) -> Result<(), Error> {
        check_request(run)?;
        self.check_input()?;
        // A resolution change since the last observation invalidates the action.
        for source in self.capture.lock().unwrap().iter_mut() {
            source.refresh().map_err(Error::Unable)?;
        }
        if !a.target.is_empty() {
            return stale(&a.target);
        }
        if a.kind == "activate_app" {
            apps::open(&a.string("app").unwrap_or_default(), None)?;
            // The launcher acknowledged the request, not keyboard focus. Invalidate
            // even a raw /run sequence until /observe reads the desktop again.
            self.interrupt();
            return Ok(());
        }
        if a.kind == "type" {
            self.check_keyboard_target()?;
            // A pending key_down can turn literal text into shortcuts or change
            // its case. Intentional chords still go through keys and key_up.
            if self.state.lock().unwrap().held.iter().any(|up| matches!(up, Event::Key(..))) {
                return unable("release held keys before typing text");
            }
            if let Some(eis) = self.eis.lock().unwrap().as_ref() {
                eis.check_modifiers().map_err(Error::Unable)?;
            }
            let current = access.active().0;
            if !a.window.is_empty() && current != a.window {
                return unable("window_changed: focus changed before typing");
            }
            return self.type_text(&a.string("text").unwrap_or_default(), &current, access, run);
        }
        let steps = gesture(a, self.size, &self.state.lock().unwrap(), self.portal.layout.as_ref())?;
        // Validate the whole gesture before pressing a button or modifier,
        // including the intermediate points on a drag across multiple displays.
        for step in &steps {
            match *step {
                Step::Send(Event::Key(sym, true)) => self.require_key(sym)?,
                Step::Send(Event::Motion(x, y)) => {
                    let inside = self.eis.lock().unwrap().as_ref().map_or_else(
                        || self.portal.layout.as_ref().is_none_or(|l| l.locate(x, y).is_some()),
                        |e| e.contains(x, y),
                    );
                    if !inside {
                        return bad("point outside the shared displays");
                    }
                }
                _ => (),
            }
        }
        let first = first_write(&steps, &self.state.lock().unwrap().held);
        let typing = first.is_some();
        let navigation = steps.iter().any(|s| matches!(s, Step::Send(Event::Key(key::Tab | key::Return, true))));
        if typing && navigation {
            return bad("send navigation and printable keys as separate actions");
        }
        let origin = if navigation { access.navigation_target() } else { None };
        let count = origin.as_ref().and_then(|t| t.check_keys().ok().and_then(|_| t.multiline_count()));
        let target = if typing {
            let require_focus = self.after_navigation()?;
            let window = access.active().0;
            if !a.window.is_empty() && window != a.window {
                return unable("window_changed: focus changed before typing");
            }
            let target = access.keyboard_target(&window)?;
            if require_focus && target.is_none() {
                return unable("window_changed: lost the focused control during typing");
            }
            target
        } else {
            None
        };
        dispatch(
            steps,
            first,
            || target.as_ref().map_or(Ok(()), KeyFocus::check_keys),
            |event, first| self.emit(event, run, first),
        )?;
        if navigation {
            self.state.lock().unwrap().navigation =
                origin.map(|origin| Navigation { origin, count, sent: Instant::now() });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use xkeysym::key;
    use Event::*;
    use Step::*;

    fn action(kind: &str, args: Value) -> Action {
        Action::from_json(&json!({"kind":kind,"args":args})).unwrap()
    }

    const SIZE: (f64, f64, f64) = (1280., 800., 1.5);

    #[test]
    fn expired_and_disconnected_requests_cannot_send_another_stroke() {
        use std::net::{TcpListener, TcpStream};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (peer, _) = listener.accept().unwrap();
        let request = Run { generation: 0, peer: Some(&peer), until: Instant::now() + Duration::from_secs(5) };
        check_request(request).unwrap();
        assert!(check_request(Run { until: Instant::now(), ..request }).is_err());
        drop(client);
        let until = Instant::now() + Duration::from_secs(1);
        while check_request(request).is_ok() {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        let steps = vec![Send(Key(key::a, true)), Send(Key(key::b, true))];
        let mut count = 0;
        let err = dispatch(
            steps,
            Some(0),
            || Ok(()),
            |_, _| {
                if count > 0 {
                    check_request(request)?;
                }
                count += 1;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(count, 1);
        assert!(err.to_string().starts_with(INPUT_UNCERTAIN));
    }

    #[test]
    fn only_a_possible_write_makes_a_later_interruption_uncertain() {
        for (combo, expected) in [("a+b", true), ("shift+x", false), ("ctrl+v", false)] {
            let steps = gesture(&action("keys", json!({"combo":combo})), SIZE, &State::default(), None).unwrap();
            let first = first_write(&steps, &[]);
            let mut checked = false;
            let result = dispatch(
                steps,
                first,
                || {
                    if checked {
                        return unable("lost focus");
                    }
                    checked = true;
                    Ok(())
                },
                |_, _| Ok(()),
            );
            assert_eq!(result.unwrap_err().to_string().starts_with(INPUT_UNCERTAIN), expected);
        }
        // A stop or deadline can arrive between focus validation and the
        // paste key. Only Ctrl was sent if the final preflight rejected V.
        let steps = gesture(&action("keys", json!({"combo":"ctrl+v"})), SIZE, &State::default(), None).unwrap();
        let first = first_write(&steps, &[]);
        let err = dispatch(
            steps,
            first,
            || Ok(()),
            |_, begins_write| {
                if begins_write {
                    return unable("input interrupted");
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "input interrupted");
        for combo in ["shift+insert", "ctrl+v", "a"] {
            let steps = gesture(&action("keys", json!({"combo":combo})), SIZE, &State::default(), None).unwrap();
            let first = first_write(&steps, &[]);
            let result = dispatch(
                steps,
                first,
                || Ok(()),
                |e, _| {
                    if matches!(e, Key(_, false)) {
                        return unable("lost connection");
                    }
                    Ok(())
                },
            );
            assert!(result.unwrap_err().to_string().starts_with(INPUT_UNCERTAIN));
        }
    }

    #[test]
    fn guard_printable_keys_even_outside_type_and_always_allow_releases() {
        let guarded = |kind, args, state: &State| {
            let a = action(kind, args);
            let steps = gesture(&a, SIZE, state, None).unwrap();
            let writes = first_write(&steps, &state.held).is_some();
            if writes {
                assert!(kalino_agent_core::action::may_write_text(kind, &a.args), "{a:?}");
            }
            writes
        };
        let state = State::default();
        for combo in [
            "a",
            "9",
            "space",
            "shift+x",
            "ctrl+v",
            "ctrl+shift+v",
            "shift+insert",
            "ctrl+shift+u",
            " a + b ",
            "ctrl + V",
            "shift + ins ",
            "spacebar",
            "+",
            "shift++",
        ] {
            assert!(guarded("keys", json!({"combo":combo}), &state), "{combo}");
        }
        for combo in ["tab", "shift+tab", "esc", "left", "ctrl+l", "alt+tab", "super+up", "ctrl+a"] {
            assert!(!guarded("keys", json!({"combo":combo}), &state), "{combo}");
        }
        assert!(guarded("key_down", json!({"key":"x"}), &state));
        assert!(guarded("click", json!({"hold":"x"}), &state));
        assert!(!guarded("key_up", json!({"key":"x"}), &state));
        let mut state = state;
        state.record(Key(key::Control_L, true));
        assert!(!guarded("key_down", json!({"key":"l"}), &state));
        assert!(guarded("key_down", json!({"key":"v"}), &state));
        assert!(!guarded("key_up", json!({"key":"v"}), &state));
    }

    #[test]
    fn unicode_composes_one_scalar_and_releases_modifiers_before_hex() {
        for (ch, hex) in [('你', "4f60"), ('🐈', "1f408"), ('!', "21")] {
            let events = codepoint(ch);
            assert_eq!(
                &events[..6],
                &[
                    Key(key::Control_L, true),
                    Key(key::Shift_L, true),
                    Key(key::u, true),
                    Key(key::u, false),
                    Key(key::Shift_L, false),
                    Key(key::Control_L, false)
                ]
            );
            let mut state = State::default();
            for &e in &events {
                state.record(e);
            }
            assert!(state.held.is_empty());
            let rest =
                hex.bytes().chain([b' ']).flat_map(|b| [Key(b.into(), true), Key(b.into(), false)]).collect::<Vec<_>>();
            assert_eq!(&events[6..], rest);
        }
    }

    #[test]
    fn a_focus_change_during_composition_never_sends_the_remaining_digits_or_space() {
        for stop in 0..=4 {
            let mut checks = 0;
            let mut sent = Vec::new();
            let result = compose(
                '你',
                || {
                    if checks == stop {
                        return unable("field lost focus");
                    }
                    checks += 1;
                    Ok(())
                },
                |event| {
                    sent.push(event);
                    Ok(())
                },
            );
            assert!(result.is_err());
            assert_eq!(sent, &codepoint('你')[..6 + stop * 2]);
            let mut state = State::default();
            for event in sent {
                state.record(event);
            }
            assert!(state.held.is_empty());
        }
    }

    #[test]
    fn once_typing_started_do_not_report_that_nothing_ran() {
        let why = || Error::Unable("focus changed".into());
        assert_eq!(typing_error(why(), false).to_string(), "focus changed");
        let uncertain = typing_error(why(), true);
        assert_eq!(uncertain.to_string(), "input_uncertain: focus changed");
        assert_eq!(typing_error(uncertain, true).to_string(), "input_uncertain: focus changed");
    }

    #[test]
    fn fractional_scale_and_drag() {
        let click = action("click", json!({"x":640,"y":200,"button":"right","count":2,"hold":"ctrl"}));
        assert_eq!(
            gesture(&click, SIZE, &State::default(), None).unwrap(),
            [
                Send(Key(key::Control_L, true)),
                Send(Motion(0.5, 0.25)),
                Send(Button(273, true)),
                Send(Button(273, false)),
                Delay(70),
                Send(Button(273, true)),
                Send(Button(273, false)),
                Send(Key(key::Control_L, false)),
            ]
        );
        let drag = action("drag", json!({"x":960,"y":600}));
        let state = State { position: Some((0.25, 0.25)), ..Default::default() };
        let steps = gesture(&drag, SIZE, &state, None).unwrap();
        assert_eq!(steps[0], Send(Button(272, true)));
        assert_eq!(steps[23], Send(Motion(0.5, 0.5)));
        assert_eq!(&steps[47..], [Send(Motion(0.75, 0.75)), Send(Button(272, false))]);
    }

    #[test]
    fn a_held_button_follows_the_same_path_as_a_drag() {
        let mut state = State { position: Some((0.25, 0.5)), ..Default::default() };
        let to = |kind| action(kind, json!({"x":960,"y":400}));
        let drag = gesture(&to("drag"), SIZE, &state, None).unwrap();
        assert_eq!(gesture(&to("move"), SIZE, &state, None).unwrap(), [Send(Motion(0.75, 0.5))]);
        state.record(Button(272, true));
        assert_eq!(gesture(&to("move"), SIZE, &state, None).unwrap(), drag[1..drag.len() - 1]);
        assert_eq!(gesture(&to("mouse_up"), SIZE, &state, None).unwrap(), drag[1..]);
        state.record(Motion(0.75, 0.5));
        assert_eq!(
            gesture(&to("mouse_up"), SIZE, &state, None).unwrap(),
            [Send(Motion(0.75, 0.5)), Send(Button(272, false))]
        );
    }

    #[test]
    fn cross_monitor_drag_reaches_both_small_targets_before_release() {
        use crate::wayland::portal::Stream;
        let screen = |x, h| Stream { position: Some((x, 0)), size: Some((1920, h)), ..Default::default() };
        let layout = Layout::new(&[screen(0, 1080), screen(1920, 1200)]).unwrap();
        let size = (3840., 1200., 1.);
        let state = State { position: Some((966. / size.0, 677. / size.1)), ..Default::default() };
        let steps = gesture(&action("drag", json!({"x":2400,"y":681})), size, &state, Some(&layout)).unwrap();
        assert_eq!(steps[..2], [Send(Button(272, true)), Delay(CROSS_SCREEN_PRESS_MS)]);
        assert_eq!(
            steps[steps.len() - 3..],
            [Send(Motion(2400. / size.0, 681. / size.1)), Delay(CROSS_SCREEN_DROP_MS), Send(Button(272, false))]
        );
        let xs: Vec<f64> = steps
            .iter()
            .filter_map(|s| match s {
                Send(Motion(x, _)) => Some(*x * size.0),
                _ => None,
            })
            .collect();
        assert!(xs.windows(2).all(|p| p[0] < p[1]));
        assert!(xs.iter().filter(|&&x| x < 1026.).count() >= 3);
        assert!(xs.iter().filter(|&&x| x > 2328.).count() >= 3);
    }

    #[test]
    fn cross_screen_dwell_is_limited_to_dragging() {
        use crate::wayland::portal::Stream;
        let screen = |x| Stream { position: Some((x, 0)), size: Some((1920, 1080)), ..Default::default() };
        let layout = Layout::new(&[screen(0), screen(1920)]).unwrap();
        let size = (3840., 1080., 1.);
        let mut state = State { position: Some((0.75, 0.5)), ..Default::default() };
        let across = |kind| action(kind, json!({"x":960,"y":540}));
        let within = action("drag", json!({"x":2400,"y":540}));
        for a in [within, across("move"), across("click")] {
            assert_eq!(gesture(&a, size, &state, Some(&layout)).unwrap(), gesture(&a, size, &state, None).unwrap());
        }
        let drag = gesture(&across("drag"), size, &state, Some(&layout)).unwrap();
        state.record(Button(272, true));
        let motion = gesture(&across("move"), size, &state, Some(&layout)).unwrap();
        assert_eq!(motion, drag[1..drag.len() - 1]);
        assert_eq!(gesture(&across("mouse_up"), size, &state, Some(&layout)).unwrap(), drag[1..]);
        state.record(Motion(0.25, 0.5));
        assert_eq!(
            gesture(&action("mouse_up", json!({})), size, &state, Some(&layout)).unwrap(),
            [Send(Button(272, false))]
        );
    }

    #[test]
    fn drags_cannot_skip_a_one_pixel_gap_between_motion_samples() {
        use crate::wayland::portal::Stream;
        let screen = |x| Stream { position: Some((x, 0)), size: Some((1920, 1080)), ..Default::default() };
        let layout = Layout::new(&[screen(-1920), screen(1)]).unwrap();
        let size = (3841., 1080., 1.);
        let mut state = State { position: Some((100. / size.0, 0.5)), ..Default::default() };
        let across = |kind| action(kind, json!({"x":3700,"y":540}));
        let steps = gesture(&across("drag"), size, &state, None).unwrap();
        assert!(steps.iter().all(|step| match *step {
            Send(Motion(x, y)) => layout.locate(x, y).is_some(),
            _ => true,
        }));
        assert!(gesture(&across("drag"), size, &state, Some(&layout)).is_err());
        assert!(gesture(&across("move"), size, &state, Some(&layout)).is_ok());
        state.record(Button(272, true));
        assert!(gesture(&across("move"), size, &state, Some(&layout)).is_err());
        assert!(gesture(&across("mouse_up"), size, &state, Some(&layout)).is_err());
        assert!(gesture(&action("mouse_up", json!({})), size, &state, Some(&layout)).is_ok());
    }

    #[test]
    fn keys_and_release_on_stop() {
        let combo = action("keys", json!({"combo":"ctrl+shift+a"}));
        let steps = gesture(&combo, SIZE, &State::default(), None).unwrap();
        assert_eq!(
            steps,
            [
                Send(Key(key::Control_L, true)),
                Send(Key(key::Shift_L, true)),
                Send(Key(key::a, true)),
                Send(Key(key::a, false)),
                Send(Key(key::Shift_L, false)),
                Send(Key(key::Control_L, false)),
            ]
        );
        let mut state = State::default();
        for step in &steps[..4] {
            if let Send(event) = step {
                state.record(*event);
            }
        }
        state.record(Button(272, true));
        assert_eq!(
            state.held.into_iter().rev().collect::<Vec<_>>(),
            [Button(272, false), Key(key::Shift_L, false), Key(key::Control_L, false)]
        );
    }

    #[test]
    fn reject_invalid_gestures_before_any_input() {
        for args in [
            json!({"x":3}),
            json!({"x":0,"y":"NaN"}),
            json!({"x":1280,"y":0}),
            json!({"x":-1,"y":0}),
            json!({"button":"invalid"}),
            json!({"hold":"ctrl+unknown"}),
            json!({"hold":"fn"}),
        ] {
            assert!(gesture(&action("click", args), SIZE, &State::default(), None).is_err());
        }
        assert!(gesture(&action("keys", json!({"combo":"ctrl+unknown"})), SIZE, &State::default(), None).is_err());
    }

    #[test]
    fn scroll_follows_protocol_axes_and_limits() {
        let scroll = |axis, n| {
            gesture(&action("scroll", json!({"axis":axis,"amount":n})), SIZE, &State::default(), None).unwrap()
        };
        assert_eq!(scroll("v", 200), [Send(Scroll(false, -50))]);
        assert_eq!(scroll("v", -3), [Send(Scroll(false, 3))]);
        assert_eq!(scroll("h", 3), [Send(Scroll(true, 3))]);
        assert!(scroll("v", 0).is_empty());
    }
}
