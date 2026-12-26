//! The hook owns physical key edges. UI effects run after dispatch, using the original event time.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Pass,
    Consume,
    Record(HotkeySpec),
    Action(HotkeyAction, bool),
}

#[derive(Clone, Copy, Default)]
enum Owner {
    #[default]
    Free,
    Passed,
    Record,
    Bound(HotkeyAction),
}

// Five 12-bit VK/modifier pairs fit in one atomic snapshot. Zero means unavailable.
#[derive(Clone, Copy, Default)]
pub struct Bindings(pub u64);

impl Bindings {
    pub fn get(self, action: HotkeyAction) -> Option<HotkeySpec> {
        let bits = (self.0 >> (12 * action as usize)) as u32;
        let vk = bits & 255;
        (vk != 0).then_some(HotkeySpec {
            vk,
            mods: (bits >> 8) & KNOWN_MODS,
        })
    }

    pub fn bind(&mut self, action: HotkeyAction, spec: HotkeySpec) -> Result<(), HotkeyAction> {
        if let Some(other) = HotkeyAction::ALL
            .into_iter()
            .find(|&a| a != action && self.get(a) == Some(spec))
        {
            return Err(other);
        }
        let shift = 12 * action as usize;
        self.0 = (self.0 & !(0xfff << shift)) | (u64::from(spec.vk | (spec.mods << 8)) << shift);
        Ok(())
    }
}

/// Physical modifier virtual keys checked during lock-screen / UAC / elevation self-healing.
pub const PHYSICAL_MODIFIER_VKS: [u32; 8] = [
    0xA2, // VK_LCONTROL
    0xA3, // VK_RCONTROL
    0xA4, // VK_LMENU
    0xA5, // VK_RMENU
    0xA0, // VK_LSHIFT
    0xA1, // VK_RSHIFT
    0x5B, // VK_LWIN
    0x5C, // VK_RWIN
];

/// Returns `true` when consuming `action` on key-down should inject a harmless unassigned key
/// (`VK = 0xFF` marked with `MARK`) so releasing `Win` or `Alt` never pops the Start menu or
/// activates the foreground app's menu bar.
pub fn needs_menu_suppress(action: HotkeyAction, pressed: bool, bindings: Bindings) -> bool {
    pressed
        && bindings
            .get(action)
            .is_some_and(|spec| (spec.mods & (MOD_WIN | MOD_ALT)) != 0 || spec.vk == VK_RMENU)
}

pub struct KeyEdges {
    owner: [Owner; 256],
    solo: Option<u32>,
}

impl KeyEdges {
    pub const fn new() -> Self {
        Self {
            owner: [Owner::Free; 256],
            solo: None,
        }
    }

    /// Reconciles all non-free key slots (including all physical modifiers and any bound keys
    /// whose `WM_KEYUP` was lost across lock screen, UAC, or elevated windows) against live
    /// physical key state. Returns any bound actions whose stale slots were healed.
    pub fn reconcile_physical(
        &mut self,
        ignore_vk: u32,
        is_physically_down: impl Fn(u32) -> bool,
    ) -> Vec<HotkeyAction> {
        let mut healed = Vec::new();
        for vk in 1..256usize {
            if vk as u32 == ignore_vk || matches!(self.owner[vk], Owner::Free) {
                continue;
            }
            if !is_physically_down(vk as u32) {
                let prev = std::mem::replace(&mut self.owner[vk], Owner::Free);
                if self.solo == Some(vk as u32) {
                    self.solo = None;
                }
                if let Owner::Bound(action) = prev {
                    healed.push(action);
                }
            }
        }
        healed
    }

    pub fn modifiers(&self) -> u32 {
        let held = |v: usize| !matches!(self.owner[v], Owner::Free);
        let mut m = 0;
        if held(0x11) || held(0xa2) || held(0xa3) {
            m |= MOD_CONTROL;
        }
        if held(0x12) || held(0xa4) || held(0xa5) {
            m |= MOD_ALT;
        }
        if held(0x10) || held(0xa0) || held(0xa1) {
            m |= MOD_SHIFT;
        }
        if held(0x5b) || held(0x5c) {
            m |= MOD_WIN;
        }
        m
    }

    pub fn route(&mut self, vk: u32, down: bool, recording: bool, bindings: Bindings) -> Route {
        if vk == 0 || vk > 255 {
            return Route::Pass;
        }
        let idx = vk as usize;
        let owner = self.owner[idx];
        if !down {
            self.owner[idx] = Owner::Free;
            let solo = self.solo == Some(vk);
            if solo {
                self.solo = None;
            }
            // Release the same action even after a rebind or releasing modifiers first.
            return match owner {
                Owner::Bound(action) => Route::Action(action, false),
                Owner::Record if recording && solo => Route::Record(HotkeySpec { mods: 0, vk }),
                Owner::Record => Route::Consume,
                _ => Route::Pass,
            };
        }
        match owner {
            Owner::Free => {}
            Owner::Passed => return Route::Pass,
            _ => return Route::Consume,
        }
        self.solo = None;
        let mods = self.modifiers();
        if recording {
            self.owner[idx] = Owner::Record;
            if mods == 0 && matches!(vk, VK_RCONTROL | VK_RMENU) {
                self.solo = Some(vk);
            }
            // A right modifier is a candidate on release. A following key wins as a chord.
            return Route::Record(HotkeySpec {
                mods: self.modifiers(),
                vk,
            });
        }
        let spec = HotkeySpec { mods, vk };
        if let Some(action) = HotkeyAction::ALL
            .into_iter()
            .find(|&a| bindings.get(a) == Some(spec))
        {
            self.owner[idx] = Owner::Bound(action);
            Route::Action(action, true)
        } else {
            self.owner[idx] = Owner::Passed;
            Route::Pass
        }
    }
}

#[derive(Default)]
pub struct TalkPress {
    start: Option<(u32, bool)>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TalkEffect {
    None,
    Start,
    Stop,
    ConfirmAlways,
    DisableAlways,
}

impl TalkPress {
    pub fn cancel(&mut self) {
        self.start = None;
    }

    pub fn edge(&mut self, down: bool, time: u32, always: bool, listening: bool) -> TalkEffect {
        use TalkEffect::*;
        if down {
            if self.start.is_some() {
                return TalkEffect::None;
            }
            if !always && listening {
                return Stop;
            }
            self.start = Some((time, always));
            return if always { ConfirmAlways } else { Start };
        }
        let Some((started, was_always)) = self.start.take() else {
            return TalkEffect::None;
        };
        let held = time.wrapping_sub(started) >= 280;
        match (was_always, always, held) {
            (true, true, false) => DisableAlways,
            (false, false, true) if listening => Stop,
            _ => TalkEffect::None,
        }
    }
}
