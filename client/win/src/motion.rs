//! Pure-logic mouse guard policies, fixed-anchor Euclidean deadzone, and agent-action self-trigger suppression.

/// Logical pixels (DIP) deadzone in `Relaxed` mode.
pub const RELAXED_DEADZONE: f64 = 10.0;
/// Logical pixels (DIP) deadzone in `Strict` mode (legacy 3 DIP behavior).
pub const STRICT_DEADZONE: f64 = 3.0;
/// Minimum seconds between reported pointer moves.
pub const MOVE_THROTTLE: f64 = 0.03;
/// Brief window after an agent input finishes where stray unmarked `WM_MOUSEMOVE` jitters are ignored.
pub const SELF_ACTION_GRACE: f64 = 0.15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseGuard {
    /// New default: 10 DIP fixed-anchor Euclidean deadzone; small bumps do not reset waiting.
    Relaxed,
    /// Ignore all `WM_MOUSEMOVE`; only clicks, wheels, or keys pause/take over.
    ClickOnly,
    /// Legacy 3 DIP deadzone behavior.
    Strict,
}

impl Default for MouseGuard {
    fn default() -> Self {
        MouseGuard::Relaxed
    }
}

impl MouseGuard {
    pub fn as_str(self) -> &'static str {
        match self {
            MouseGuard::Relaxed => "relaxed",
            MouseGuard::ClickOnly => "click_only",
            MouseGuard::Strict => "strict",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "relaxed" => Some(MouseGuard::Relaxed),
            "click_only" => Some(MouseGuard::ClickOnly),
            "strict" => Some(MouseGuard::Strict),
            _ => None,
        }
    }

    pub fn from_str_or_default(s: &str) -> Self {
        Self::parse(s).unwrap_or_default()
    }

    pub fn deadzone_dip(self) -> Option<f64> {
        match self {
            MouseGuard::Relaxed => Some(RELAXED_DEADZONE),
            MouseGuard::Strict => Some(STRICT_DEADZONE),
            MouseGuard::ClickOnly => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionOutcome {
    /// Ignored (within deadzone, throttled, in self-action grace window, or ClickOnly move).
    Ignore,
    /// Intentional pointer move beyond deadzone (`agent.hand.moved(false)` -> WaitForRest).
    PointerMove,
    /// User click or wheel (`agent.hand.moved(true)` + generation takeover).
    Takeover,
}

/// Stateful fixed-anchor motion filter shared between the mouse hook and `Input`.
#[derive(Clone, Debug)]
pub struct MotionGuard {
    mode: MouseGuard,
    anchor: Option<(f64, f64)>,
    last_move: f64,
    active_actions: usize,
    suppress_until: f64,
}

impl MotionGuard {
    pub fn new(mode: MouseGuard) -> Self {
        Self {
            mode,
            anchor: None,
            last_move: f64::NEG_INFINITY,
            active_actions: 0,
            suppress_until: f64::NEG_INFINITY,
        }
    }

    pub fn mode(&self) -> MouseGuard {
        self.mode
    }

    pub fn set_mode(&mut self, mode: MouseGuard) {
        self.mode = mode;
    }

    pub fn anchor(&self) -> Option<(f64, f64)> {
        self.anchor
    }

    /// Explicitly sets the reference anchor (e.g. where the agent placed the pointer).
    pub fn set_anchor(&mut self, pos: (f64, f64)) {
        self.anchor = Some(pos);
    }

    /// Marks the start of an agent input action to suppress stray unmarked `WM_MOUSEMOVE` events.
    pub fn begin_action(&mut self, now: f64) {
        self.active_actions += 1;
        self.suppress_until = self.suppress_until.max(now + SELF_ACTION_GRACE);
    }

    /// Marks the end of an agent input action, optionally anchoring the pointer at `pos`.
    pub fn end_action(&mut self, pos: Option<(f64, f64)>, now: f64) {
        self.active_actions = self.active_actions.saturating_sub(1);
        if let Some(p) = pos {
            self.anchor = Some(p);
        }
        self.suppress_until = self.suppress_until.max(now + SELF_ACTION_GRACE);
    }

    pub fn in_grace(&self, now: f64) -> bool {
        self.active_actions > 0 || now < self.suppress_until
    }

    /// Evaluates a `WM_MOUSEMOVE` at logical coordinates `pos` and monotonic timestamp `now`.
    pub fn on_move(&mut self, pos: (f64, f64), now: f64) -> MotionOutcome {
        let Some(deadzone) = self.mode.deadzone_dip() else {
            if self.anchor.is_none() {
                self.anchor = Some(pos);
            }
            return MotionOutcome::Ignore;
        };
        if self.in_grace(now) {
            return MotionOutcome::Ignore;
        }
        let Some(anchor) = self.anchor else {
            // Establish the initial reference point without firing a false positive.
            self.anchor = Some(pos);
            return MotionOutcome::Ignore;
        };
        let dist = (pos.0 - anchor.0).hypot(pos.1 - anchor.1);
        if dist <= deadzone {
            // Keep the anchor fixed so repeated small bumps never drift it or reset waits.
            return MotionOutcome::Ignore;
        }
        if now - self.last_move < MOVE_THROTTLE {
            // Throttled: do not move the anchor yet so displacement is not lost.
            return MotionOutcome::Ignore;
        }
        self.anchor = Some(pos);
        self.last_move = now;
        MotionOutcome::PointerMove
    }

    /// Evaluates a user mouse button press or wheel event. Never suppressed by `ClickOnly` or grace windows.
    pub fn on_press(&mut self, pos: Option<(f64, f64)>, now: f64) -> MotionOutcome {
        if let Some(p) = pos {
            self.anchor = Some(p);
        }
        self.last_move = now;
        MotionOutcome::Takeover
    }
}
