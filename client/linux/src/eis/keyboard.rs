//! EIS takes evdev codes. Read the keyboard's XKB map once for each layout and lock state and keep just the
//! reverse lookup tables. A key goes up by the code it went down with, even across a layout change.
use crate::dl::Library;
use reis::{ei::keyboard::KeymapType, event::Keymap};
use std::{
    collections::HashMap,
    ffi::{c_char, c_void, CStr},
    fs::File,
    os::unix::fs::FileExt,
    sync::OnceLock,
};
use xkeysym::key;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct Modifiers {
    pub group: u32,
    pub depressed: u32,
    pub latched: u32,
    pub locked: u32,
}

type Layout = HashMap<u32, (u32, Option<u32>)>; // keysym to evdev code and the Shift code it needs, if any

#[derive(Default)]
pub(super) struct Keyboard {
    layouts: HashMap<(u32, u32), Layout>, // group, locked modifiers
    held: Layout,
    shift: u32,
    control: u32,
    alt: u32,
    win: u32,
}

impl Keyboard {
    pub(super) fn new(keymap: Option<&Keymap>) -> Result<Self, String> {
        let map = keymap.ok_or("EIS did not provide a keyboard map")?;
        if map.type_ != KeymapType::Xkb || !(1..=16 * 1024 * 1024).contains(&map.size) {
            return Err("invalid EIS keyboard map".into());
        }
        let mut bytes = vec![0; map.size as usize];
        let file = File::from(map.fd.try_clone().map_err(|e| e.to_string())?);
        file.read_exact_at(&mut bytes, 0).map_err(|e| e.to_string())?;
        read(bytes.strip_suffix(&[0]).unwrap_or(&bytes))
    }

    fn modifier(&self, sym: u32) -> u32 {
        match sym {
            key::Shift_L | key::Shift_R => self.shift,
            key::Control_L | key::Control_R => self.control,
            key::Alt_L | key::Alt_R => self.alt,
            key::Super_L | key::Super_R => self.win,
            _ => 0,
        }
    }

    fn own(&self) -> u32 {
        self.held.iter().fold(0, |mask, (&sym, &(_, shift))| {
            mask | self.modifier(sym) | if shift.is_some() { self.shift } else { 0 }
        })
    }

    pub(super) fn conflict(&self, m: Modifiers) -> bool {
        m.latched != 0 || m.depressed & !self.own() != 0
    }

    fn layout(&self, m: Modifiers, chord: bool) -> Result<&Layout, String> {
        if self.conflict(m) {
            return Err("release external or latched keyboard modifiers before typing".into());
        }
        let layout = self.layouts.get(&(m.group, m.locked)).ok_or("unsupported EIS layout or keyboard lock")?;
        // Ctrl+v must stay Ctrl+v even where a lower case v would take Shift under Caps Lock.
        Ok(if chord { &self.layouts[&(m.group, 0)] } else { layout })
    }

    /// Check the entire run before typing its first character. A held modifier could turn it into shortcuts.
    pub(super) fn preflight(&self, m: Modifiers, text: &str) -> Result<(), String> {
        if !self.held.is_empty() {
            return Err("release held keys before typing text".into());
        }
        let layout = self.layout(m, false)?;
        if !text.bytes().all(|b| (b' '..=b'~').contains(&b) && layout.contains_key(&u32::from(b))) {
            return Err("text cannot be typed on this EIS keyboard layout".into());
        }
        Ok(())
    }

    // Check the exact shortcut before taking ownership of the clipboard.
    pub(super) fn check_paste(&self, m: Modifiers, combo: &[u32]) -> Result<(), String> {
        let layout = self.layout(m, true)?;
        if !self.held.is_empty() || !combo.iter().all(|sym| matches!(layout.get(sym), Some((_, None)))) {
            return Err("cannot send the paste shortcut on this EIS keyboard".into());
        }
        Ok(())
    }

    /// An explicit Shift press and one or more shifted keys can all be holding the same physical Shift.
    fn in_use(&self, code: u32) -> bool {
        self.held.values().any(|&(k, shift)| k == code || shift == Some(code))
    }

    pub(super) fn key(&mut self, m: Modifiers, sym: u32, down: bool) -> Result<Vec<(u32, bool)>, String> {
        let mut events = Vec::new();
        if down {
            let chord = self.modifier(sym) != 0 || self.own() != 0;
            let &(code, mut shift) =
                self.layout(m, chord)?.get(&sym).ok_or_else(|| format!("keysym {sym:#x} missing from EIS map"))?;
            if self.held.contains_key(&sym) || self.held.values().any(|&(k, _)| k == code) {
                return Err("EIS key already held".into());
            }
            if shift.is_some() {
                if let Some(&(k, _)) = self.held.get(&key::Shift_L).or_else(|| self.held.get(&key::Shift_R)) {
                    shift = Some(k);
                }
            }
            if let Some(k) = shift.filter(|&k| !self.in_use(k)) {
                events.push((k, true));
            }
            if !self.in_use(code) {
                events.push((code, true));
            }
            self.held.insert(sym, (code, shift));
        } else if let Some((code, shift)) = self.held.remove(&sym) {
            if !self.in_use(code) {
                events.push((code, false));
            }
            if let Some(k) = shift.filter(|&k| !self.in_use(k)) {
                events.push((k, false));
            }
        }
        Ok(events)
    }
}

type Ptr = *mut c_void;

fn read(bytes: &[u8]) -> Result<Keyboard, String> {
    static LIB: OnceLock<Result<Library, String>> = OnceLock::new();
    let lib = LIB.get_or_init(|| Library::open(b"libxkbcommon.so.0")).as_ref().map_err(Clone::clone)?;
    // SAFETY: libxkbcommon.so.0 ABI. Resolve all functions before allocating, release the objects here.
    unsafe {
        macro_rules! find {
            ($name:literal) => {
                std::mem::transmute::<Ptr, _>(lib.find($name)?)
            };
        }
        let context: unsafe extern "C" fn(u32) -> Ptr = find!("xkb_context_new");
        let free_context: unsafe extern "C" fn(Ptr) = find!("xkb_context_unref");
        let compile: unsafe extern "C" fn(Ptr, *const c_char, usize, u32, u32) -> Ptr =
            find!("xkb_keymap_new_from_buffer");
        let free_map: unsafe extern "C" fn(Ptr) = find!("xkb_keymap_unref");
        let groups: unsafe extern "C" fn(Ptr) -> u32 = find!("xkb_keymap_num_layouts");
        let index: unsafe extern "C" fn(Ptr, *const c_char) -> u32 = find!("xkb_keymap_mod_get_index");
        let new_state: unsafe extern "C" fn(Ptr) -> Ptr = find!("xkb_state_new");
        let free_state: unsafe extern "C" fn(Ptr) = find!("xkb_state_unref");
        let update: unsafe extern "C" fn(Ptr, u32, u32, u32, u32, u32, u32) -> u32 = find!("xkb_state_update_mask");
        let symbol: unsafe extern "C" fn(Ptr, u32) -> u32 = find!("xkb_state_key_get_one_sym");
        let ctx = context(0);
        if ctx.is_null() {
            return Err("cannot initialize XKB".into());
        }
        let map = compile(ctx, bytes.as_ptr().cast(), bytes.len(), 1, 0);
        free_context(ctx);
        if map.is_null() {
            return Err("cannot compile EIS keyboard map".into());
        }
        let state = new_state(map);
        if state.is_null() {
            free_map(map);
            return Err("cannot initialize XKB state".into());
        }
        let mask = |name: &CStr| 1u32.checked_shl(index(map, name.as_ptr())).unwrap_or(0);
        let (caps, num) = (mask(c"Lock"), mask(c"Mod2"));
        let mut keyboard = Keyboard {
            shift: mask(c"Shift"),
            control: mask(c"Control"),
            alt: mask(c"Mod1"),
            win: mask(c"Mod4"),
            ..Keyboard::default()
        };
        for group in 0..groups(map) {
            for locked in [0, caps, num, caps | num] {
                let mut layout = Layout::new();
                for shifted in [false, true] {
                    let shift = if shifted {
                        // The physical Shift key comes from the base layout, even when Lock changes the keysyms.
                        let base = keyboard.layouts.get(&(group, 0)).unwrap_or(&layout);
                        let Some(&(k, _)) = base.get(&key::Shift_L).or_else(|| base.get(&key::Shift_R)) else { break };
                        Some(k)
                    } else {
                        None
                    };
                    update(state, if shifted { keyboard.shift } else { 0 }, 0, locked, 0, 0, group);
                    for code in 1..=767 {
                        // Linux KEY_MAX. XKB codes start eight above evdev.
                        let sym = symbol(state, code + 8);
                        if sym != 0 && shift != Some(code) {
                            layout.entry(sym).or_insert((code, shift));
                        }
                    }
                }
                keyboard.layouts.insert((group, locked), layout);
            }
        }
        free_state(state);
        free_map(map);
        if keyboard.layouts.values().all(Layout::is_empty) {
            return Err("empty EIS keyboard map".into());
        }
        Ok(keyboard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyboard() -> Keyboard {
        let plain = Layout::from([
            (key::Shift_L, (42, None)),
            (key::Shift_R, (54, None)),
            (key::Control_L, (29, None)),
            (key::a, (30, None)),
            (key::A, (30, Some(42))),
            (key::v, (47, None)),
            (key::V, (47, Some(42))),
        ]);
        let mut caps = plain.clone();
        caps.insert(key::v, (47, Some(42)));
        caps.insert(key::V, (47, None));
        Keyboard {
            layouts: HashMap::from([((0, 0), plain), ((0, 2), caps)]),
            shift: 1,
            control: 4,
            ..Keyboard::default()
        }
    }

    #[test]
    fn preflight_checks_every_character_and_external_modifiers() {
        let mut k = keyboard();
        let m = Modifiers::default();
        assert!(Keyboard::new(None).is_err());
        k.preflight(m, "aAvV").unwrap();
        assert!(k.preflight(m, "aAvV?").is_err());
        for changed in [
            Modifiers { depressed: 1, ..m },
            Modifiers { latched: 4, ..m },
            Modifiers { locked: 8, ..m },
            Modifiers { group: 1, ..m },
        ] {
            assert!(k.preflight(changed, "a").is_err());
            assert!(k.key(changed, key::a, true).is_err());
        }
        assert!(k.held.is_empty());
    }

    #[test]
    fn caps_lock_changes_typing_but_not_shortcuts() {
        let mut k = keyboard();
        let caps = Modifiers { locked: 2, ..Modifiers::default() };
        k.check_paste(caps, &[key::Control_L, key::v]).unwrap();
        assert!(k.check_paste(caps, &[key::Control_L, key::x]).is_err());
        assert!(k.check_paste(Modifiers { depressed: 1, ..caps }, &[key::Control_L, key::v]).is_err());
        assert_eq!(k.key(caps, key::v, true).unwrap(), [(42, true), (47, true)]);
        assert!(k.key(Modifiers::default(), key::v, true).is_err());
        let changed = Modifiers { depressed: 4, group: 1, ..caps };
        assert_eq!(k.key(changed, key::v, false).unwrap(), [(47, false), (42, false)]);
        assert_eq!(k.key(caps, key::Control_L, true).unwrap(), [(29, true)]);
        let ctrl = Modifiers { depressed: 4, ..caps };
        assert!(k.preflight(ctrl, "v").is_err());
        assert_eq!(k.key(ctrl, key::v, true).unwrap(), [(47, true)]);
    }

    #[test]
    fn shift_is_released_only_after_its_last_use() {
        let m = Modifiers::default();
        let shifted = Modifiers { depressed: 1, ..m };
        for first in [key::Shift_L, key::A] {
            let mut k = keyboard();
            assert_eq!(k.key(m, key::A, true).unwrap(), [(42, true), (30, true)]);
            assert!(k.key(shifted, key::Shift_L, true).unwrap().is_empty());
            let last = if first == key::A { key::Shift_L } else { key::A };
            let mut released = k.key(shifted, first, false).unwrap();
            released.extend(k.key(shifted, last, false).unwrap());
            assert_eq!(released, [(30, false), (42, false)]);
            assert!(k.conflict(shifted));
        }
        let mut k = keyboard();
        assert_eq!(k.key(m, key::Shift_R, true).unwrap(), [(54, true)]);
        assert_eq!(k.key(shifted, key::A, true).unwrap(), [(30, true)]);
        assert!(k.key(shifted, key::Shift_R, false).unwrap().is_empty());
        assert_eq!(k.key(shifted, key::A, false).unwrap(), [(30, false), (54, false)]);
    }
}
