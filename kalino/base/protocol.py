"""Kalino action protocol.

Every message that crosses a boundary is defined here, once: EVENTS go into
the core and EFFECTS come out of it (the wire section lists both). `to_wire`
and `from_wire` give their JSON form; the agents mirror the shapes they
exchange with the core (actions and observations).

Conventions: times are session-clock seconds. Geometry is in global screen
points with a top-left origin, as the Accessibility API reports it. Element
refs are opaque and valid only inside the observation that produced them.
"""
from __future__ import annotations

import dataclasses
import functools
import types
import typing
from dataclasses import dataclass, field
from typing import Any, Callable

from . import keys

PROTOCOL_VERSION = "0.1"


# ------------------------------------------------------------------ geometry

@dataclass(frozen=True)
class Rect:
    x: float
    y: float
    w: float
    h: float

    def center(self) -> tuple[float, float]:
        return (self.x + self.w / 2, self.y + self.h / 2)

    def contains(self, px: float, py: float) -> bool:
        return self.x <= px < self.x + self.w and self.y <= py < self.y + self.h

    def distance(self, px: float, py: float) -> float:
        """How far a point lies from the rectangle: 0 inside it."""
        dx = max(self.x - px, 0.0, px - (self.x + self.w))
        dy = max(self.y - py, 0.0, py - (self.y + self.h))
        return (dx * dx + dy * dy) ** 0.5

    def overlaps(self, o: "Rect") -> bool:
        return self.x < o.x + o.w and o.x < self.x + self.w and self.y < o.y + o.h and o.y < self.y + self.h


# --------------------------------------------------------------- observation

# What an element's `info` may carry besides its accessibility attributes:
#   path      the file or folder a Finder row or sidebar item stands for
#   modified  that file's modification time, ISO 8601 with a UTC offset
#   kind      the text of Finder's kind column, such as "PDF Document"
#   sort      a column header's sort order (AXSortDirection)
INFO_KEYS = ("path", "modified", "kind", "sort")
SORT_ORDERS = ("asc", "desc")


@dataclass(frozen=True)
class Element:
    """One node of the focused window's pruned accessibility tree."""
    ref: str
    role: str                        # AXButton, AXRow, AXTextField, ...
    label: str = ""                  # AXTitle or AXDescription
    value: str = ""                  # AXValue, e.g. the date column of a row
    frame: Rect | None = None
    actions: tuple[str, ...] = ()    # AX actions the element supports
    selected: bool = False
    info: dict[str, Any] = field(default_factory=dict)   # keys from INFO_KEYS

    def __post_init__(self) -> None:
        unknown = sorted(set(self.info) - set(INFO_KEYS))
        if unknown:
            raise ValueError(f"unknown info keys {unknown}")
        if "sort" in self.info and self.info["sort"] not in SORT_ORDERS:
            raise ValueError(f"unknown sort order {self.info['sort']!r}")


@dataclass(frozen=True)
class Window:
    id: str
    app: str
    title: str
    frame: Rect
    document: str = ""               # file or folder the window shows, when known


@dataclass(frozen=True)
class Screen:
    width: float
    height: float
    scale: float                     # backing scale factor, 2.0 on Retina
    origin: str = "top-left"


@dataclass(frozen=True)
class Observation:
    obs_id: str
    t: float
    clock: str                       # the desktop's wall clock, ISO 8601 with offset
    tz: str                          # the desktop's IANA time zone
    frontmost: str                   # frontmost app
    focused: str                     # focused window id, "" when none
    windows: tuple[Window, ...]      # front to back
    elements: tuple[Element, ...]    # the focused window only
    screen: Screen
    image: str = ""                  # file holding the screen picture this observation saw, "" for none

    def window(self, wid: str) -> Window | None:
        return next((w for w in self.windows if w.id == wid), None)

    def focused_window(self) -> Window | None:
        return self.window(self.focused)

    def element(self, ref: str) -> Element | None:
        return next((e for e in self.elements if e.ref == ref), None)


# Keys an action's `expect` may use. `meets` is their only interpreter.
EXPECT_KEYS = ("frontmost", "document", "selected", "element")
_ELEMENT_FIELDS = ("role", "label", "value", "selected")


def meets(obs: Observation, expect: dict[str, Any]) -> bool:
    """True when the observation shows every change the action expected."""
    for key, want in expect.items():
        if key == "frontmost":
            ok = obs.frontmost == want
        elif key == "document":
            win = obs.focused_window()
            ok = win is not None and win.document == want
        elif key == "selected":
            ok = any(e.selected and e.info.get("path") == want for e in obs.elements)
        elif key == "element":
            ok = any(_matches(e, want) for e in obs.elements)
        else:
            raise ValueError(f"unknown expect key {key!r}")
        if not ok:
            return False
    return True


def _matches(e: Element, want: dict[str, Any]) -> bool:
    for k, v in want.items():
        have = getattr(e, k) if k in _ELEMENT_FIELDS else e.info.get(k)
        if have != v:
            return False
    return True


# ------------------------------------------------------------------- actions

# The last five act on what the screen shows, in screen pixels: click (x, y, optional button
# left|right|middle and count 1 to 3), move (x, y), drag (to x, y from where the pointer is),
# type (text at the focus), scroll (amount, up is positive; optional axis "h"), and wait (seconds).
# seq runs several of the others one after another as one action (a reply that made several calls):
# args {"steps": [{"kind": ..., "args": {...}}, ...]}, read through step_parts.
ACTION_KINDS = ("activate_app", "open_with", "press", "select", "set_value", "keys", "click",
                "move", "drag", "type", "scroll", "wait", "key_down", "key_up", "mouse_down", "mouse_up", "seq")
# Aimed at the focused window: void once focus moves elsewhere.
WINDOW_BOUND = frozenset({"press", "select", "set_value", "keys", "click", "move", "drag", "type", "scroll",
                          "key_down", "key_up", "mouse_down", "mouse_up"})
# Their target is an element ref from the observation.
ELEMENT_BOUND = frozenset({"press", "select", "set_value"})
# The args each kind needs. A click, mouse_down or mouse_up without x and y happens where the pointer is.
ACTION_NEEDS = {"activate_app": ("app",), "open_with": ("app",), "set_value": ("value",), "keys": ("combo",),
                "move": ("x", "y"), "drag": ("x", "y"), "type": ("text",), "scroll": ("amount",), "wait": ("seconds",),
                "key_down": ("key",), "key_up": ("key",)}


LONGEST_LOOP = 4     # the longest block of steps period() looks for
OFF_SCREEN = "the point is outside the screen"   # why an action whose point lies off the screen last seen fails
# why a batch stops after some of its steps ran: the gate held back the rest (a stop, a pause, new words), or one failed
RAN_IN_PART = "the first {n} of its {all} steps ran, the rest did not ({why})"
# why a batch stops before a click whose control the steps before it changed (a page that opened under it)
CHANGED_UNDER = "the control under click {n} is another after the steps before it: {why}"
# why a batch stops before a click that names what it clicks where neither the control under it nor one near it has that
# name after the steps before it (judge.aim.found)
NAMED_GONE = "the control under click {n} is not {name} after the steps before it"


def period(steps: list[str]) -> tuple[int, int]:
    """The loop the latest steps close: the same block of one to four steps over and over, four steps or more in
    all (one step four times, two or more steps twice). Its length in steps and how many times it came round;
    (0, 0) when they close none. Steps compare as given (each written the same way, say sorted JSON)."""
    for p in range(1, LONGEST_LOOP + 1):
        n = 1
        while len(steps) >= (n + 1) * p and steps[len(steps) - (n + 1) * p:len(steps) - n * p] == steps[-p:]:
            n += 1
        if n >= 2 and n * p >= 4:
            return p, n
    return 0, 0


def step_parts(kind: str, args: dict[str, Any]) -> list[tuple[str, dict[str, Any]]]:
    """What an action runs, in order, as (kind, args): the steps of a seq, or the action itself."""
    if kind == "seq":
        return [(str(s.get("kind", "")), dict(s.get("args") or {})) for s in args.get("steps") or ()]
    return [(kind, args)]


def window_bound(kind: str, args: dict[str, Any]) -> bool:
    """Aimed at the focused window, so void once focus moves elsewhere: a seq is when any of its steps is."""
    return any(k in WINDOW_BOUND for k, _ in step_parts(kind, args))

# Keys that only move, page or erase in the app in front, which takes them in order however fast they come. Any other
# (a shortcut, Enter, Esc) may bring up what the next step goes to: a search field, a new tab, a page.
_IN_PLACE = frozenset({"up", "down", "left", "right", "pageup", "pagedown", "home", "end", "tab", "backspace", "delete",
                       # select all, cut, paste, bold, italics, underline: in the text the app has the focus in
                       *(f"{held}+{key}" for held in ("cmd", "super", "ctrl") for key in "axvbiu")})


def in_place(kind: str, args: dict[str, Any]) -> bool:
    """Whether what follows a step may follow at once: it brings nothing new up that the next step would go to (the app
    in front takes input in the order it comes). An app opened does; so does a key press, but for the keys that move,
    page, erase or edit in place, shift held or not."""
    if kind == "keys":
        return keys.combo(str(args.get("combo", ""))).removeprefix("shift+") in _IN_PLACE
    return kind not in ("activate_app", "open_with")


@dataclass(frozen=True)
class Step:
    """One action as the model proposes it, before the core stamps it."""
    kind: str
    target: str = ""                 # element ref, app name or file path
    args: dict[str, Any] = field(default_factory=dict)
    expect: dict[str, Any] = field(default_factory=dict)
    label: str = ""                  # short description for the overlay


def switch_step(app: str, label: str) -> Step:
    """The step that brings an app to the front, confirmed by its being frontmost."""
    return Step("activate_app", args={"app": app}, expect={"frontmost": app}, label=label)


DECISION_KINDS = ("act", "choose", "say", "done")


@dataclass(frozen=True)
class Decision:
    """A model reply: one step to take, candidates to offer, or a message ("say" with no text: nothing to do or to
    say, what was heard being no request)."""
    kind: str
    step: Step | None = None
    text: str = ""
    candidates: tuple[str, ...] = ()


def check_decision(d: Decision) -> str:
    """"" if the decision is well formed, otherwise what is wrong with it."""
    if d.kind not in DECISION_KINDS:
        return f"unknown decision {d.kind!r}"
    if d.kind == "choose" and not d.candidates:
        return "choose without candidates"
    if d.kind != "act":
        return ""
    s = d.step
    if s is None:
        return "act without a step"
    if s.kind not in ACTION_KINDS:
        return f"unknown action {s.kind!r}"
    if s.kind == "seq":
        steps = step_parts(s.kind, s.args)
        if not steps:
            return "seq without steps"
        for kind, args in steps:
            if kind == "seq" or kind not in ACTION_KINDS:
                return f"unknown action {kind!r} in seq"
            if kind in ELEMENT_BOUND or kind == "open_with":
                return f"{kind} cannot run in a seq"
            missing = [a for a in ACTION_NEEDS.get(kind, ()) if a not in args]
            if missing:
                return f"{kind} needs args {missing}"
    if (s.kind in ELEMENT_BOUND or s.kind == "open_with") and not s.target:
        return f"{s.kind} needs a target"
    missing = [a for a in ACTION_NEEDS.get(s.kind, ()) if a not in s.args]
    if missing:
        return f"{s.kind} needs args {missing}"
    unknown = sorted(set(s.expect) - set(EXPECT_KEYS))
    if unknown:
        return f"unknown expect keys {unknown}"
    return ""


@dataclass(frozen=True)
class Action:
    """A step stamped by the core: what the executor receives."""
    action_id: str
    session: str
    lease: int                       # bridge lease it was sent under
    version: int                     # intent version it was planned for
    obs_id: str                      # observation it was planned from
    window: str                      # focused window at planning time
    kind: str
    target: str = ""
    args: dict[str, Any] = field(default_factory=dict)
    expect: dict[str, Any] = field(default_factory=dict)
    expires_at: float = 0.0
    label: str = ""
    frame: Rect | None = None        # where the overlay points
    yes: str = ""                    # the act the user was asked about and answered (judge.safety.same_act): it runs


# How the executor answered an action.
EXEC_STATUSES = ("done", "rejected", "failed", "refused")   # refused: the control under the pointer names an act this
                                                         # release does not do (see judge.safety)


def _check_status(status: str) -> None:
    if status not in EXEC_STATUSES:
        raise ValueError(f"unknown execution status {status!r}")


@dataclass(frozen=True)
class Record:
    """An action the executor answered for; the model sees these as history."""
    action: Action
    status: str                      # one of EXEC_STATUSES
    reason: str = ""

    def __post_init__(self) -> None:
        _check_status(self.status)


# -------------------------------------------------------------------- events

@dataclass(frozen=True)
class Start:
    """The user opened a session (hotkey down)."""
    t: float


@dataclass(frozen=True)
class Speech:
    """Streaming recognition: a partial replaces the previous partial of the segment being spoken; a final closes the
    segment. A partial at a `lull` (the user has just fallen silent) has the words as the final will, unless they
    speak on."""
    t: float
    text: str
    final: bool = False
    lull: bool = False


@dataclass(frozen=True)
class Typed:
    t: float
    text: str


class TypedWords(str):
    """What the user typed, among what a plan is made from: these words are for Kalino without a doubt, as those an open
    microphone hears are not."""


CONTROL_KINDS = ("pause", "resume", "cancel", "stop", "halt")


@dataclass(frozen=True)
class Control:
    """A local control the executor-side gate has already applied: the pause
    button, the resume button, Esc (stop: the request under way; with no session
    to go on that ends the run), Esc twice in quick succession (halt: the whole
    session pauses until it is resumed), or the end of the run (cancel). `seq`
    counts local controls so the core can ack."""
    t: float
    kind: str
    seq: int = 0


def esc_counts(answer: dict) -> tuple[int, int] | None:
    """An agent's /esc answer (client/linux/agent.py's or the Mac agent's) as (the presses of Esc, how many of them
    were the second of two within half a second: Esc twice); None when the agent cannot hear keys."""
    n = answer.get("escapes")
    return None if n is None else (int(n), int(answer.get("twice") or 0))


def element_path(answer: dict) -> list[Element]:
    """An agent's /element answer (client/linux/agent.py's from AT-SPI, the Mac agent's from Accessibility) as the
    controls at the point, the deepest first, up to their window."""
    return [Element(ref="", role=str(role), label=str(name)) for role, name in answer.get("path") or []]


def hand_counts(answer: dict) -> tuple[int, int]:
    """An agent's /user answer as (how many times the user's hand moved, how many of those were a click, a scroll or a
    key press: taking over). An agent that does not tell them apart (client/linux/agent.py) counts every move as one."""
    moves = int(answer["moves"])
    return moves, int(answer.get("presses", moves))


@dataclass(frozen=True)
class Choice:
    """The user clicked candidate `index` (1-based) in the overlay."""
    t: float
    index: int


@dataclass(frozen=True)
class Observed:
    t: float
    request: str
    observation: Observation | None
    error: str = ""             # why there is no observation: the screen could not be read


@dataclass(frozen=True)
class Coming:
    """The reply to a plan is still being written: it has as long as it keeps coming."""
    t: float
    request: str


@dataclass(frozen=True)
class Planned:
    t: float
    request: str
    decision: Decision | None = None
    error: str = ""                  # why there is none: one of lexicon.Trouble, or another error as it came


@dataclass(frozen=True)
class Probed:
    """How likely the probed step is still wanted once the user finishes speaking."""
    t: float
    request: str
    p: float = 0.0
    error: str = ""


@dataclass(frozen=True)
class DoneChecked:
    """What a second look found of a task the model called done: done, or what on the screen goes against it."""
    t: float
    request: str
    done: bool = True
    why: str = ""
    error: str = ""


@dataclass(frozen=True)
class YesChecked:
    """Whether the user's words said yes to the step put to them (CheckYes)."""
    t: float
    request: str
    yes: bool = False
    error: str = ""


@dataclass(frozen=True)
class TalkChecked:
    """Whether the words heard were said to somebody else (CheckTalk)."""
    t: float
    request: str
    talk: bool = False


@dataclass(frozen=True)
class Executed:
    t: float
    action_id: str
    status: str                      # one of EXEC_STATUSES
    reason: str = ""
    # The screen once the action took effect, before it came to rest: the next plan may start from it. A Settled
    # for the same action follows, once the screen has come to rest.
    look: Observation | None = None

    def __post_init__(self) -> None:
        _check_status(self.status)


@dataclass(frozen=True)
class Settled:
    """The screen came to rest after an action whose Executed carried a look: whether it moved on from the look."""
    t: float
    action_id: str
    moved: bool


@dataclass(frozen=True)
class FocusChanged:
    """Focus moved for a reason other than our own action. The executor
    suppresses changes that fall inside its own action's execution."""
    t: float
    app: str
    window: str


@dataclass(frozen=True)
class Link:
    """The model endpoint or the Mac bridge went down or came back. A bridge
    that comes back carries the lease the Mac side minted for it."""
    t: float
    name: str                        # model | bridge
    up: bool
    lease: int = 0


@dataclass(frozen=True)
class Timer:
    t: float
    timer: str


# ------------------------------------------------------------------- effects

@dataclass(frozen=True)
class Observe:
    request: str
    reason: str = ""


@dataclass(frozen=True)
class Plan:
    request: str
    version: int
    transcript: tuple[str, ...]      # the user's utterances; TypedWords those typed
    observation: Observation
    history: tuple[Record, ...] = ()
    partial: bool = False            # the last transcript entry is still being spoken
    first: int = 0                   # how many utterances the session heard before the transcript's first: each
                                     # utterance's number, so a planner tells a new one from more of the one before
    unfinished: str = ""             # what a second look found against the task the model last called done


# Anything that answers a plan request with a decision: offline stand-ins and the model planners.
Planner = Callable[[Plan], Decision]


@dataclass(frozen=True)
class Probe:
    """Before a step planned from unfinished speech runs: how likely is it that
    the user, once finished, still wants it? Asked with what has been said so far."""
    request: str
    version: int
    transcript: tuple[str, ...]
    partial: bool                    # the last transcript entry is still being spoken
    observation: Observation
    history: tuple[Record, ...]
    step: Step


@dataclass(frozen=True)
class CheckDone:
    """Before the model's word that the task is done goes to the user: a request of its own, with nothing of the
    conversation, reads the user's words and the screen as it is (planner.brief.CHECK_QUESTION)."""
    request: str
    transcript: tuple[str, ...]
    observation: Observation
    reply: str = ""                  # the model's last words
    in_words: bool = False           # it ended with words to the user, not done


@dataclass(frozen=True)
class CheckYes:
    """The user's words after a step was put to them for their yes: a request of its own, with nothing of the
    conversation, reads whether they say yes to that step (planner.brief.YES_QUESTION)."""
    request: str
    act: str                         # why the step was put to them (judge.safety's reason)
    step: str                        # the step in the model's words
    asked: str                       # what they were asked, as they saw it
    answer: str                      # what the user said


@dataclass(frozen=True)
class CheckTalk:
    """Words an open microphone heard with nothing going on: a request of its own reads whether they were said to
    somebody else (planner.brief.TALK_QUESTION)."""
    request: str
    words: str


@dataclass(frozen=True)
class CancelPlan:
    request: str


@dataclass(frozen=True)
class Dispatch:
    action: Action


@dataclass(frozen=True)
class Gate:
    """Executor gate state, sent over the local high-priority channel."""
    session: str
    lease: int
    version: int
    controls: int = 0                # local controls the core has seen
    paused: bool = False
    cancelled: bool = False


class Overlay:
    """The overlay's status lines. The core shows only these; each is the line's English, which the edge that shows
    it puts in the user's language (lang.tr) and sends with this id as it is (the agent's state reads the id)."""
    LISTENING = "Listening"
    ACTING = "Acting"
    CHOOSING = "Choose"
    DONE = "Done"
    PAUSED = "Paused"
    HALTED = "All paused"
    RESUMED = "Resumed"
    STOPPED = "Stopped"
    STUCK = "Stuck"
    OFFLINE = "Offline, waiting to reconnect"
    ONLINE = "Back online"


SHOW_STATUSES = tuple(v for k, v in vars(Overlay).items() if k.isupper())
TONES = ("tip", "ok", "wait", "error")   # a note's tone, for its colour and icon: how to, done, under way, went wrong


@dataclass(frozen=True)
class Show:
    """Overlay content: status, the target about to be acted on, candidates."""
    status: str                      # one of SHOW_STATUSES
    label: str = ""
    frame: Rect | None = None
    candidates: tuple[str, ...] = ()

    def __post_init__(self) -> None:
        if self.status not in SHOW_STATUSES:
            raise ValueError(f"unknown overlay status {self.status!r}")


@dataclass(frozen=True)
class Say:
    text: str


@dataclass(frozen=True)
class StartTimer:
    timer: str
    at: float


@dataclass(frozen=True)
class Long:
    """A plan's reply is a long one (CoreConfig.keep_long): the user is shown it being written, and words heard
    meanwhile wait for it."""
    request: str


@dataclass(frozen=True)
class Accepted:
    """A plan reply the core acted on (its step sent, judged or kept for later, or its answer given). The planner
    keeps that turn in its conversation; replies the core drops, holds or overtakes leave none."""
    request: str


@dataclass(frozen=True)
class Drop:
    """Bookkeeping for the runtime: a model reply the core threw away."""
    request: str
    reason: str


# ---------------------------------------------------------------------- wire

EVENTS = (Start, Speech, Typed, Control, Choice, Observed, Coming, Planned, Probed, DoneChecked, YesChecked,
          TalkChecked, Executed, Settled, FocusChanged, Link, Timer)
EFFECTS = (Observe, Plan, Probe, CheckDone, CheckYes, CheckTalk, CancelPlan, Dispatch, Gate, Show, Say, StartTimer, Long,
           Accepted, Drop)
MESSAGES = {cls.__name__: cls for cls in EVENTS + EFFECTS}


def to_wire(msg: Any) -> dict[str, Any]:
    out = dataclasses.asdict(msg)
    out["type"] = type(msg).__name__
    return out


def from_wire(data: dict[str, Any]) -> Any:
    cls = MESSAGES[data["type"]]
    return decode(cls, {k: v for k, v in data.items() if k != "type"})


@functools.cache
def _hints(tp: Any) -> dict[str, Any]:
    """A dataclass's fields and their types, read once a class: typing.get_type_hints reads the annotations anew each
    time, and decode asks at every message and at every field that is a dataclass."""
    return typing.get_type_hints(tp)


def decode(tp: Any, value: Any) -> Any:
    """Build a value of type `tp` from plain JSON data; unknown fields are errors."""
    if value is None:
        return None
    origin = typing.get_origin(tp)
    if origin in (typing.Union, types.UnionType):
        inner = [a for a in typing.get_args(tp) if a is not type(None)]
        return decode(inner[0], value)
    if origin is tuple:
        inner = typing.get_args(tp)[0]
        return tuple(decode(inner, v) for v in value)
    if origin is dict:
        return dict(value)
    if dataclasses.is_dataclass(tp):
        hints = _hints(tp)
        unknown = sorted(set(value) - set(hints))
        if unknown:
            raise ValueError(f"{tp.__name__}: unknown fields {unknown}")
        return tp(**{k: decode(hints[k], v) for k, v in value.items()})
    return value
