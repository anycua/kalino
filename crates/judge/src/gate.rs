//! The executor gate: the last check before an action touches the screen.
//!
//! It sits on the desktop's side, next to the executor, so stopping never waits on the core. Esc and the pause button
//! flip it locally, and nothing the core sent before it saw that control can lift it again: Esc holds every action
//! back until the core answers, and by then whatever the stopped request had sent is out of date. A dropped bridge
//! revokes it; on reconnect the desktop mints a new lease, which voids everything sent under the old one. The Swift
//! client implements these same rules.

use kalino_base::protocol::{window_at, window_bound, Action, Gate, Window};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateState {
    pub session: String,
    pub lease: i64,
    pub version: i64,
    /// local controls so far (Esc, pause, resume)
    pub controls: i64,
    pub paused: bool,
    pub cancelled: bool,
    /// the link to the core dropped; a new lease clears it
    pub revoked: bool,
}

impl Default for GateState {
    fn default() -> GateState {
        GateState { session: String::new(), lease: 0, version: -1, controls: 0, paused: false, cancelled: false,
                    revoked: false }
    }
}

impl GateState {
    /// Apply a gate message from the core; whether it took effect.
    pub fn update(&mut self, g: &Gate) -> bool {
        if g.lease != self.lease || g.controls < self.controls {
            return false;
        }
        if g.session == self.session && g.version < self.version {
            return false;
        }
        (self.session, self.version) = (g.session.clone(), g.version);
        (self.paused, self.cancelled) = (g.paused, g.cancelled);
        true
    }

    /// A local control, applied here at once and then reported to the core.
    pub fn control(&mut self, kind: &str) -> i64 {
        self.controls += 1;
        match kind {
            "cancel" => self.cancelled = true,
            "pause" | "stop" | "halt" => self.paused = true,
            _ => {}
        }
        self.controls
    }

    pub fn revoke(&mut self) {
        self.revoked = true;
    }

    pub fn reconnect(&mut self) -> i64 {
        self.lease += 1;
        self.revoked = false;
        self.lease
    }
}

/// Why the gate refuses an action, in the order it checks.
pub const REASONS: &[&str] = &["revoked", "old_lease", "cancelled", "paused", "wrong_session", "stale_version",
    "expired", "window_changed"];

/// "" if the action may start now, otherwise why it may not. `started`: a later step of a batch whose first has run:
/// the batch's own steps move the focus (Spotlight after cmd+space) and take their time, so the gate's own state holds
/// it back (a stop, a pause, new words; the user's hand pauses the gate), and a click another window in front: its
/// point is from the picture the batch was planned on, and would land in what came up. A window that picture showed
/// (`shown`, its windows front to back) did not come up: a click goes where the one in front is one of them and it
/// lands in the window the picture showed at its point (lands_as_shown), as after a click of the batch into another
/// window, which brings it forward (a calculator beside the page it fills in, 12-24).
pub fn admit(state: &GateState, action: &Action, now: f64, focused_window: &str, started: bool, shown: &[Window])
             -> &'static str {
    if state.revoked {
        return "revoked";
    }
    if action.lease != state.lease {
        return "old_lease";
    }
    if state.cancelled {
        return "cancelled";
    }
    if state.paused {
        return "paused";
    }
    if action.session != state.session {
        return "wrong_session";
    }
    if action.version != state.version {
        return "stale_version";
    }
    if !started && now > action.expires_at.f() {
        return "expired";
    }
    let aimed = if started { action.kind == "click" } else { window_bound(&action.kind, &action.args) };
    if aimed && action.window != focused_window && !(started && lands_as_shown(action, focused_window, shown)) {
        return "window_changed";
    }
    ""
}

/// Whether a click lands in the window that `shown` (a picture's windows, front to back) showed at its point, the window
/// `focused` in front: it is one of them, and holds the point only where it was the one the picture showed there (the
/// others keep their order behind it). A click that gives no point does not.
pub fn lands_as_shown(action: &Action, focused: &str, shown: &[Window]) -> bool {
    let at = |k: &str| action.args.get(k).and_then(Value::as_f64);
    let (Some(x), Some(y)) = (at("x"), at("y")) else { return false };
    let Some(front) = shown.iter().find(|w| !focused.is_empty() && w.id == focused) else { return false };
    !front.frame.contains(x, y) || window_at(shown, x, y).is_some_and(|w| w.id == front.id)
}
