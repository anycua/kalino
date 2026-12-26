//! Publish all bindings together. The keyboard hook never takes the input driver's mutex.

use crate::hotkey::{Bindings, HotkeyAction, HotkeyConfig, HotkeySpec};
use crate::keys::Modifier;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VSC_TO_VK_EX};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

pub const WM_RECORDED: u32 = WM_APP + 32;
static CAPTURE: AtomicIsize = AtomicIsize::new(0);
static ACTIVE: AtomicU64 = AtomicU64::new(0);

pub fn bindings() -> Bindings {
    Bindings(ACTIVE.load(Ordering::Acquire))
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
pub struct HotkeyFailure {
    pub action: HotkeyAction,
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
        for action in HotkeyAction::ALL {
            let result = cfg
                .parsed(action)
                .map_err(|e| e.to_string())
                .and_then(|spec| {
                    active
                        .bind(action, spec)
                        .map_err(|other| format!("already assigned to {}", other.key_name()))
                });
            if let Err(reason) = result {
                failures.push(HotkeyFailure {
                    action,
                    spec: cfg.get(action).into(),
                    reason,
                });
            }
        }
        self.shared.set(
            HotkeyAction::ALL
                .into_iter()
                .filter_map(|a| active.get(a))
                .collect(),
        );
        ACTIVE.store(active.0, Ordering::Release);
        failures
    }

    pub fn current(&self, action: HotkeyAction) -> Option<HotkeySpec> {
        bindings().get(action)
    }

    pub fn unregister_all(&self) {
        ACTIVE.store(0, Ordering::Release);
        self.shared.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::MAPVK_VK_TO_VSC;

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
