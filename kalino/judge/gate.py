"""The executor gate: the last check before an action touches the screen.

It sits on the Mac side, next to the executor, so stopping never waits on the
core. Esc and the pause button flip it locally, and nothing the core sent
before it saw that control can lift it again: Esc holds every action back
until the core answers, and by then whatever the stopped request had sent is
out of date. A dropped bridge revokes it; on
reconnect the Mac mints a new lease, which voids everything sent under the old
one. The Swift client implements these same rules.
"""
from __future__ import annotations

from dataclasses import dataclass

from ..base.protocol import Action, Gate, window_bound


@dataclass
class GateState:
    session: str = ""
    lease: int = 0
    version: int = -1
    controls: int = 0          # local controls so far (Esc, pause, resume)
    paused: bool = False
    cancelled: bool = False
    revoked: bool = False      # the link to the core dropped; a new lease clears it

    def update(self, g: Gate) -> bool:
        """Apply a gate message from the core; returns whether it took effect."""
        if g.lease != self.lease or g.controls < self.controls:
            return False
        if g.session == self.session and g.version < self.version:
            return False
        self.session, self.version = g.session, g.version
        self.paused, self.cancelled = g.paused, g.cancelled
        return True

    def control(self, kind: str) -> int:
        """A local control, applied here at once and then reported to the core."""
        self.controls += 1
        if kind == "cancel":
            self.cancelled = True
        elif kind in ("pause", "stop", "halt"):
            self.paused = True
        return self.controls

    def revoke(self) -> None:
        self.revoked = True

    def reconnect(self) -> int:
        self.lease += 1
        self.revoked = False
        return self.lease


# Why the gate refuses an action, in the order it checks.
REASONS = ("revoked", "old_lease", "cancelled", "paused", "wrong_session", "stale_version", "expired",
           "window_changed")


def admit(state: GateState, action: Action, now: float, focused_window: str, started: bool = False) -> str:
    """"" if the action may start now, otherwise why it may not. `started`: a later step of a batch whose first has
    run: the batch's own steps move the focus (Spotlight after cmd+space) and take their time, so the gate's own state
    holds it back (a stop, a pause, new words; the user's hand pauses the gate), and a click another window in front:
    its point is from the picture the batch was planned on, and would land in what came up."""
    if state.revoked:
        return "revoked"
    if action.lease != state.lease:
        return "old_lease"
    if state.cancelled:
        return "cancelled"
    if state.paused:
        return "paused"
    if action.session != state.session:
        return "wrong_session"
    if action.version != state.version:
        return "stale_version"
    if not started and now > action.expires_at:
        return "expired"
    if (action.kind == "click" if started else window_bound(action.kind, action.args)) \
            and action.window != focused_window:
        return "window_changed"
    return ""
