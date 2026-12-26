//! Win32 `RegisterHotKey` manager: registers global shortcuts with `MOD_NOREPEAT` on the hidden tray
//! window, swaps bindings atomically via a temporary new ID before unregistering the old one, and
//! exposes a lock-light snapshot for `input.rs` to avoid self-triggering.

use crate::hotkey::{HotkeyAction, HotkeyConfig, HotkeySpec, MOD_NOREPEAT};
use crate::keys::Modifier;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS};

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

    pub fn matches_combo(&self, mods: &[Modifier], vks: &[u16]) -> Option<HotkeySpec> {
        let specs = self.specs.lock().unwrap();
        specs.iter().copied().find(|s| s.matches_combo(mods, vks))
    }

    pub fn matches_vk_with_held(&self, held_vks: &[u16], vk: u16) -> Option<HotkeySpec> {
        let specs = self.specs.lock().unwrap();
        specs.iter().copied().find(|s| s.matches_vk_with_held(held_vks, vk))
    }
}

/// Failure details when a hotkey could not be registered (e.g., already owned by another application).
#[derive(Clone, Debug)]
pub struct HotkeyFailure {
    pub action: HotkeyAction,
    pub spec: String,
    pub reason: String,
}

/// Owns the Win32 hotkey registrations bound to the hidden tray window on the UI thread.
pub struct HotkeyManager {
    hwnd: HWND,
    next_id: i32,
    slots: HashMap<HotkeyAction, (i32, HotkeySpec)>,
    by_id: HashMap<i32, HotkeyAction>,
    shared: Arc<RegisteredHotkeys>,
}

impl HotkeyManager {
    pub fn new(hwnd: HWND, shared: Arc<RegisteredHotkeys>) -> Self {
        Self {
            hwnd,
            next_id: 1,
            slots: HashMap::new(),
            by_id: HashMap::new(),
            shared,
        }
    }

    fn alloc_id(&mut self) -> i32 {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).unwrap_or(1);
        id
    }

    fn sync_shared(&self) {
        let specs = self.slots.values().map(|(_, s)| *s).collect();
        self.shared.set(specs);
    }

    /// Registers all configured hotkeys. Failures degrade gracefully without crashing or enabling LL hooks.
    pub fn register_all(&mut self, cfg: &HotkeyConfig) -> Vec<HotkeyFailure> {
        let mut failures = Vec::new();
        for action in HotkeyAction::ALL {
            let raw = cfg.get(action).to_string();
            let spec = match HotkeySpec::parse(&raw) {
                Ok(s) => s,
                Err(e) => {
                    failures.push(HotkeyFailure {
                        action,
                        spec: raw,
                        reason: e.to_string(),
                    });
                    continue;
                }
            };
            if let Err(reason) = self.rebind(action, spec) {
                failures.push(HotkeyFailure {
                    action,
                    spec: spec.format(),
                    reason,
                });
            }
        }
        failures
    }

    /// Rebinds `action` to `spec` by registering with a fresh temporary ID first, then unregistering
    /// the old ID only after the new registration succeeds.
    pub fn rebind(&mut self, action: HotkeyAction, spec: HotkeySpec) -> Result<(), String> {
        if let Some(&(_, existing)) = self.slots.get(&action) {
            if existing == spec {
                return Ok(());
            }
        }
        if let Some((&other, _)) = self.slots.iter().find(|(&a, &(_, s))| a != action && s == spec) {
            return Err(format!("already assigned to {}", other.key_name()));
        }

        let temp_id = self.alloc_id();
        let mods = HOT_KEY_MODIFIERS(spec.mods | MOD_NOREPEAT);
        let registered = unsafe { RegisterHotKey(Some(self.hwnd), temp_id, mods, spec.vk) };
        if let Err(e) = registered {
            return Err(format!("in use by another app or blocked ({e})"));
        }

        if let Some((old_id, _)) = self.slots.remove(&action) {
            self.by_id.remove(&old_id);
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), old_id);
            }
        }
        self.slots.insert(action, (temp_id, spec));
        self.by_id.insert(temp_id, action);
        self.sync_shared();
        Ok(())
    }

    pub fn action_of(&self, id: i32) -> Option<HotkeyAction> {
        self.by_id.get(&id).copied()
    }

    pub fn current(&self, action: HotkeyAction) -> Option<HotkeySpec> {
        self.slots.get(&action).map(|&(_, s)| s)
    }

    pub fn unregister_all(&mut self) {
        let ids: Vec<i32> = self.by_id.keys().copied().collect();
        self.slots.clear();
        self.by_id.clear();
        self.shared.clear();
        for id in ids {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
            }
        }
    }
}
