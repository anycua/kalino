//! Publish all dual-slot bindings atomically via a lightweight SeqLock.
//! The low-level keyboard hook never takes a mutex.

use crate::hotkey::{Bindings, HotkeyAction, HotkeyConfig, HotkeySlot, HotkeySpec};
use crate::keys::Modifier;
use std::sync::atomic::{fence, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VSC_TO_VK_EX};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

pub const WM_RECORDED: u32 = WM_APP + 32;
static CAPTURE: AtomicIsize = AtomicIsize::new(0);
static ACTIVE_SEQ: AtomicU32 = AtomicU32::new(0);
static ACTIVE_WORDS: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

fn store_bindings(b: Bindings) {
    let words = b.pack();
    ACTIVE_SEQ.fetch_add(1, Ordering::AcqRel); // odd = write in progress
    fence(Ordering::Release);
    for (slot, word) in ACTIVE_WORDS.iter().zip(words) {
        slot.store(word, Ordering::Relaxed);
    }
    fence(Ordering::Release);
    ACTIVE_SEQ.fetch_add(1, Ordering::Release); // even = stable snapshot
}

pub fn bindings() -> Bindings {
    loop {
        let s1 = ACTIVE_SEQ.load(Ordering::Acquire);
        if s1 & 1 != 0 {
            std::hint::spin_loop();
            continue;
        }
        let words = [
            ACTIVE_WORDS[0].load(Ordering::Relaxed),
            ACTIVE_WORDS[1].load(Ordering::Relaxed),
            ACTIVE_WORDS[2].load(Ordering::Relaxed),
        ];
        fence(Ordering::Acquire);
        let s2 = ACTIVE_SEQ.load(Ordering::Acquire);
        if s1 == s2 {
            return Bindings::unpack(words);
        }
    }
}

pub fn capture_target() -> HWND {
    HWND(CAPTURE.load(Ordering::Acquire) as *mut _)
}

pub fn set_capture_target(hwnd: HWND) {
    CAPTURE.store(hwnd.0 as isize, Ordering::Release);
}

pub fn physical_key(vk: u32, scan: u32, extended: bool) -> u32 {
    if matches!(vk, 0xe5 | 0x10..=0x12) {
        let code = (scan & 255) | if extended { 0xe000 } else { 0 };
        let mapped = unsafe { MapVirtualKeyW(code, MAPVK_VSC_TO_VK_EX) };
        if mapped != 0 {
            return mapped;
        }
    }
    vk
}

/// Thread-safe snapshot of currently registered hotkeys, consulted by `Input` before injecting keys.
#[derive(Default)]
pub struct RegisteredHotkeys {
    specs: Mutex<Vec<HotkeySpec>>,
}

impl RegisteredHotkeys {
    pub fn set(&self, list: Vec<HotkeySpec>) {
        *self.specs.lock().unwrap() = list;
    }

    pub fn clear(&self) {
        self.specs.lock().unwrap().clear();
    }

    pub fn matches_combo(
        &self,
        held: &[u16],
        mods: &[Modifier],
        vks: &[u16],
    ) -> Option<HotkeySpec> {
        let specs = self.specs.lock().unwrap();
        specs
            .iter()
            .copied()
            .find(|s| s.matches_combo_with_held(held, mods, vks))
    }
}

/// Invalid or duplicate local bindings are excluded from both snapshots.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct HotkeyFailure {
    pub action: HotkeyAction,
    pub slot: HotkeySlot,
    pub spec: String,
    pub reason: String,
}

pub struct HotkeyManager {
    pub shared: Arc<RegisteredHotkeys>,
}

impl HotkeyManager {
    pub fn register_all(&self, cfg: &HotkeyConfig) -> Vec<HotkeyFailure> {
        let mut active = Bindings::default();
        let mut failures = Vec::new();
        // A secondary binding must never displace a legacy primary.
        for slot in HotkeySlot::ALL {
            for action in HotkeyAction::ALL {
                let Some(parsed) = cfg.parsed_slot(action, slot) else {
                    continue;
                };
                let result = parsed
                    .map_err(|e| e.to_string())
                    .and_then(|spec| {
                        active
                            .bind_slot(action, slot, spec)
                            .map_err(|other| format!("already assigned to {}", other.key_name()))
                    });
                if let Err(reason) = result {
                    failures.push(HotkeyFailure {
                        action,
                        slot,
                        spec: cfg.get_slot(action, slot).into(),
                        reason,
                    });
                }
            }
        }
        let mut all_specs = Vec::new();
        for action in HotkeyAction::ALL {
            for spec in active.all_for(action).into_iter().flatten() {
                all_specs.push(spec);
            }
        }
        self.shared.set(all_specs);
        store_bindings(active);
        failures
    }

    pub fn current(&self, action: HotkeyAction) -> Option<HotkeySpec> {
        bindings().get(action)
    }

    pub fn unregister_all(&self) {
        store_bindings(Bindings::default());
        self.shared.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::MAPVK_VK_TO_VSC;

    #[test]
    fn primary_wins_over_a_secondary_prefix_in_both_snapshots() {
        let manager = HotkeyManager { shared: Arc::default() };
        let config = HotkeyConfig {
            listen_alt: "2x F8".into(), stop: "F8".into(), quick_alt: "3x Ctrl+F9".into(),
            ..HotkeyConfig::default()
        };
        let failures = manager.register_all(&config);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].slot, HotkeySlot::Secondary);
        assert_eq!(failures[0].action, HotkeyAction::Listen);
        assert_eq!(bindings().get_slot(HotkeyAction::Listen, HotkeySlot::Secondary), None);
        assert_eq!(manager.shared.matches_combo(&[], &[], &[0x77]).unwrap().taps, 1);
        assert_eq!(manager.shared.matches_combo(&[0xa2], &[], &[0x78]).unwrap().taps, 3);
        manager.unregister_all();
        assert!(manager.shared.matches_combo(&[], &[], &[0x77]).is_none());
    }

    #[test]
    fn ime_processkey_recovers_active_layout_and_extended_right_keys() {
        for vk in [0x41, 0xbc, 0xbf, 0xdc, 0xbe, 0xba, 0xdb, 0xdd, 0xc0] {
            let scan = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) };
            if scan != 0 {
                assert_eq!(physical_key(0xe5, scan, false), vk);
            }
        }
        assert_eq!(physical_key(0x11, 0x1d, true), 0xa3);
        assert_eq!(physical_key(0x12, 0x38, true), 0xa5);
    }
}
