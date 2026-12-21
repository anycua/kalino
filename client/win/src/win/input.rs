//! The agent's hands: mouse, keyboard and wheel events sent as the user's own would come (SendInput), each marked
//! so the watch on the user's hand can tell them from the user's. Positions arrive in logical units and go out in
//! pixels of the primary screen. Text goes as Unicode characters, which no input method (Pinyin, say) catches.

use super::screen::{pixels, scale};
use crate::keys::{self, Modifier, Typed};
use crate::wire::{bad, unable, Error};
use std::sync::Mutex;
use std::time::Duration;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

/// Set on every event the agent sends (dwExtraInfo).
pub const MARK: usize = 0x05D_0A6E;
/// What one notch of a wheel sends.
const NOTCH: i32 = 120;

pub struct Input {
    left: Mutex<(f64, f64)>,     // where the last action left the pointer, in logical units
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags,
        time: 0, dwExtraInfo: MARK } } }
}

fn key(vk: u16, down: bool) -> INPUT {
    let mut flags = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    if keys::extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan,
        dwFlags: flags, time: 0, dwExtraInfo: MARK } } }
}

fn unicode(unit: u16, down: bool) -> INPUT {
    let flags = if down { KEYEVENTF_UNICODE } else { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit,
        dwFlags: flags, time: 0, dwExtraInfo: MARK } } }
}

/// Send events as one batch, nothing of the user's in between.
pub fn send(events: &[INPUT]) -> Result<(), Error> {
    if events.is_empty() {
        return Ok(());
    }
    let n = unsafe { SendInput(events, std::mem::size_of::<INPUT>() as i32) };
    if n as usize != events.len() {
        return unable("Windows held the input back: a window run as administrator is in front, or the screen is locked");
    }
    Ok(())
}

/// A point in logical units as SendInput's absolute coordinates on the primary screen (0 to 65535 across it).
fn absolute(x: f64, y: f64) -> (i32, i32) {
    let (w, h) = pixels();
    let s = scale();
    let to = |v: f64, n: i32| (((v * s).floor() + 0.5) * 65536.0 / n as f64).round().clamp(0.0, 65535.0) as i32;
    (to(x, w), to(y, h))
}

fn move_to(x: f64, y: f64) -> INPUT {
    let (dx, dy) = absolute(x, y);
    mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, dx, dy, 0)
}

fn layout(ch: char) -> Option<u16> {
    let r = unsafe { VkKeyScanW(ch as u16) };
    if r == -1 || (r >> 8) & 0xFF != 0 {
        return None;
    }
    Some((r & 0xFF) as u16)
}

fn find(name: &str) -> Result<(u16, bool), Error> {
    keys::key(name, Some(&layout)).map_or_else(|| bad(format!("no key named {name}")), Ok)
}

fn modifiers(mods: &[Modifier], down: bool) -> Vec<INPUT> {
    let codes: Vec<u16> = mods.iter().filter_map(|m| m.vk()).collect();
    if down {
        codes.iter().map(|&c| key(c, true)).collect()
    } else {
        codes.iter().rev().map(|&c| key(c, false)).collect()
    }
}

impl Input {
    pub fn new() -> Input {
        Input { left: Mutex::new((-1e9, -1e9)) }
    }

    /// Where the last action left the pointer, in logical units.
    pub fn placed(&self) -> (f64, f64) {
        *self.left.lock().unwrap()
    }

    fn leave(&self, p: (f64, f64)) {
        *self.left.lock().unwrap() = p;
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

    pub fn click(&self, at: (f64, f64), button: &str, count: i64, hold: &[Modifier]) -> Result<(), Error> {
        let (down, up) = match button {
            "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        };
        let mut first = modifiers(hold, true);
        first.push(move_to(at.0, at.1));                     // over the place first, as a hand would be
        send(&first)?;
        for n in 1..=count.clamp(1, 3) {
            if n > 1 {
                std::thread::sleep(Duration::from_millis(20));
            }
            send(&[mouse(down, 0, 0, 0), mouse(up, 0, 0, 0)])?;
        }
        send(&modifiers(hold, false))?;
        self.leave(at);
        Ok(())
    }

    pub fn press(&self, at: (f64, f64), down: bool) -> Result<(), Error> {
        let b = if down { MOUSEEVENTF_LEFTDOWN } else { MOUSEEVENTF_LEFTUP };
        send(&[move_to(at.0, at.1), mouse(b, 0, 0, 0)])?;
        self.leave(at);
        Ok(())
    }

    pub fn move_to(&self, p: (f64, f64), duration: f64) -> Result<(), Error> {
        let start = Input::pointer();
        let steps = ((duration / 0.016) as usize).max(1);
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            send(&[move_to(start.0 + (p.0 - start.0) * t, start.1 + (p.1 - start.1) * t)])?;
            if i < steps {
                std::thread::sleep(Duration::from_secs_f64(duration / steps as f64));
            }
        }
        self.leave(p);
        Ok(())
    }

    /// Hold the left button from where the pointer is and move to `p`.
    pub fn drag(&self, p: (f64, f64), duration: f64) -> Result<(), Error> {
        let start = Input::pointer();
        send(&[move_to(start.0, start.1), mouse(MOUSEEVENTF_LEFTDOWN, 0, 0, 0)])?;
        let steps = ((duration / 0.016) as usize).max(5);
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            std::thread::sleep(Duration::from_secs_f64(duration / steps as f64));
            send(&[move_to(start.0 + (p.0 - start.0) * t, start.1 + (p.1 - start.1) * t)])?;
        }
        send(&[move_to(p.0, p.1), mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0)])?;
        self.leave(p);
        Ok(())
    }

    /// `amount` notches, up (or right) when positive, at `at` or where the pointer is.
    pub fn scroll(&self, at: Option<(f64, f64)>, amount: i64, horizontal: bool, hold: &[Modifier]) -> Result<(), Error> {
        let mut events = Vec::new();
        if let Some(p) = at {
            events.push(move_to(p.0, p.1));
            self.leave(p);
        }
        events.extend(modifiers(hold, true));
        let flag = if horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL };
        let step = if amount > 0 { NOTCH } else { -NOTCH };
        for _ in 0..amount.unsigned_abs().min(50) {
            events.push(mouse(flag, 0, 0, step));
        }
        events.extend(modifiers(hold, false));
        send(&events)
    }

    /// A combo such as "ctrl+shift+k": the modifiers down, the keys pressed and released, the modifiers up.
    pub fn combo(&self, text: &str) -> Result<(), Error> {
        let (mut mods, names) = keys::combo(text);
        let found = names.iter().map(|n| find(n)).collect::<Result<Vec<_>, _>>()?;
        if found.iter().any(|k| k.1) && !mods.contains(&Modifier::Shift) {
            mods.push(Modifier::Shift);
        }
        let mut events = modifiers(&mods, true);
        events.extend(found.iter().map(|k| key(k.0, true)));
        events.extend(found.iter().rev().map(|k| key(k.0, false)));
        events.extend(modifiers(&mods, false));
        send(&events)
    }

    /// One key down or up, a modifier or not.
    pub fn key(&self, name: &str, down: bool) -> Result<(), Error> {
        if let Some(m) = keys::modifier(name) {
            return match m.vk() {
                Some(vk) => send(&[key(vk, down)]),
                None => Ok(()),
            };
        }
        let (vk, _) = find(name)?;
        send(&[key(vk, down)])
    }

    /// Text typed at the focus: characters as Unicode, a line break as the return key and a tab as the tab key.
    pub fn type_text(&self, text: &str) -> Result<(), Error> {
        for part in keys::typing(text) {
            match part {
                Typed::Key(name) => {
                    let (vk, _) = find(name)?;
                    send(&[key(vk, true), key(vk, false)])?;
                }
                Typed::Text(s) => {
                    let units: Vec<u16> = s.encode_utf16().collect();
                    for chunk in units.chunks(32) {
                        let events: Vec<INPUT> = chunk.iter().flat_map(|&u| [unicode(u, true), unicode(u, false)]).collect();
                        send(&events)?;
                    }
                }
            }
        }
        Ok(())
    }
}
