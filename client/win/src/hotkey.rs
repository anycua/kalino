//! Pure-logic global hotkey parsing, validation, formatting, configuration, and combo collision checks.
//! Mirrors Win32 `RegisterHotKey` modifier flags without depending on Win32 headers so unit tests run anywhere.

use crate::keys::Modifier;
use std::fmt;

mod dispatch;
pub use dispatch::*;

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const VK_RCONTROL: u32 = 0xA3;
pub const VK_RMENU: u32 = 0xA5;
pub const VK_APPS: u32 = 0x5D;
pub const VK_F23: u32 = 0x86;

pub const VK_BACK: u32 = 0x08;
pub const VK_TAB: u32 = 0x09;
pub const VK_RETURN: u32 = 0x0D;
pub const VK_PAUSE: u32 = 0x13;
pub const VK_ESCAPE: u32 = 0x1B;
pub const VK_SPACE: u32 = 0x20;
pub const VK_PRIOR: u32 = 0x21;
pub const VK_NEXT: u32 = 0x22;
pub const VK_END: u32 = 0x23;
pub const VK_HOME: u32 = 0x24;
pub const VK_LEFT: u32 = 0x25;
pub const VK_UP: u32 = 0x26;
pub const VK_RIGHT: u32 = 0x27;
pub const VK_DOWN: u32 = 0x28;
pub const VK_INSERT: u32 = 0x2D;
pub const VK_DELETE: u32 = 0x2E;
pub const VK_F1: u32 = 0x70;
pub const VK_F4: u32 = 0x73;
pub const VK_F11: u32 = 0x7A;
pub const VK_F12: u32 = 0x7B;
pub const VK_F13: u32 = 0x7C;
pub const VK_F24: u32 = 0x87;
pub const VK_OEM_1: u32 = 0xBA;
pub const VK_OEM_PLUS: u32 = 0xBB;
pub const VK_OEM_COMMA: u32 = 0xBC;
pub const VK_OEM_MINUS: u32 = 0xBD;
pub const VK_OEM_PERIOD: u32 = 0xBE;
pub const VK_OEM_2: u32 = 0xBF;
pub const VK_OEM_3: u32 = 0xC0;
pub const VK_OEM_4: u32 = 0xDB;
pub const VK_OEM_5: u32 = 0xDC;
pub const VK_OEM_6: u32 = 0xDD;
pub const VK_OEM_7: u32 = 0xDE;

pub const DEFAULT_LISTEN: &str = "Ctrl+Alt+Space";
pub const DEFAULT_ALWAYS_LISTEN: &str = "Ctrl+Alt+L";
pub const DEFAULT_STOP: &str = "Ctrl+Alt+Esc";
pub const DEFAULT_PANEL: &str = "Ctrl+Alt+K";
pub const DEFAULT_QUICK: &str = "Ctrl+Alt+Enter";

const PRIMARY_MODS: u32 = MOD_CONTROL | MOD_ALT | MOD_WIN;
const KNOWN_MODS: u32 = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    Listen,
    Stop,
    Panel,
    Quick,
    AlwaysListen,
}

impl HotkeyAction {
    // Keep legacy bindings first if an older configuration already used Ctrl+Alt+L.
    pub const ALL: [HotkeyAction; 5] = [
        HotkeyAction::Listen,
        HotkeyAction::Stop,
        HotkeyAction::Panel,
        HotkeyAction::Quick,
        HotkeyAction::AlwaysListen,
    ];

    pub fn key_name(self) -> &'static str {
        match self {
            HotkeyAction::Listen => "listen",
            HotkeyAction::AlwaysListen => "always_listen",
            HotkeyAction::Stop => "stop",
            HotkeyAction::Panel => "panel",
            HotkeyAction::Quick => "quick",
        }
    }

    pub fn default_str(self) -> &'static str {
        match self {
            HotkeyAction::Listen => DEFAULT_LISTEN,
            HotkeyAction::AlwaysListen => DEFAULT_ALWAYS_LISTEN,
            HotkeyAction::Stop => DEFAULT_STOP,
            HotkeyAction::Panel => DEFAULT_PANEL,
            HotkeyAction::Quick => DEFAULT_QUICK,
        }
    }

    pub fn default_spec(self) -> HotkeySpec {
        HotkeySpec::parse(self.default_str()).expect("built-in default hotkey must be valid")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotkeyError {
    Empty,
    UnknownToken(String),
    ModifierOnly,
    MultipleKeys,
    BareEscape,
    ReservedKey(String),
    NeedsModifier,
}

impl fmt::Display for HotkeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HotkeyError::Empty => write!(f, "hotkey is empty"),
            HotkeyError::UnknownToken(tok) => write!(f, "unknown key token: {tok}"),
            HotkeyError::ModifierOnly => write!(f, "hotkey must include a non-modifier key"),
            HotkeyError::MultipleKeys => write!(f, "hotkey can only include one non-modifier key"),
            HotkeyError::BareEscape => write!(f, "bare Esc cannot be registered as a global hotkey"),
            HotkeyError::ReservedKey(name) => write!(f, "{name} is reserved by Windows"),
            HotkeyError::NeedsModifier => {
                write!(f, "use Ctrl, Alt, Win or a supported standalone shortcut")
            }
        }
    }
}

impl std::error::Error for HotkeyError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HotkeySpec {
    pub mods: u32,
    pub vk: u32,
}

impl HotkeySpec {
    pub fn new(mods: u32, vk: u32) -> Result<Self, HotkeyError> {
        let clean_mods = mods & KNOWN_MODS;
        Self::validate(clean_mods, vk)?;
        Ok(Self { mods: clean_mods, vk })
    }

    /// Builds and validates a `HotkeySpec` directly from a Win32 `WM_KEYDOWN` / `WM_SYSKEYDOWN` event.
    pub fn from_key_event(vk: u32, ctrl: bool, alt: bool, shift: bool, win: bool) -> Result<Self, HotkeyError> {
        let mut mods = 0u32;
        if ctrl {
            mods |= MOD_CONTROL;
        }
        if alt {
            mods |= MOD_ALT;
        }
        if shift {
            mods |= MOD_SHIFT;
        }
        if win {
            mods |= MOD_WIN;
        }
        Self::new(mods, vk)
    }

    pub fn validate(mods: u32, vk: u32) -> Result<(), HotkeyError> {
        if vk == 0 || (is_modifier_vk(vk) && !(mods == 0 && matches!(vk, VK_RCONTROL | VK_RMENU))) {
            return Err(HotkeyError::ModifierOnly);
        }
        if vk == VK_F12 {
            return Err(HotkeyError::ReservedKey("F12".into()));
        }
        let m = mods & KNOWN_MODS;
        if m == 0 && vk == VK_ESCAPE {
            return Err(HotkeyError::BareEscape);
        }
        if format_vk(vk).is_none() {
            return Err(HotkeyError::UnknownToken(format!("0x{vk:02X}")));
        }
        if m & PRIMARY_MODS == 0 {
            let allowed_without_primary = if m == 0 {
                is_standalone_key(vk)
            } else if m == MOD_SHIFT {
                is_shift_standalone_key(vk)
            } else {
                false
            };
            if !allowed_without_primary {
                return Err(HotkeyError::NeedsModifier);
            }
        }
        if m == (MOD_CONTROL | MOD_ALT) && vk == VK_DELETE {
            return Err(HotkeyError::ReservedKey("Ctrl+Alt+Delete".into()));
        }
        if m == MOD_ALT && vk == VK_TAB {
            return Err(HotkeyError::ReservedKey("Alt+Tab".into()));
        }
        if m == MOD_ALT && vk == VK_F4 {
            return Err(HotkeyError::ReservedKey("Alt+F4".into()));
        }
        if m == MOD_WIN && vk == 'L' as u32 {
            return Err(HotkeyError::ReservedKey("Win+L".into()));
        }
        Ok(())
    }

    pub fn parse(input: &str) -> Result<Self, HotkeyError> {
        let trimmed = input.trim();
        match trimmed.to_ascii_lowercase().as_str() {
            "copilot" => return Self::new(MOD_WIN | MOD_SHIFT, VK_F23),
            "right ctrl" | "right control" | "rctrl" => return Self::new(0, VK_RCONTROL),
            "right alt" | "ralt" => return Self::new(0, VK_RMENU),
            _ => {}
        }
        if trimmed.is_empty() {
            return Err(HotkeyError::Empty);
        }
        let tokens = split_tokens(trimmed);
        if tokens.is_empty() {
            return Err(HotkeyError::Empty);
        }
        let mut mods = 0u32;
        let mut key_vk: Option<u32> = None;
        for raw in tokens {
            let tok = raw.trim();
            if tok.is_empty() {
                continue;
            }
            if let Some(flag) = parse_modifier(tok) {
                mods |= flag;
            } else if let Some(vk) = parse_vk(tok) {
                if key_vk.is_some() {
                    return Err(HotkeyError::MultipleKeys);
                }
                key_vk = Some(vk);
            } else {
                return Err(HotkeyError::UnknownToken(tok.to_string()));
            }
        }
        let Some(vk) = key_vk else {
            return Err(HotkeyError::ModifierOnly);
        };
        Self::new(mods, vk)
    }

    pub fn format(&self) -> String {
        if self.vk == VK_F23 && self.mods == MOD_WIN | MOD_SHIFT {
            return "Copilot".into();
        }
        let mut parts: Vec<String> = Vec::new();
        if self.mods & MOD_CONTROL != 0 {
            parts.push("Ctrl".into());
        }
        if self.mods & MOD_ALT != 0 {
            parts.push("Alt".into());
        }
        if self.mods & MOD_SHIFT != 0 {
            parts.push("Shift".into());
        }
        if self.mods & MOD_WIN != 0 {
            parts.push("Win".into());
        }
        if let Some(k) = format_vk(self.vk) {
            parts.push(k);
        }
        parts.join("+")
    }

    /// Whether a `SendInput` combo (`mods` + `vks`) would trigger this registered hotkey.
    pub fn matches_combo(&self, mods: &[Modifier], vks: &[u16]) -> bool {
        self.matches_combo_with_held(&[], mods, vks)
    }

    /// Explicit key_down actions and the current combo contribute to the same OS modifier mask.
    pub fn matches_combo_with_held(&self, held: &[u16], mods: &[Modifier], vks: &[u16]) -> bool {
        let mut mask = held.iter().fold(0, |m, &vk| m | modifier_flag_of_vk(vk as u32));
        for m in mods {
            mask |= match m {
                Modifier::Control => MOD_CONTROL,
                Modifier::Alt => MOD_ALT,
                Modifier::Shift => MOD_SHIFT,
                Modifier::Win => MOD_WIN,
                Modifier::Function => 0,
            };
        }
        mask == self.mods && vks.iter().any(|&vk| vk as u32 == self.vk)
    }

    /// Whether pressing `vk` while `held_vks` are already held by the agent would trigger this hotkey.
    pub fn matches_vk_with_held(&self, held_vks: &[u16], vk: u16) -> bool {
        self.matches_combo_with_held(held_vks, &[], &[vk])
    }
}

impl fmt::Display for HotkeySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeyConfig {
    pub listen: String,
    pub always_listen: String,
    pub stop: String,
    pub panel: String,
    pub quick: String,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            listen: DEFAULT_LISTEN.into(),
            always_listen: DEFAULT_ALWAYS_LISTEN.into(),
            stop: DEFAULT_STOP.into(),
            panel: DEFAULT_PANEL.into(),
            quick: DEFAULT_QUICK.into(),
        }
    }
}

impl HotkeyConfig {
    pub fn get(&self, action: HotkeyAction) -> &str {
        match action {
            HotkeyAction::Listen => &self.listen,
            HotkeyAction::AlwaysListen => &self.always_listen,
            HotkeyAction::Stop => &self.stop,
            HotkeyAction::Panel => &self.panel,
            HotkeyAction::Quick => &self.quick,
        }
    }

    pub fn set(&mut self, action: HotkeyAction, spec: &HotkeySpec) {
        let formatted = spec.format();
        match action {
            HotkeyAction::Listen => self.listen = formatted,
            HotkeyAction::AlwaysListen => self.always_listen = formatted,
            HotkeyAction::Stop => self.stop = formatted,
            HotkeyAction::Panel => self.panel = formatted,
            HotkeyAction::Quick => self.quick = formatted,
        }
    }

    pub fn parsed(&self, action: HotkeyAction) -> Result<HotkeySpec, HotkeyError> {
        HotkeySpec::parse(self.get(action))
    }

    pub fn normalized_or_default(action: HotkeyAction, raw: Option<&str>) -> String {
        raw.and_then(|s| HotkeySpec::parse(s).ok())
            .map(|spec| spec.format())
            .unwrap_or_else(|| action.default_str().into())
    }

    /// Returns another action already bound to `spec`, if any.
    pub fn conflict_for(&self, action: HotkeyAction, spec: HotkeySpec) -> Option<HotkeyAction> {
        HotkeyAction::ALL
            .into_iter()
            .find(|&other| other != action && self.parsed(other).ok() == Some(spec))
    }

    pub fn conflicts(&self) -> Vec<(HotkeyAction, HotkeyAction)> {
        let mut out = Vec::new();
        let specs: Vec<(HotkeyAction, Option<HotkeySpec>)> = HotkeyAction::ALL
            .iter()
            .map(|&a| (a, self.parsed(a).ok()))
            .collect();
        for i in 0..specs.len() {
            for j in (i + 1)..specs.len() {
                if let (Some(a), Some(b)) = (specs[i].1, specs[j].1) {
                    if a == b {
                        out.push((specs[i].0, specs[j].0));
                    }
                }
            }
        }
        out
    }
}

fn split_tokens(input: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut piece = String::new();
    for ch in input.chars() {
        if ch == '+' && !piece.trim().is_empty() {
            parts.push(std::mem::take(&mut piece));
        } else {
            piece.push(ch);
        }
    }
    if !piece.trim().is_empty() {
        parts.push(piece);
    }
    parts
}

fn parse_modifier(tok: &str) -> Option<u32> {
    match tok.to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "cmd" | "command" | "lctrl" | "rctrl" => Some(MOD_CONTROL),
        "alt" | "opt" | "option" | "lalt" | "ralt" => Some(MOD_ALT),
        "shift" | "lshift" | "rshift" => Some(MOD_SHIFT),
        "win" | "windows" | "super" | "meta" | "start" | "lwin" | "rwin" => Some(MOD_WIN),
        _ => None,
    }
}

pub fn is_modifier_vk(vk: u32) -> bool {
    matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

/// Formats currently held modifier booleans in canonical order (`Ctrl+Alt+Shift+Win`).
pub fn format_modifiers(ctrl: bool, alt: bool, shift: bool, win: bool) -> String {
    let mut parts: Vec<&'static str> = Vec::new();
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    if win {
        parts.push("Win");
    }
    parts.join("+")
}

fn is_function_key(vk: u32) -> bool {
    matches!(vk, VK_F1..=VK_F11 | VK_F13..=VK_F24)
}

fn is_standalone_key(vk: u32) -> bool {
    is_function_key(vk) || matches!(vk, VK_PAUSE | VK_INSERT | VK_APPS | VK_RCONTROL | VK_RMENU)
}

fn is_shift_standalone_key(vk: u32) -> bool {
    is_function_key(vk)
}

fn modifier_flag_of_vk(vk: u32) -> u32 {
    match vk {
        0x11 | 0xA2 | 0xA3 => MOD_CONTROL,
        0x12 | 0xA4 | 0xA5 => MOD_ALT,
        0x10 | 0xA0 | 0xA1 => MOD_SHIFT,
        0x5B | 0x5C => MOD_WIN,
        _ => 0,
    }
}

fn parse_vk(tok: &str) -> Option<u32> {
    let lower = tok.to_ascii_lowercase();
    match lower.as_str() {
        "esc" | "escape" => return Some(VK_ESCAPE),
        "apps" | "menu" => return Some(VK_APPS),
        "pause" | "pausebreak" | "break" => return Some(VK_PAUSE),
        "space" | "spacebar" => return Some(VK_SPACE),
        "enter" | "return" => return Some(VK_RETURN),
        "tab" => return Some(VK_TAB),
        "backspace" | "back_space" => return Some(VK_BACK),
        "delete" | "del" => return Some(VK_DELETE),
        "insert" | "ins" => return Some(VK_INSERT),
        "home" => return Some(VK_HOME),
        "end" => return Some(VK_END),
        "pageup" | "pgup" | "page_up" => return Some(VK_PRIOR),
        "pagedown" | "pgdn" | "page_down" => return Some(VK_NEXT),
        "left" | "arrowleft" => return Some(VK_LEFT),
        "up" | "arrowup" => return Some(VK_UP),
        "right" | "arrowright" => return Some(VK_RIGHT),
        "down" | "arrowdown" => return Some(VK_DOWN),
        _ => {}
    }
    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x6F + n);
            }
        }
    }
    let mut chars = tok.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let lower_ch = ch.to_ascii_lowercase();
    match lower_ch {
        'a'..='z' => Some(0x41 + (lower_ch as u32 - 'a' as u32)),
        '0'..='9' => Some(lower_ch as u32),
        ';' => Some(0xBA),
        '=' => Some(0xBB),
        ',' => Some(0xBC),
        '-' => Some(0xBD),
        '.' => Some(0xBE),
        '/' => Some(0xBF),
        '`' => Some(0xC0),
        '[' => Some(0xDB),
        '\\' => Some(0xDC),
        ']' => Some(0xDD),
        '\'' => Some(0xDE),
        _ => None,
    }
}

fn format_vk(vk: u32) -> Option<String> {
    let s = match vk {
        VK_ESCAPE => "Esc",
        VK_RCONTROL => "Right Ctrl",
        VK_RMENU => "Right Alt",
        VK_APPS => "Apps",
        VK_PAUSE => "Pause",
        VK_SPACE => "Space",
        VK_RETURN => "Enter",
        VK_TAB => "Tab",
        VK_BACK => "Backspace",
        VK_DELETE => "Delete",
        VK_INSERT => "Insert",
        VK_HOME => "Home",
        VK_END => "End",
        VK_PRIOR => "PageUp",
        VK_NEXT => "PageDown",
        VK_LEFT => "Left",
        VK_UP => "Up",
        VK_RIGHT => "Right",
        VK_DOWN => "Down",
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        0x30..=0x39 => return Some((vk as u8 as char).to_string()),
        0x41..=0x5A => return Some((vk as u8 as char).to_string()),
        VK_F1..=VK_F24 => return Some(format!("F{}", vk - 0x6F)),
        _ => return None,
    };
    Some(s.into())
}
