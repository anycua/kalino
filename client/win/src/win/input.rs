//! The agent's hands: mouse, keyboard and wheel events sent as the user's own would come (SendInput), each marked
//! so the watch on the user's hand can tell them from the user's. Positions arrive in logical units and go out in
//! pixels of the primary screen. Text goes as the keys that type it (keys::strokes), and as Unicode characters where
//! the keyboard has no key for them or an input method (Pinyin, say) would catch the letters; an editor that cannot keep
//! up with keys is given it whole (Board::lags). Nothing goes while the user holds a modifier, which would make a shortcut
//! of a letter, or where Windows would drop it without a word (ready). Long actions poll the takeover generation and
//! release any held keys or mouse buttons immediately if interrupted.

use super::access;
use super::board::{held, Board};
use super::hotkey::RegisteredHotkeys;
use super::screen::{pixels, scale};
use super::takeover::Takeover;
use crate::keys::{self, KeyStroke, Modifier, Typed};
use crate::motion::MotionGuard;
use crate::wire::{bad, monotonic, unable, Error};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SendMessageTimeoutW, SMTO_ABORTIFHUNG};

/// Set on every event the agent sends (dwExtraInfo).
pub const MARK: usize = 0x05D_0A6E;
/// The message that puts text into an edit control (winuser.h).
const EM_REPLACESEL: u32 = 0xC2;
/// What one notch of a wheel sends.
const NOTCH: i32 = 120;
/// Between keys typed, as a fast hand leaves.
const KEY_GAP: Duration = Duration::from_millis(2);
/// Sleep slice for polling takeover generation during drags, moves, and multi-clicks.
const POLL_SLICE: Duration = Duration::from_millis(10);
/// UTF-16 code units sent per chunk in `characters()`, checking takeover between chunks.
const UNICODE_CHUNK: usize = 16;
/// How long the user may hold a modifier before what waits for it is given up.
const PATIENCE: Duration = Duration::from_secs(5);
/// What an editor is given to take a text put in it whole.
const TAKE_MS: u32 = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    fn of(name: &str) -> Self {
        match name {
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            _ => MouseButton::Left,
        }
    }

    fn down_flag(self) -> MOUSE_EVENT_FLAGS {
        match self {
            MouseButton::Left => MOUSEEVENTF_LEFTDOWN,
            MouseButton::Right => MOUSEEVENTF_RIGHTDOWN,
            MouseButton::Middle => MOUSEEVENTF_MIDDLEDOWN,
        }
    }

    fn up_flag(self) -> MOUSE_EVENT_FLAGS {
        match self {
            MouseButton::Left => MOUSEEVENTF_LEFTUP,
            MouseButton::Right => MOUSEEVENTF_RIGHTUP,
            MouseButton::Middle => MOUSEEVENTF_MIDDLEUP,
        }
    }
}

pub struct Input {
    motion: Arc<Mutex<MotionGuard>>,
    takeover: Arc<Takeover>,
    hotkeys: Arc<RegisteredHotkeys>,
    down: Mutex<Vec<u16>>,             // keys currently held down by the agent
    buttons: Mutex<Vec<MouseButton>>,  // mouse buttons currently held down by the agent
}

struct ActionScope<'a> {
    motion: &'a Arc<Mutex<MotionGuard>>,
    end_pos: Option<(f64, f64)>,
}

impl<'a> ActionScope<'a> {
    fn new(motion: &'a Arc<Mutex<MotionGuard>>) -> Self {
        motion.lock().unwrap().begin_action(monotonic());
        Self { motion, end_pos: None }
    }

    fn set_end(&mut self, p: (f64, f64)) {
        self.end_pos = Some(p);
    }
}

impl Drop for ActionScope<'_> {
    fn drop(&mut self) {
        self.motion.lock().unwrap().end_action(self.end_pos, monotonic());
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: MARK },
        },
    }
}

/// A key down or up, its scan code with it: an app that reads the keyboard's own codes gets that.
fn key(board: &Board, vk: u16, down: bool) -> INPUT {
    let mut flags = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    if keys::extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: board.scan(vk),
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MARK,
            },
        },
    }
}

fn unicode(unit: u16, down: bool) -> INPUT {
    let flags = if down { KEYEVENTF_UNICODE } else { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: MARK },
        },
    }
}

/// Send events as one batch, nothing of the user's in between.
pub fn send(events: &[INPUT]) -> Result<(), Error> {
    if events.is_empty() {
        return Ok(());
    }
    let n = unsafe { SendInput(events, std::mem::size_of::<INPUT>() as i32) };
    if n as usize != events.len() {
        access::check(None)?;                                // why, where it is known
        return unable("Windows held the input back");
    }
    Ok(())
}

/// The pixel of the primary screen a point in logical units is on.
fn pixel(p: (f64, f64)) -> POINT {
    let s = scale();
    POINT { x: (p.0 * s).floor() as i32, y: (p.1 * s).floor() as i32 }
}

/// The pointer to a point in logical units, in SendInput's absolute coordinates (0 to 65535 across the primary screen).
fn move_to(x: f64, y: f64) -> INPUT {
    let ((w, h), p) = (pixels(), pixel((x, y)));
    let to = |v: i32, n: i32| ((v as f64 + 0.5) * 65536.0 / n as f64).round().clamp(0.0, 65535.0) as i32;
    mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, to(p.x, w), to(p.y, h), 0)
}

fn find(board: &Board, name: &str) -> Result<(u16, bool), Error> {
    keys::key(name, Some(&|ch| board.cap(ch))).map_or_else(|| bad(format!("no key named {name}")), Ok)
}

fn modifier_vks(mods: &[Modifier]) -> Vec<u16> {
    mods.iter().filter_map(|m| m.vk()).collect()
}

fn modifiers(board: &Board, mods: &[Modifier], down: bool) -> Vec<INPUT> {
    let codes = modifier_vks(mods);
    if down {
        codes.iter().map(|&c| key(board, c, true)).collect()
    } else {
        codes.iter().rev().map(|&c| key(board, c, false)).collect()
    }
}

/// Keys pressed and released, `mods` held round them.
fn pressed(board: &Board, mods: &[Modifier], keys_vks: &[u16]) -> Result<(), Error> {
    let mut events = modifiers(board, mods, true);
    events.extend(keys_vks.iter().map(|&k| key(board, k, true)));
    events.extend(keys_vks.iter().rev().map(|&k| key(board, k, false)));
    events.extend(modifiers(board, mods, false));
    send(&events)
}

/// Text put into an editor at its caret, in place of what is selected, as one change that its undo takes back.
fn put_in(editor: HWND, text: &str) -> Result<(), Error> {
    let lines = HSTRING::from(text.replace("\r\n", "\n").replace('\n', "\r\n"));
    let taken = unsafe {
        SendMessageTimeoutW(editor, EM_REPLACESEL, WPARAM(1), LPARAM(lines.as_ptr() as isize), SMTO_ABORTIFHUNG, TAKE_MS, None)
    };
    if taken.0 == 0 {
        return unable("the window in front did not take the text");
    }
    Ok(())
}

impl Input {
    pub fn new(
        motion: Arc<Mutex<MotionGuard>>,
        takeover: Arc<Takeover>,
        hotkeys: Arc<RegisteredHotkeys>,
    ) -> Input {
        Input {
            motion,
            takeover,
            hotkeys,
            down: Mutex::new(Vec::new()),
            buttons: Mutex::new(Vec::new()),
        }
    }

    fn record_key_down(&self, vk: u16) {
        let mut held = self.down.lock().unwrap();
        if !held.contains(&vk) {
            held.push(vk);
        }
    }

    fn record_key_up(&self, vk: u16) {
        self.down.lock().unwrap().retain(|&k| k != vk);
    }

    fn record_mods_down(&self, mods: &[Modifier]) {
        let mut held = self.down.lock().unwrap();
        for vk in modifier_vks(mods) {
            if !held.contains(&vk) {
                held.push(vk);
            }
        }
    }

    fn record_mods_up(&self, mods: &[Modifier]) {
        let codes = modifier_vks(mods);
        self.down.lock().unwrap().retain(|k| !codes.contains(k));
    }

    fn record_button_down(&self, b: MouseButton) {
        let mut btns = self.buttons.lock().unwrap();
        if !btns.contains(&b) {
            btns.push(b);
        }
    }

    fn record_button_up(&self, b: MouseButton) {
        self.buttons.lock().unwrap().retain(|&x| x != b);
    }

    fn leave(&self, p: (f64, f64)) {
        self.motion.lock().unwrap().set_anchor(p);
    }

    fn check(&self, generation: u64) -> Result<(), Error> {
        self.takeover.check_input(generation)
    }

    fn check_keyboard(&self, mods: &[Modifier], vks: &[u16]) -> Result<(), Error> {
        if super::quick::is_focused() {
            return unable("quick text input has keyboard focus");
        }
        if !vks.is_empty() {
            let held = self.down.lock().unwrap();
            if let Some(spec) = self.hotkeys.matches_combo(&held, mods, vks) {
                return unable(format!("shortcut {spec} is reserved by a Kalino global hotkey"));
            }
        }
        Ok(())
    }

    fn sleep_checked(&self, generation: u64, duration: Duration) -> Result<(), Error> {
        let end = Instant::now() + duration;
        loop {
            self.check(generation)?;
            let now = Instant::now();
            if now >= end {
                return Ok(());
            }
            std::thread::sleep((end - now).min(POLL_SLICE));
        }
    }

    /// Explicitly releases all mouse buttons and keys currently held by the agent.
    /// Safe to call on cancellation, error, or process exit without consulting takeover checks.
    pub fn release_all(&self) {
        let btns: Vec<MouseButton> = {
            let mut b = self.buttons.lock().unwrap();
            b.drain(..).rev().collect()
        };
        let keys_held: Vec<u16> = {
            let mut k = self.down.lock().unwrap();
            k.drain(..).rev().collect()
        };
        if btns.is_empty() && keys_held.is_empty() {
            return;
        }
        let mut events = Vec::with_capacity(btns.len() + keys_held.len());
        for b in btns {
            events.push(mouse(b.up_flag(), 0, 0, 0));
        }
        if !keys_held.is_empty() {
            let board = Board::now();
            for vk in keys_held {
                events.push(key(&board, vk, false));
            }
        }
        unsafe {
            let _ = SendInput(&events, std::mem::size_of::<INPUT>() as i32);
        }
    }

    /// Until the user has let go of the modifiers they hold (a tap on the key to speak, say); fails when they do not,
    /// when a takeover interrupts, or when Windows would drop what is sent (to `at`, for what goes to a point).
    fn ready(&self, generation: u64, at: Option<(f64, f64)>) -> Result<(), Error> {
        let own = self.down.lock().unwrap().clone();
        let until = Instant::now() + PATIENCE;
        while held(&own) {
            self.check(generation)?;
            if Instant::now() > until {
                return unable("a modifier key is held down on the keyboard, so this was not done");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.check(generation)?;
        access::check(at.map(pixel))
    }

    /// Where the pointer is, in logical units.
    pub fn pointer() -> (f64, f64) {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        let s = scale();
        (p.x as f64 / s, p.y as f64 / s)
    }

    /// Text as typed Unicode characters, polling takeover between chunks.
    fn characters(&self, generation: u64, text: &str) -> Result<(), Error> {
        let units: Vec<u16> = text.encode_utf16().collect();
        for chunk in units.chunks(UNICODE_CHUNK) {
            self.check(generation)?;
            self.check_keyboard(&[], &[])?;
            send(&chunk.iter().flat_map(|&u| [unicode(u, true), unicode(u, false)]).collect::<Vec<_>>())?;
        }
        Ok(())
    }

    pub fn click(&self, generation: u64, at: (f64, f64), button: &str, count: i64, hold: &[Modifier]) -> Result<(), Error> {
        let mut scope = ActionScope::new(&self.motion);
        let btn = MouseButton::of(button);
        let (down, up) = (btn.down_flag(), btn.up_flag());
        self.ready(generation, Some(at))?;
        let board = Board::now();
        let mut first = modifiers(&board, hold, true);
        first.push(move_to(at.0, at.1));                     // over the place first, as a hand would be
        send(&first)?;
        self.record_mods_down(hold);
        self.leave(at);
        scope.set_end(at);

        let clicks = count.clamp(1, 3);
        for n in 1..=clicks {
            if n > 1 {
                self.sleep_checked(generation, Duration::from_millis(20))?;
            } else {
                self.check(generation)?;
            }
            send(&[mouse(down, 0, 0, 0), mouse(up, 0, 0, 0)])?;
        }
        send(&modifiers(&board, hold, false))?;
        self.record_mods_up(hold);
        Ok(())
    }

    /// The left button down or up at a point; up goes whatever the user holds, or the button would stay down.
    pub fn press(&self, generation: u64, at: (f64, f64), down: bool) -> Result<(), Error> {
        let mut scope = ActionScope::new(&self.motion);
        if down {
            self.ready(generation, Some(at))?;
        }
        let b = if down { MOUSEEVENTF_LEFTDOWN } else { MOUSEEVENTF_LEFTUP };
        send(&[move_to(at.0, at.1), mouse(b, 0, 0, 0)])?;
        if down {
            self.record_button_down(MouseButton::Left);
        } else {
            self.record_button_up(MouseButton::Left);
        }
        self.leave(at);
        scope.set_end(at);
        Ok(())
    }

    pub fn move_to(&self, generation: u64, p: (f64, f64), duration: f64) -> Result<(), Error> {
        let mut scope = ActionScope::new(&self.motion);
        self.check(generation)?;
        access::check(None)?;
        let start = Input::pointer();
        let steps = ((duration / 0.016) as usize).max(1);
        for i in 1..=steps {
            self.check(generation)?;
            let t = i as f64 / steps as f64;
            let cur = (start.0 + (p.0 - start.0) * t, start.1 + (p.1 - start.1) * t);
            send(&[move_to(cur.0, cur.1)])?;
            self.leave(cur);
            scope.set_end(cur);
            if i < steps {
                self.sleep_checked(generation, Duration::from_secs_f64(duration / steps as f64))?;
            }
        }
        Ok(())
    }

    /// Hold the left button from where the pointer is and move to `p`.
    pub fn drag(&self, generation: u64, p: (f64, f64), duration: f64) -> Result<(), Error> {
        let mut scope = ActionScope::new(&self.motion);
        let start = Input::pointer();
        self.ready(generation, Some(start))?;
        send(&[move_to(start.0, start.1), mouse(MOUSEEVENTF_LEFTDOWN, 0, 0, 0)])?;
        self.record_button_down(MouseButton::Left);
        self.leave(start);
        scope.set_end(start);

        let steps = ((duration / 0.016) as usize).max(5);
        for i in 1..=steps {
            self.sleep_checked(generation, Duration::from_secs_f64(duration / steps as f64))?;
            let t = i as f64 / steps as f64;
            let cur = (start.0 + (p.0 - start.0) * t, start.1 + (p.1 - start.1) * t);
            send(&[move_to(cur.0, cur.1)])?;
            self.leave(cur);
            scope.set_end(cur);
        }
        self.check(generation)?;
        send(&[move_to(p.0, p.1), mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0)])?;
        self.record_button_up(MouseButton::Left);
        self.leave(p);
        scope.set_end(p);
        Ok(())
    }

    /// `amount` notches, up (or right) when positive, at `at` or where the pointer is; action::MOST_NOTCHES at most.
    pub fn scroll(&self, generation: u64, at: Option<(f64, f64)>, amount: i64, horizontal: bool, hold: &[Modifier]) -> Result<(), Error> {
        let mut scope = ActionScope::new(&self.motion);
        self.ready(generation, Some(at.unwrap_or_else(Input::pointer)))?;
        let board = Board::now();
        let mut events = Vec::new();
        if let Some(p) = at {
            events.push(move_to(p.0, p.1));
            self.leave(p);
            scope.set_end(p);
        }
        events.extend(modifiers(&board, hold, true));
        let flag = if horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL };
        let step = if amount > 0 { NOTCH } else { -NOTCH };
        for _ in 0..crate::action::notches(amount).unsigned_abs() {
            events.push(mouse(flag, 0, 0, step));
        }
        events.extend(modifiers(&board, hold, false));
        send(&events)
    }

    /// A combo such as "ctrl+shift+k": the modifiers down, the keys pressed and released, the modifiers up.
    /// Avoids injecting combinations that match a registered Kalino global hotkey.
    pub fn combo(&self, generation: u64, text: &str) -> Result<(), Error> {
        let _scope = ActionScope::new(&self.motion);
        self.ready(generation, None)?;
        let board = Board::now();
        let (mut mods, names) = keys::combo(text);
        let found = names.iter().map(|n| find(&board, n)).collect::<Result<Vec<_>, _>>()?;
        if found.iter().any(|k| k.1) && !mods.contains(&Modifier::Shift) {
            mods.push(Modifier::Shift);
        }
        let vks: Vec<u16> = found.iter().map(|k| k.0).collect();
        self.check_keyboard(&mods, &vks)?;
        pressed(&board, &mods, &vks)
    }

    /// One key down or up, a modifier or not.
    pub fn key(&self, generation: u64, name: &str, down: bool) -> Result<(), Error> {
        let _scope = ActionScope::new(&self.motion);
        if down {
            self.check(generation)?;
            access::check(None)?;
        }
        let board = Board::now();
        let vk = match keys::modifier(name).map(|m| m.vk()) {
            Some(vk) => vk,
            None => Some(find(&board, name)?.0),
        };
        let Some(vk) = vk else {
            return Ok(());
        };
        if down {
            self.check_keyboard(&[], &[vk])?;
            send(&[key(&board, vk, true)])?;
            self.record_key_down(vk);
        } else {
            send(&[key(&board, vk, false)])?;
            self.record_key_up(vk);
        }
        Ok(())
    }

    /// Text typed at the focus: as the keys that type it, a line break as the return key and a tab as the tab key; what
    /// the keyboard has no key for as characters, and all of it when an input method takes the letters.
    pub fn type_text(&self, generation: u64, text: &str) -> Result<(), Error> {
        let _scope = ActionScope::new(&self.motion);
        self.check(generation)?;
        let board = Board::now();
        if board.lags() {
            self.ready(generation, None)?;
            self.check_keyboard(&[], &[])?;
            return put_in(board.window, text);
        }
        let (composes, caps) = (board.composes(), board.caps_lock());
        for part in keys::typing(text) {
            self.check(generation)?;
            let strokes = match part {
                Typed::Key(name) => vec![KeyStroke::Key { vk: find(&board, name)?.0, shift: false }],
                Typed::Text(s) if composes => vec![KeyStroke::Text(s)],
                Typed::Text(s) => keys::strokes(&s, &|ch| board.types(ch, caps)),
            };
            for stroke in strokes {
                self.ready(generation, None)?;
                match stroke {
                    KeyStroke::Key { vk, shift } => {
                        let mods: &[Modifier] = if shift { &[Modifier::Shift] } else { &[] };
                        self.check_keyboard(mods, &[vk])?;
                        pressed(&board, mods, &[vk])?;
                        self.sleep_checked(generation, KEY_GAP)?;
                    }
                    KeyStroke::Text(s) => self.characters(generation, &s)?,
                }
            }
        }
        Ok(())
    }
}
