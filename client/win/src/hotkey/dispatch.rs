//! The hook owns physical key edges and multi-tap streaks. UI effects run after dispatch using the original event time.
use super::*;

/// Maximum interval (ms) between consecutive taps of the same key to count as a multi-tap (`2x` / `3x`).
pub const MULTI_TAP_WINDOW_MS: u32 = 380;
/// Maximum single-tap hold duration (ms) for intermediate taps (longer holds are treated as chords/holds, not taps).
pub const MULTI_TAP_MAX_HOLD_MS: u32 = 450;
pub const TALK_HOLD_MS: u32 = 280;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Pass,
    Consume,
    Record(HotkeySpec),
    Action(HotkeyAction, bool),
    // A multi-tap modifier must remain available to the foreground app for chords.
    ModifierTap(HotkeyAction, u32),
    ModifierReleased(HotkeyAction),
}

#[derive(Clone, Copy, Default)]
enum Owner {
    #[default]
    Free,
    Passed,
    Record,
    Bound(HotkeyAction),
    Forwarded(HotkeyAction),
    Consumed,
}

/// Ten 16-bit slots (5 actions × 2 slots: Primary + Secondary). Zero means unbound.
/// Bit layout per slot: `vk[0..8] | mods[8..12] | taps[12..14]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bindings {
    slots: [u16; 10],
}

impl Bindings {
    #[inline]
    fn slot_index(action: HotkeyAction, slot: HotkeySlot) -> usize {
        (action as usize) * 2 + (slot as usize)
    }

    #[inline]
    fn encode(spec: HotkeySpec) -> u16 {
        let vk = (spec.vk & 0xff) as u16;
        let mods = ((spec.mods & KNOWN_MODS) as u16) << 8;
        let taps = ((spec.taps.clamp(1, MAX_HOTKEY_TAPS) as u16) & 0x3) << 12;
        vk | mods | taps
    }

    #[inline]
    fn decode(bits: u16) -> Option<HotkeySpec> {
        let vk = (bits & 0xff) as u32;
        if vk == 0 {
            return None;
        }
        let mods = ((bits >> 8) as u32) & KNOWN_MODS;
        let raw_taps = ((bits >> 12) & 0x3) as u8;
        let taps = if raw_taps == 0 { 1 } else { raw_taps };
        Some(HotkeySpec { mods, vk, taps })
    }

    pub fn pack(self) -> [u64; 3] {
        let mut words = [0u64; 3];
        for (i, &slot) in self.slots.iter().enumerate() {
            words[i / 4] |= (slot as u64) << ((i % 4) * 16);
        }
        words
    }

    pub fn unpack(words: [u64; 3]) -> Self {
        let mut slots = [0u16; 10];
        for (i, slot) in slots.iter_mut().enumerate() {
            *slot = ((words[i / 4] >> ((i % 4) * 16)) & 0xffff) as u16;
        }
        Self { slots }
    }

    pub fn get(self, action: HotkeyAction) -> Option<HotkeySpec> {
        self.get_slot(action, HotkeySlot::Primary)
    }

    pub fn get_slot(self, action: HotkeyAction, slot: HotkeySlot) -> Option<HotkeySpec> {
        Self::decode(self.slots[Self::slot_index(action, slot)])
    }

    pub fn all_for(self, action: HotkeyAction) -> [Option<HotkeySpec>; 2] {
        [
            self.get_slot(action, HotkeySlot::Primary),
            self.get_slot(action, HotkeySlot::Secondary),
        ]
    }

    pub fn bind(&mut self, action: HotkeyAction, spec: HotkeySpec) -> Result<(), HotkeyAction> {
        self.bind_slot(action, HotkeySlot::Primary, spec)
    }

    pub fn bind_slot(
        &mut self,
        action: HotkeyAction,
        slot: HotkeySlot,
        spec: HotkeySpec,
    ) -> Result<(), HotkeyAction> {
        for other_action in HotkeyAction::ALL {
            for other_slot in HotkeySlot::ALL {
                if other_action == action && other_slot == slot {
                    continue;
                }
                if self.get_slot(other_action, other_slot).is_some_and(|s| s.conflicts_with(spec)) {
                    return Err(other_action);
                }
            }
        }
        self.slots[Self::slot_index(action, slot)] = Self::encode(spec);
        Ok(())
    }

    pub fn find_action(self, spec: HotkeySpec) -> Option<HotkeyAction> {
        for action in HotkeyAction::ALL {
            for slot in HotkeySlot::ALL {
                if self.get_slot(action, slot) == Some(spec) {
                    return Some(action);
                }
            }
        }
        None
    }

    pub fn has_multitap_for(self, mods: u32, vk: u32) -> bool {
        for action in HotkeyAction::ALL {
            for slot in HotkeySlot::ALL {
                if let Some(s) = self.get_slot(action, slot) {
                    if s.taps >= 2 && s.mods == mods && s.vk == vk {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// Physical modifier virtual keys checked during lock-screen / UAC / elevation self-healing.
pub const PHYSICAL_MODIFIER_VKS: [u32; 8] = [
    VK_LCONTROL,
    VK_RCONTROL,
    VK_LMENU,
    VK_RMENU,
    VK_LSHIFT,
    VK_RSHIFT,
    VK_LWIN,
    VK_RWIN,
];

/// Whether any slot can need suppression. The hook checks the actual key via
/// `suppress_for_key` to avoid injecting a dummy event for the other slot.
pub fn needs_menu_suppress(action: HotkeyAction, pressed: bool, bindings: Bindings) -> bool {
    pressed
        && bindings.all_for(action).into_iter().flatten().any(|s| suppress_for_key(s.vk, s.mods))
}

pub fn suppress_for_key(vk: u32, mods: u32) -> bool {
    mods & (MOD_WIN | MOD_ALT) != 0 || matches!(vk, VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN)
}

#[derive(Clone, Copy)]
struct TapCandidate {
    mods: u32,
    vk: u32,
    down_time: u32,
    count: u8,
}

#[derive(Clone, Copy)]
struct TapStreak {
    mods: u32,
    vk: u32,
    last_up_time: u32,
    count: u8,
}

pub struct KeyEdges {
    owner: [Owner; 256],
    solo: Option<u32>,
    tap_candidate: Option<TapCandidate>,
    tap_streak: Option<TapStreak>,
    pending: Option<(u32, HotkeyAction, u32)>,
    recording: bool,
    bindings: Bindings,
}

impl KeyEdges {
    pub const fn new() -> Self {
        Self {
            owner: [Owner::Free; 256],
            solo: None,
            tap_candidate: None,
            tap_streak: None,
            pending: None,
            recording: false,
            bindings: Bindings { slots: [0; 10] },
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
                if self.tap_candidate.is_some_and(|c| c.vk == vk as u32) {
                    self.tap_candidate = None;
                }
                self.tap_streak = None;
                self.pending = None;
                if let Owner::Bound(action) | Owner::Forwarded(action) = prev {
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

    /// Backward-compatible wrapper for callers/tests without explicit millisecond timestamps.
    pub fn route(&mut self, vk: u32, down: bool, recording: bool, bindings: Bindings) -> Route {
        self.route_at(vk, down, 0, recording, bindings)
    }

    pub fn pending_listen(&self) -> Option<(u32, u32)> {
        self.pending.and_then(|(vk, action, time)| {
            (action == HotkeyAction::Listen).then_some((vk, time))
        })
    }

    pub fn begin_hold(&mut self, physically_down: bool) -> Option<u32> {
        let (vk, time) = self.pending_listen()?;
        self.pending = None;
        if !physically_down {
            self.owner[vk as usize] = Owner::Free;
            return None;
        }
        self.owner[vk as usize] = Owner::Forwarded(HotkeyAction::Listen);
        Some(time)
    }

    pub fn route_at(
        &mut self,
        vk: u32,
        down: bool,
        time_ms: u32,
        recording: bool,
        bindings: Bindings,
    ) -> Route {
        if vk == 0 || vk > 255 {
            return Route::Pass;
        }
        if self.recording != recording || self.bindings != bindings {
            self.recording = recording;
            self.bindings = bindings;
            self.solo = None;
            self.tap_candidate = None;
            self.tap_streak = None;
            self.pending = None;
        }
        let idx = vk as usize;
        let owner = self.owner[idx];
        if !down {
            self.owner[idx] = Owner::Free;
            let solo = self.solo == Some(vk);
            if solo {
                self.solo = None;
            }
            if let Some((_, action, start)) = self.pending.filter(|p| p.0 == vk) {
                self.pending = None;
                return Route::ModifierTap(action, start);
            }
            let mut taps = 1;
            if let Some(cand) = self.tap_candidate.filter(|c| c.vk == vk) {
                self.tap_candidate = None;
                taps = cand.count;
                if time_ms.wrapping_sub(cand.down_time) <= MULTI_TAP_MAX_HOLD_MS
                    && taps < MAX_HOTKEY_TAPS
                {
                    self.tap_streak = Some(TapStreak {
                        mods: cand.mods, vk, last_up_time: time_ms, count: taps,
                    });
                }
            }
            return match owner {
                Owner::Bound(action) => Route::Action(action, false),
                Owner::Forwarded(action) => Route::ModifierReleased(action),
                Owner::Record if recording && solo => Route::Record(HotkeySpec { mods: 0, vk, taps }),
                Owner::Record | Owner::Consumed => Route::Consume,
                _ => Route::Pass,
            };
        }
        match owner {
            Owner::Free => {}
            Owner::Passed | Owner::Forwarded(_) => return Route::Pass,
            _ => return Route::Consume,
        }
        self.solo = None;
        self.pending = None;
        self.tap_candidate = None;
        let mods = self.modifiers();
        // Test the gap on DOWN only. Do not charge the next hold against the gap.
        // Re-pressing a chord's own modifiers between taps is allowed.
        let mut count = 1;
        if let Some(prev) = self.tap_streak.take() {
            if time_ms.wrapping_sub(prev.last_up_time) <= MULTI_TAP_WINDOW_MS {
                if prev.mods == mods && prev.vk == vk {
                    count = prev.count + 1;
                } else if modifier_flag_of_vk(vk) & prev.mods != 0 && mods & !prev.mods == 0 {
                    self.tap_streak = Some(prev);
                }
            }
        }
        let candidate = TapCandidate { mods, vk, down_time: time_ms, count };
        if recording {
            self.owner[idx] = Owner::Record;
            if !is_modifier_vk(vk) || (mods == 0 && is_physical_modifier_vk(vk)) {
                self.solo = is_physical_modifier_vk(vk).then_some(vk);
                self.tap_candidate = Some(candidate);
            }
            return Route::Record(HotkeySpec { mods: self.modifiers(), vk, taps: count });
        }
        if let Some(action) = bindings.find_action(HotkeySpec { mods, vk, taps: count }) {
            self.tap_streak = None;
            // The secondary key must not end a press owned by the primary.
            if self.owner.iter().any(|o| matches!(o, Owner::Bound(a) | Owner::Forwarded(a) if *a == action)) {
                if is_physical_modifier_vk(vk) {
                    self.owner[idx] = Owner::Passed;
                    return Route::Pass;
                }
                self.owner[idx] = Owner::Consumed;
                return Route::Consume;
            }
            if count > 1 && is_physical_modifier_vk(vk) {
                // Do not steal Ctrl+C after a recent Ctrl tap. Commit on a clean
                // release, or on the hold timer for push-to-talk.
                self.pending = Some((vk, action, time_ms));
                self.owner[idx] = Owner::Passed;
                return Route::Pass;
            }
            self.owner[idx] = Owner::Bound(action);
            return Route::Action(action, true);
        }
        if bindings.has_multitap_for(mods, vk) {
            self.tap_candidate = Some(candidate);
        }
        self.owner[idx] = Owner::Passed;
        Route::Pass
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
    pub fn lost_release(&mut self) -> bool {
        self.start.take().is_some_and(|(_, always)| !always)
    }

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
        let held = time.wrapping_sub(started) >= TALK_HOLD_MS;
        match (was_always, always, held) {
            (true, true, false) => DisableAlways,
            (false, false, true) if listening => Stop,
            _ => TalkEffect::None,
        }
    }
}
