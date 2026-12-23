"""Live runtime: the same core on a real clock, a real screen and a real model.

An offline replay puts the core, a simulated Mac and a stand-in model on one virtual clock. Here the
core's effects go to a desktop and a planner that run on worker threads; their answers come back as events on one
queue, and the core's timers run on the wall clock. The executor checks the gate right before an action touches the
screen, in the executor's own thread, as the Mac side does. Esc on the desktop (when the desktop hears keys) and
Ctrl-C here both shut the gate at once and then tell the core: Esc stops the request under way (the run goes on
listening when it is a session), Esc twice pauses the whole session, Ctrl-C ends the run.

Everything that happens is in the run's trace. The terminal shows it through a view (engine.terminal): every line of the
trace, or only what the user needs.
"""
from __future__ import annotations

import heapq
import http.client
import json
import queue
import re
import statistics
import threading
import time
import uuid
from collections.abc import Iterable, Iterator, Sequence
from dataclasses import asdict, dataclass, field, is_dataclass, replace
from pathlib import Path
from typing import Callable, Protocol
from urllib.parse import urlsplit

from ..base import lexicon as lx
from ..base.frames import data_url
from ..base.hosts import nearby
from ..base.lang import tr
from ..base.lexicon import Trouble
from ..desktop import offers
from ..judge.gate import GateState, admit
from ..judge import watch
from ..judge.aim import REACH, aim, found, reads_as
from ..judge.safety import refuse, same_act
from .machine import OVER, Core, CoreConfig
from .terminal import Timeline, View
from ..base.protocol import (CHANGED_UNDER, NAMED_GONE, OFF_SCREEN, RAN_IN_PART, Accepted, Action, CancelPlan, CheckDone,
    CheckTalk, CheckYes, Coming, Control, Decision, Dispatch, DoneChecked, Drop, Executed, Gate, Long, Observation,
    Observe, Observed, Overlay, Plan, Planned, Probe, Probed, Say, Screen, Settled, Show, Speech, Start, StartTimer, Step,
    TalkChecked, Timer, Typed, YesChecked, check_decision, in_place, step_parts)
from ..models.systemone import SystemOne
from ..planner.brief import ModelPlanner
from ..voice.endpoint import SR
from ..voice.qvoice import Heard, Utterance

LIVE_SESSION = "live"
# Real screens and real models are slower than the offline stand-ins: the step timeouts are wider. A model that writes
# its whole reply before it sends any of it takes over half a minute for a long one, so silence is given 90 s, and the
# user is told at 30 that it goes on.
LIVE_CORE = CoreConfig(action_ttl=10.0, observe_timeout=15.0, plan_timeout=90.0, slow_after=30.0,
                       max_strikes=3)
# Spoken requests: thought about as soon as the user falls silent, acted on once they have finished (early = lull;
# kalino live --early picks another way, --wait-final none).
LIVE_VOICE_CORE = replace(LIVE_CORE, commit="partial", early="lull", keep_long=4.0, with_it=30.0)
ENDED = OVER + ("stuck", "cancelled")
STOPPED = {"paused": Overlay.PAUSED, "halted": Overlay.HALTED, "stuck": Overlay.STUCK}    # the user can have it go on
WAITING = (*ENDED, *STOPPED, "idle", "listening", "choosing")    # nothing goes on until the user says or does something
ENDS = {"done": "done_at", "replied": "replied_at", "stopped": "stopped_at"}   # how a request's turn ended, and when


def ended_at(request: dict) -> float | None:
    """When a request's turn ended, however it did (ENDS)."""
    return next((request[k] for k in ENDS.values() if k in request), None)
HAND_REST = 0.5      # seconds the user's pointer must have been still before an action goes out
BUSY = ("working", "choosing")  # the core's states in which the user's click or key takes over from it
NOTED = (Overlay.DONE, Overlay.STUCK, Overlay.PAUSED, Overlay.HALTED, Overlay.STOPPED)  # shown in the conversation
HEARD_FOR = 3.0      # seconds after a sentence is finished, with no new words, that the Mac stops hearing the user
WRITING_EVERY = 0.5  # seconds at least between two showings of how far a long reply has come
KEY_PACE = 0.1       # seconds between two keys of a batch that need no rest between them (in_place), as a hand taps
# Seconds of a wait that a model puts after a step for the screen to settle: it settles in a third of that (a quarter
# second in the median, over 386 actions), and Claude ends nearly every batch with one. Longer ones wait for something.
SHORT_WAIT = 2.0
WAIT_PIECE = 0.5     # seconds of a longer wait between two looks at the gate: a stop, or new words, end it there
LOOK_AGAIN = 1.0     # seconds after a look that failed before the core hears of it, and looks again
COMING_EVERY = 0.25  # seconds at least between two words to the core that a reply is still being written
# Seconds in all the end of a run waits for the workers of the core's requests still under way (Live._finish). A request
# the core gave up the planner drops at once where it can (it shuts the reply's stream), so its worker ends soon; one
# that cannot holds its worker until the reply comes.
WORKERS_GRACE = 3.0
LETS_GO = {"key_down": "key_up", "mouse_down": "mouse_up"}   # a step that holds something down, and what lets it go
PRESSES = ("type", "keys", "key_down", "key_up", "set_value")    # steps whose keys reach whatever window is in front
KEYS_ARRIVE = 0.3    # seconds after such a step in which its last keys may still come in
COUNTED = 2.0        # seconds the user waits before the terminal counts them
EAR_EVERY = 1.0      # seconds between two looks at whether the desktop passes on what the user says
SHOWN_IDLE = 1.0     # seconds the overlay's thread waits for the next showing before it ends (the next starts another)
SILENT = 10.0        # seconds of nothing but zeros from a microphone just opened before the user is told
# That a model takes no pictures has no status or code of its own: a server says it in its own words, with a 400, a 404,
# a 422 or a 500. All of them name the picture, so that is what is read for, and only until the model has answered once:
# every request carries a picture, so after an answer a refusal that names one is about that picture alone.
NO_PICTURES = re.compile(r"(?i)image|vision|multi-?modal|mmproj")


def own_server(planner: ModelPlanner) -> str:
    """The address its model is asked at when that is a server of the user's own (on this computer or their network);
    "" for a hosted one."""
    return planner.address if nearby(urlsplit(planner.address).hostname or "") else ""


def trouble(ex: Exception, own: bool, answered: bool) -> str:
    """What kept the model from answering (lexicon.Trouble), by the error's type and its HTTP status, the same for every
    provider; the error itself when it is none of those. `own`: the model is on a server of the user's own;
    `answered`: it has answered a request already."""
    status, cause = 0, ex
    while cause is not None and not status:      # the error's own, or that of the one it was raised from
        got = getattr(cause, "status", 0)
        status, cause = got if isinstance(got, int) else 0, cause.__cause__
    if status in (401, 403):
        return Trouble.KEY
    if status in (429, 503, 529):                # too many requests; unavailable for now; overloaded (Anthropic's)
        return Trouble.BUSY
    if status >= 400 and not answered and NO_PICTURES.search(getattr(ex, "message", "") or str(ex)):
        return Trouble.BLIND
    if status >= 500:
        return Trouble.BROKE
    if isinstance(ex, TimeoutError):
        return Trouble.TIMEOUT
    if not status and isinstance(ex, (OSError, http.client.HTTPException)):     # no connection, or it was cut
        return Trouble.DOWN if own else Trouble.NETWORK
    return f"{type(ex).__name__}: {ex}"


class LiveDesktop(Protocol):
    """execute runs one step: its status and why, once the screen has come to rest, or at once without `rest`.
    A desktop may also offer user_hand(after) -> (moves, presses) | None: how many times the user has moved the
    pointer, clicked, scrolled or typed, and how many of those were clicks, scrolls or keys, answered once the first
    is more than `after` (see Live._watch_hand); user_escapes(after) -> (presses, twice) | None,
    the same for the user's Esc presses, with how many of them were the second of two in quick succession (see
    Live._watch_esc); and execute_look(a, obs_id, t) -> (status,
    reason, look) with settled() -> bool: an action that answers with the screen as it took effect, before the screen
    came to rest, and then whether the screen moved on from that look (see Live._execute); and show(Show): an overlay
    that shows the core's status line and target, with subtitle(text): the words heard so far."""
    def observe(self, obs_id: str, t: float) -> Observation: ...
    def focused_id(self) -> str: ...
    def execute(self, a: Action, rest: bool = True) -> tuple[str, str]: ...


@dataclass
class Pass:
    """One pass of observe, plan and act, timed for the report."""
    observe: float = 0.0
    plan: float = 0.0
    act: float = 0.0
    kind: str = ""
    label: str = ""
    status: str = ""


@dataclass(frozen=True)
class Talked:
    """A spoken request started (1) or ended (-1): a worker's word to the main thread, which alone keeps who is talking,
    on the event queue in order with its events."""
    n: int


@dataclass(frozen=True)
class Standing:
    """How things stand with a run, in a few words."""
    text: str
    under_way: bool = False      # something goes on: the seconds it has taken are counted
    unsaid: bool = False         # it stopped, and nobody has said so in words


@dataclass
class Result:
    status: str
    seconds: float
    steps: list[Pass] = field(default_factory=list)
    says: list[str] = field(default_factory=list)
    speech: dict = field(default_factory=dict)   # spoken request: when speech ended, the turn closed, the final came
    acted_while_speaking: int = 0                # actions that ran before the user's final
    hand: int = 0                                # times the user took the mouse
    requests: list[dict] = field(default_factory=list)   # each request: when it was made, heard, done

    def summary(self) -> dict:
        def med(xs: list[float]) -> float:
            return round(statistics.median(xs), 3) if xs else 0.0
        acted = [s for s in self.steps if s.kind]
        heard = {}
        if self.speech.get("speech_end") is not None:
            end = self.speech["speech_end"]
            heard = {"speech_end": end, "final_at": self.speech.get("final_at"),
                     "closed_after_speech": (round(self.speech["closed"] - end, 3)
                                             if self.speech.get("closed") is not None else None),
                     "after_speech": round(self.seconds - end, 2),
                     "acted_while_speaking": self.acted_while_speaking}
        return {"status": self.status, "seconds": round(self.seconds, 2), "actions": len(acted), **heard,
                "median_observe": med([s.observe for s in self.steps if s.observe]),
                "median_plan": med([s.plan for s in self.steps if s.plan]),
                "median_act": med([s.act for s in acted if s.act]), **({"hand": self.hand} if self.hand else {}),
                **({"requests": self._each()} if len(self.requests) > 1 else {})}

    def _each(self) -> list[dict]:
        """Several requests in one run: each one's timing and steps."""
        out = []
        for i, r in enumerate(self.requests):
            last = self.requests[i + 1]["first_step"] if i + 1 < len(self.requests) else len(self.steps)
            done, end = ended_at(r), r.get("speech_end")
            out.append({"text": r.get("text"), "asked_at": r["asked_at"], "opened": r.get("opened"), "speech_end": end,
                        "final_at": r.get("final_at"), **{k: r[k] for k in ENDS.values() if k in r},
                        "actions": sum(1 for s in self.steps[r["first_step"]:last] if s.kind),
                        "seconds": round(done - r["asked_at"], 2) if done is not None else None,
                        "after_speech": round(done - end, 2) if done is not None and end is not None else None,
                        "acted_while_speaking": r["early"]})
        return out


class Live:
    def __init__(self, desktop: LiveDesktop, planner: ModelPlanner, trace: Path, config: CoreConfig = LIVE_CORE,
                 echo: Callable[[str], None] | None = None, look: bool = False, enter: bool = False,
                 watcher: SystemOne | None = None, view: View | None = None, prefill: bool = False):
        """`view`: what the terminal shows (engine.terminal): Conversation, what the user needs, or by default
        Timeline, every line of the trace, to `echo` when given. `enter`: the user can type in the terminal: a line is
        words to Kalino as spoken ones are, Enter alone resumes what is paused, and a session goes on for as long as
        they can (see _watch_typed). `watcher`: a System One model asked after each action whether the steps go round, get
        anywhere, or have done what was asked (judge.watch); what it says goes in the trace only."""
        self.desktop, self.planner = desktop, planner
        self.view = view or Timeline(echo)
        self.planners = [planner]                # every planner the run has planned with, the first one first
        self.swap: ModelPlanner | None = None         # a model the user picked, to take over once nothing is under way
        self.swap_name = ""
        self.enter = enter
        # Plan from the screen as each action leaves it, before it has come to rest (the desktop must offer it).
        self.look = look and offers(desktop, "execute_look")
        # A desktop that reads the controls under a click checks them here (_refused); the core then leaves the
        # model's words for a click out.
        self.core = Core(LIVE_SESSION, replace(config, reads_controls=offers(desktop, "elements_at")))
        self.core.server = own_server(planner)
        self.answered = False                    # the model has answered a request, each of which carries a picture
        self.gate = GateState()
        self.events: queue.Queue = queue.Queue()
        self.timers: list[tuple[float, int, str]] = []
        self.n = 0
        self.t0 = time.monotonic()
        self.wall = time.time()                  # the same moment on the wall clock, to line the trace up with video
        self.trace = trace.open("a", encoding="utf-8")
        self._writing = threading.Lock()         # the trace's lines come from every thread, one whole line at a time
        self.steps: list[Pass] = []
        self.screen: Screen | None = None    # the screen as last seen: a point off it is refused (_off_screen)
        self.says: list[str] = []
        self.pending: dict[str, float] = {}      # request or action id -> when it went out (main thread only)
        self.requests: list[dict] = []           # each request: when it was made, heard and done, from the start
        # The user's lines in the conversation panel are keyed by request; the panel outlives a run (the Mac agent
        # keeps it), so the keys carry this run's own mark, or u1 of a new run rewrites u1 of the last.
        self.mark = uuid.uuid4().hex[:6]
        self.long: str | None = None             # the plan whose reply is a long one (Long), shown as it comes
        self.wrote: dict[str, tuple[str, bool]] = {}   # each plan's reply so far: its text, and whether it is to type
        # Plans whose reply is in and not yet taken by the core: the core may still call one long (its timer went off
        # first), and the line it would show then would say the reply is being written, with nothing left to end it.
        self.back: set[str] = set()
        self._telling = threading.Lock()         # long and wrote, and the line shown from them, one at a time
        self.workers: list[threading.Thread] = []    # those of the core's requests, waited for at the end (_finish)
        self._working = threading.Lock()         # workers, started from the main thread and from a step's own worker
        self.told_coming = -float("inf")         # when the core last heard that a reply is still being written
        self.placed: tuple | None = None         # where the last step that had a point left the pointer
        self.shown_at = 0.0                      # when how far the long one has come was last shown
        self.talking = 0                         # spoken requests whose clip is still playing (main thread only)
        self.listening = False                   # a live microphone is being listened to
        self.typing = False                      # what is typed in the terminal is being read
        self.deaf = False                        # the desktop passes on nothing of it: it was not told to, or told not to
        self.silent = False                      # that microphone gives nothing but zeros (see microphone)
        self.sounded = False                     # a sound has come from it
        self.doing = ("", 0.0)                   # what the bottom line shows as under way, and since when
        self.words_at = 0.0                      # when words of the user's last came
        self.pressing = 0.0                      # until when (monotonic) a step's own keys may come in as typed
        self.unheard = False                     # the last utterance was lost (the user has been told)
        self.early = 0                           # actions that ran before the final came
        self.hand = 0                            # times the user took over (clicked, scrolled or typed)
        self.hand_at = -float("inf")             # when (monotonic) the user's pointer last moved
        self.unhear: threading.Timer | None = None  # stops hearing the user HEARD_FOR after a finished sentence
        self.over = False
        self.watcher = watcher
        self.prefill = prefill                   # at each lull, the request the words would make is read ahead (_read_ahead)
        self.watched = 0                         # steps the watcher has looked after
        self.before = ""                         # the screen it saw last, as a data URL
        self.done_checks: list[dict] = []        # each second look at a task the model called done (CheckDone)
        self.shows: queue.Queue | None = None    # what the overlay is to show, for the one thread that sends it (_show)
        self.sending = False                     # that thread is there
        self._showing = threading.Lock()         # shows and sending, between the main thread and that one

    def now(self) -> float:
        return time.monotonic() - self.t0

    def log(self, who: str, what: str, passing: bool = False, **extra) -> None:
        """A line of the run, in its trace, and in the terminal of who develops it (Timeline): on a line of its own,
        or, `passing` (words still being heard, a plan asked for and dropped, a look), on the bottom line in place of
        the last that passed, so a sentence heard and planned from many times is one line there."""
        line = json.dumps({"t": round(self.now(), 3), "who": who, "what": what, **extra}, ensure_ascii=False,
                          default=_plain) + "\n"
        with self._writing:
            if not self.trace.closed:
                self.trace.write(line)
                self.trace.flush()
        self.view.traced(f"{self.now():7.2f}s  {who}  {what}", passing)

    # ---------------------------------------------------------------- running

    def run(self, text: str = "", timeout: float = 600.0, speak: Callable[[Heard], dict] | None = None,
            then: Sequence[str | Callable[[Heard], dict]] = (), gap: float = 1.5,
            listen: Callable[[Utterance], None] | None = None) -> Result:
        """Do what the user asks: `text` typed at once, or what `speak` says into a recognizer as it is heard
        (it calls back with each partial and the final, and returns the clip's timing). `then`: more requests,
        typed or spoken, each made `gap` seconds after the one before is done (run the core with session).
        `listen`: a live microphone (voice.hear with its microphone bound), listened to until it ends or the time is
        up; whatever the user says, whenever, goes to the core (run it with session): the words of the request under
        way while it is being worked on, a new request once it is done. What is typed (`enter`) is the same, and goes
        on once the microphone has failed."""
        self.log(lx.Who.RUNTIME, "start", wall=round(self.wall, 3))
        left = list(then)
        deadline = self.t0 + timeout
        try:                                     # a start that breaks off ends as a run does: nothing stays
            self.deliver(Start(self.now()))
            if offers(self.desktop, "user_hand"):
                self._spawn(self._watch_hand)
            if offers(self.desktop, "user_escapes"):
                self._spawn(self._watch_esc)
            if self.enter:
                self.typing = True
                self._spawn(self._watch_typed)
            if listen is not None:
                self.listening = True
                self._spawn(self._hear, listen)
                if offers(self.desktop, "hears"):
                    self._spawn(self._watch_ear)
            if speak is not None or text or listen is None and not self.typing:     # nothing asked yet: typed then
                self._ask(speak if speak is not None else text)
            was = self.core.status
            while self._goes_on(bool(left), listen is not None):
                if self.core.status in OVER and self.core.status != was:   # all said so far ended so (more may
                    for r in self.requests:                                  # come in a session)
                        if ended_at(r) is None:
                            r[ENDS[self.core.status]] = round(self.now(), 3)
                was = self.core.status
                if time.monotonic() > deadline:
                    self.log(lx.Who.RUNTIME, "timed out, stopping")
                    self.stop()
                    break
                # Stuck, the core waits for other words; from a live microphone or the keyboard they can still come.
                # Cancelled is the end either way: the core takes no words after it.
                if (self.core.status == "cancelled" or self.core.status == "stuck" and listen is None
                        and not self.typing) and not self.pending:
                    break
                if self.core.status in OVER and not self.pending and not self.talking and left:
                    rec = self.requests[-1]
                    if ended_at(rec) is None:
                        rec[ENDS[self.core.status]] = round(self.now(), 3)
                    if self.now() >= ended_at(rec) + gap:
                        self._ask(left.pop(0))
                self._swap()
                self._tick()
        except KeyboardInterrupt:
            self.log(lx.Who.USER, "pressed Esc (Ctrl-C)")
            self.stop()
        finally:                                 # whatever ended it, the terminal takes its keys as before
            self.over = True
            if self.shows is not None:           # the overlay's thread ends once it has sent what was given before
                self.shows.put(None)
            self._finish()
            if self.core.status in OVER and self.requests and ended_at(self.requests[-1]) is None:
                self.requests[-1][ENDS[self.core.status]] = round(self.now(), 3)
            self.log(lx.Who.RUNTIME, f"end: {self.core.status}")
            self.view.close()
        first = self.requests[0] if self.requests else {}
        return Result(self.core.status, self.now(), self.steps, self.says, first if first.get("spoken") else {},
                      self.early, self.hand, self.requests)

    def _goes_on(self, more: bool, mic: bool) -> bool:
        """Whether the run goes on: something is under way, `more` requests are to be made, or the user can still say
        something. With a microphone (`mic`) that has ended and nobody to type, a core that waits for words gets none.
        A run for one request (no session) ends with it: what is typed answers what is asked on the way there."""
        said = self.listening or self.typing and (self.core.cfg.session or self.core.status not in OVER)
        busy = bool(self.pending or self.talking or more or not self.events.empty())
        if mic and not said and (not self.requests or not busy and self.core.status in WAITING):
            return False
        return said or busy or self.core.status not in ENDED

    def close(self) -> None:
        """Done with the run: its trace is closed (a worker still under way writes no more lines to it)."""
        with self._writing:
            self.trace.close()

    def use(self, planner: ModelPlanner, name: str = "") -> None:
        """Plan with `planner` from now on (a model the user picked): it takes over once nothing is under way, so a
        request is planned by one model from its start to its end; any thread."""
        self.swap = planner
        self.swap_name = name
        if name:
            self.view.note(tr("The model is now {name}, from the next request on", name=name))

    def _swap(self) -> None:
        """The model the user picked takes over, when one is waiting and nothing is under way."""
        if self.swap is None or self.pending or self.talking or self.core.status in BUSY + ("paused", "halted"):
            return
        self.planner, self.swap = self.swap, None
        self.planners.append(self.planner)
        self.core.server, self.answered = own_server(self.planner), False
        self.log(lx.Who.RUNTIME, f"model switched: {self.swap_name}" if self.swap_name else "model switched")

    def _ask(self, req: str | Callable[[Heard], dict]) -> None:
        """Make a request: typed at once, or spoken by a thread of its own."""
        rec = {"asked_at": round(self.now(), 3), "first_step": len(self.steps), "early": 0}
        self.requests.append(rec)
        if callable(req):
            rec["spoken"] = True
            self.talking += 1
            self._spawn(self._listen, req, rec)
        else:
            rec["text"] = req
            self._typed_words(req)
            self.deliver(Typed(self.now(), req))

    def stop(self) -> None:
        seq = self.gate.control("cancel")          # the executor side shuts at once
        self.deliver(Control(self.now(), "cancel", seq))
        self.pending.clear()

    def _tick(self) -> None:
        wait = 0.2
        if self.timers:
            wait = max(0.0, min(wait, self.timers[0][0] - self.now()))
        try:
            ev = self.events.get(timeout=wait)
        except queue.Empty:
            ev = None
        if isinstance(ev, Talked):
            self.talking += ev.n
        elif ev is not None:
            self.deliver(ev)
            self._answered(ev)
            if self.prefill and isinstance(ev, Speech) and ev.lull and not ev.final and ev.text:
                self._read_ahead(ev.text)
        while self.timers and self.timers[0][0] <= self.now():
            _, _, name = heapq.heappop(self.timers)
            self.deliver(Timer(self.now(), name))
        self._show_standing()

    def deliver(self, ev) -> None:
        for e in self.core.handle(ev):
            self.effect(e)

    def _answered(self, ev) -> None:
        """A worker's reply is in: what it answers is no longer pending (an action's look still awaits the screen's
        rest). Taken off here, after the reply has gone to the core, the run never ends while a reply waits on the queue."""
        if isinstance(ev, (Observed, Planned)):
            self.pending.pop(ev.request, None)
        if isinstance(ev, Planned):
            with self._telling:
                self.back.discard(ev.request)
        elif isinstance(ev, Executed):
            self.pending.pop(ev.action_id, None)
            if ev.look is not None:
                self.pending[ev.action_id + ":rest"] = self.now()
        elif isinstance(ev, Settled):
            self.pending.pop(ev.action_id + ":rest", None)

    def effect(self, e) -> None:
        if isinstance(e, Gate):
            self.gate.update(e)
        elif isinstance(e, Observe):
            self.pending[e.request] = self.now()
            self._work(self._observe, e.request, name=f"observe {e.request}")
        elif isinstance(e, Plan):
            self.pending[e.request] = self.now()
            self.log(lx.Who.CORE, f"plan {e.request} (v{e.version})", passing=True)
            self._work(self._plan, e, name=f"plan {e.request}")
            if self.watcher is not None and len(e.history) > self.watched and e.observation.image:
                self.watched = len(e.history)
                self._work(self._look, e, name=f"watch {e.request}")
        elif isinstance(e, Probe):
            self.events.put(Probed(self.now(), e.request, 1.0))     # no judge here: every step under the bar goes
        elif isinstance(e, CheckDone):
            self._work(self._check_done, e, name=f"check done {e.request}")
        elif isinstance(e, CheckYes):
            self._work(self._check_yes, e, name=f"check yes {e.request}")
        elif isinstance(e, CheckTalk):
            self._work(self._check_talk, e, name=f"check talk {e.request}")
        elif isinstance(e, CancelPlan):
            self.pending.pop(e.request, None)
            with self._telling:                  # a long one's line says it stopped, and takes no more of its reply
                if self.long == e.request:
                    self._show_written(e.request, cut=True)
                    self.long = None
            self.planner.cancel(e.request)
            self.log(lx.Who.CORE, lx.cancel_plan_line(e.request), passing=True)
        elif isinstance(e, Dispatch):
            a = e.action
            self.pending[a.action_id] = self.now()
            if self.core.speaking:
                self.early += 1
                self.requests[-1]["early"] += 1
            self.log(lx.Who.CORE, f"dispatch {a.action_id} {a.kind} {a.label!r}", passing=a.kind == "wait",
                     args=a.args)
            # The conversation names the step in a few words, the model's own line in small type under them,
            # whatever its language; the core's own step, back to where the user was, is not told of.
            said = lx.caption(a.kind, a.target, a.args, "")
            if a.action_id != self.core.returning:
                self._chat("assistant", said, detail="" if a.label == said else a.label)
            self._show_standing()              # before the step runs: while it does, the view keeps still
            self._work(self._execute, a, name=f"execute {a.action_id}")
        elif isinstance(e, Show):
            if e.label or e.candidates:
                self.log(lx.Who.OVERLAY, f"{e.status}: {e.label}", passing=True)
            if e.status in NOTED:
                self._note(e)
            if offers(self.desktop, "show"):       # a desktop with an overlay shows it
                self._show(e)
        elif isinstance(e, Say):
            self.says.append(e.text)
            self._chat("assistant", e.text)
            self.view.said(e.text)
            self.log(lx.Who.ASSISTANT, e.text)
        elif isinstance(e, StartTimer):
            self.n += 1
            heapq.heappush(self.timers, (e.at, self.n, e.timer))
        elif isinstance(e, Drop):
            self.log(lx.Who.CORE, lx.drop_line(e.request, e.reason), passing=True)
        elif isinstance(e, Accepted):
            self.planner.accept(e.request)
        elif isinstance(e, Long):
            self.log(lx.Who.CORE, f"{e.request} is a long reply", passing=True)
            with self._telling:
                if e.request not in self.back:
                    self.long = e.request
                    self._show_written(e.request)
        else:
            raise TypeError(f"unknown effect {e!r}")

    def _show(self, e: Show) -> None:
        """The overlay shows `e` after what was given before it. One thread sends it all, in the order given: each on a
        thread of its own, one that took longer (the agent busy) was overtaken by the next, and the overlay could be
        left on the older of two given together (a reply that pauses and asks)."""
        with self._showing:
            if self.shows is None:
                self.shows = queue.Queue()
            self.shows.put(e)
            if not self.sending:
                self.sending = True
                self._spawn(self._send_shows, self.shows)

    def _send_shows(self, shows: queue.Queue) -> None:
        """Sends the overlay's showings. It ends at the end of the run (None), and once nothing has come for SHOWN_IDLE
        seconds: a Live that is never run, as tests use one, leaves no thread behind it."""
        while True:
            try:
                e = shows.get(timeout=SHOWN_IDLE)
            except queue.Empty:
                with self._showing:              # one put meanwhile is sent: the main thread looks under this lock
                    if shows.empty():
                        self.sending = False
                        return
                continue
            if e is None:
                with self._showing:
                    self.sending = False
                return
            try:
                self.desktop.show(e)
            except Exception:                    # an overlay that cannot show this one shows the next
                pass

    def _spawn(self, fn: Callable, *args) -> None:
        """A thread that ends with the run on its own: a watcher or a listener (they stop once over), or a quick word to
        the desktop."""
        threading.Thread(target=fn, args=args, daemon=True).start()

    def _work(self, fn: Callable, *args, name: str = "") -> None:
        """A worker for one of the core's requests (a look, a plan, a step and its coming to rest, a second look): the
        run waits for it at its end (_finish). `name`: what it works on ("plan p3"), as the trace names one still
        under way after the run."""
        w = threading.Thread(target=fn, args=args, daemon=True, **({"name": name} if name else {}))
        with self._working:
            self.workers = [x for x in self.workers if x.is_alive()] + [w]
        w.start()

    def _finish(self) -> None:
        """The run is over: the workers of the requests still under way are waited for, WORKERS_GRACE seconds in all,
        so none goes on past the run, writing a reply nobody reads. What the core gave up it has told the planner to
        drop (CancelPlan). One still running after that is left to end on its own, and said in the trace."""
        deadline = time.monotonic() + WORKERS_GRACE
        with self._working:
            workers = list(self.workers)
        for w in workers:
            w.join(max(0.0, deadline - time.monotonic()))
        left = [w.name for w in workers if w.is_alive()]
        if left:
            self.log(lx.Who.RUNTIME, "still under way after the run: " + ", ".join(left))

    # -------------------------------------------------------- how things stand

    def _show_standing(self) -> None:
        """How things stand, on the view's bottom line."""
        now = self._standing()
        if now.text != self.doing[0]:
            self.doing = now.text, self.now()
        # Work begins before the user is known to be done; they wait from their last word on.
        lasted = int(self.now() - max(self.doing[1], self.words_at))
        seconds = f"… {lasted} s" if lasted >= COUNTED else "…"
        self.view.state(now.text + seconds if now.under_way else now.text, now.unsaid)

    def _asks(self) -> bool:
        """Something was put to the user, whose answer is waited for."""
        return self.core.status == "choosing" or self.core.status == "stuck" and self.core.asked is not None

    def _standing(self) -> Standing:
        core, status = self.core, self.core.status
        if self._asks():
            return Standing(tr("Waiting for your answer"))
        if status in STOPPED:
            how = self._how_here()
            return Standing(tr("{said}: {how}", said=tr(STOPPED[status]), how=how) if how else tr(STOPPED[status]),
                            unsaid=status == "paused")
        if status == "cancelled":
            return Standing("")
        if status in WAITING:
            return Standing(tr("Not listening") if self.listening and self.deaf else
                            tr("No sound from the microphone") if self.listening and self.silent else
                            tr("Listening; that seemed to be talk with somebody else") if status == "listening" and
                            core.let_go else
                            tr(Overlay.LISTENING) if self.listening else
                            tr("Type what to do, then press Enter") if self.typing else "")
        if status == "offline":
            return Standing(tr("Waiting for the connection"), under_way=True)
        if core.acting is not None:
            a = core.acting
            step = lx.did_line(a.kind, a.target, a.args, a.label)
            return Standing(step if a.kind == "wait" else tr("Doing: {step}", step=step), under_way=True)
        again = next((at for at, _, name in self.timers if name == core.timer and name.startswith("again")), None)
        if again is not None:
            return Standing(tr("Trying again in {seconds} s", seconds=max(1, round(again - self.now()))))
        written = self.wrote.get(core.planning[0], ("", False))[0] if core.planning else ""
        return Standing(tr("Writing") if written else tr("Thinking"), under_way=True)

    def _how_here(self) -> str:
        """How the user goes on with what is paused, as said where they type: the terminal."""
        return (tr("say “continue” or press Enter to go on") if self.listening and self.typing else
                tr("say “continue” to go on") if self.listening else
                tr("press Enter to go on") if self.typing else "")

    # ---------------------------------------------------------------- workers

    def _watch_hand(self) -> None:
        """The user's hand. A click, a scroll or a key press while a request is under way takes over: the executor's
        gate shuts at once and the core pauses, as at the pause button (with nothing under way the user is just using
        the computer). The pointer only moving holds the next action until it has been still
        for HAND_REST. An agent that does not tell them apart counts every move as taking over. What the hand did
        before the run does not count."""
        try:
            seen = self._poll(self.desktop.user_hand, -1)
            while seen is not None and not self.over:
                got = self._poll(self.desktop.user_hand, seen[0])
                if got is None or self.over:
                    return
                if got[1] > seen[1] and self.core.status in BUSY:
                    self.hand += 1
                    seq = self.gate.control("pause")
                    self.log(lx.Who.USER, "took over (clicked, scrolled or pressed a key)")
                    self.view.note(tr("You used the mouse or the keyboard, so I stopped."))
                    self.events.put(Control(self.now(), "pause", seq))
                elif got[0] > seen[0]:
                    self.hand_at = time.monotonic()
                seen = got
        except Exception as ex:
            if not self.over:                    # the agent stopping after the run cuts the long poll: no news
                self.log(lx.Who.RUNTIME, f"cannot see the mouse: {type(ex).__name__}: {ex}")

    def _poll(self, ask: Callable, after: int):
        """A long poll of the agent, asked again while the run goes on when it breaks off (a tunnel down for a moment):
        given up on, the user's Esc and hand would stop nothing for the rest of the session."""
        wait = 0.2
        while True:
            try:
                return ask(after)
            except Exception as ex:
                if self.over:
                    raise
                if wait == 0.2:
                    self.log(lx.Who.RUNTIME, f"the agent does not answer, asking again: {type(ex).__name__}: {ex}")
                time.sleep(wait)
                wait = min(2 * wait, 2.0)

    def _watch_esc(self) -> None:
        """The user pressed Esc: the executor's gate shuts at once and the request under way stops (a session then
        listens for the next one; otherwise the run ends). Esc pressed twice in quick succession pauses the whole
        session: its first press stops the request, as one press does. Presses made before the run do not count."""
        try:
            got = self._poll(self.desktop.user_escapes, -1)
            while got is not None and not self.over:
                seen, twice = got
                got = self._poll(self.desktop.user_escapes, seen)
                if got is None or self.over:
                    return
                n, t2 = got
                for kind, said, new in (("stop", "pressed Esc", n - seen > t2 - twice),
                                        ("halt", "pressed Esc twice", t2 > twice)):
                    if new:
                        seq = self.gate.control(kind)
                        self.log(lx.Who.USER, said)
                        self.events.put(Control(self.now(), kind, seq))
        except Exception as ex:
            if not self.over:
                self.log(lx.Who.RUNTIME, f"cannot hear Esc: {type(ex).__name__}: {ex}")

    def _note(self, e: Show) -> None:
        """How things stand, in the conversation; paused, with how to go on (the user stopped it with a click and did
        not know how to start it again)."""
        said, how = tr(e.status) + (tr(": {names}", names=e.label) if e.label else ""), self._how_on(e.status)
        self._chat("note", tr("{said}. {how}", said=said, how=how) if how else said, tone="tip" if how else "")

    def _how_on(self, status: str) -> str:
        """What the user does next, by what this session takes: its microphone, the terminal's Enter, or neither."""
        if status == Overlay.STOPPED and self.listening:
            return tr("Ready for your next request.")
        if status not in (Overlay.PAUSED, Overlay.HALTED):
            return ""
        if self.listening and self.enter:
            return tr("Say “continue” or press Enter in the terminal.")
        if self.listening:
            return tr("Say “continue” to resume.")
        if self.enter:
            return tr("Press Enter in the terminal to resume.")
        return tr("No live input. Restart the request in the terminal.")

    def _watch_typed(self) -> None:
        """What is typed in the terminal while the run goes on. A line is words to Kalino, as those the microphone
        hears are; Enter alone resumes what is paused: the whole session after Esc twice, or the request after the
        user took the mouse."""
        try:
            for line in self.view.lines(lambda: time.monotonic() < self.pressing):
                if self.over:
                    return
                if text := line.strip():
                    t = self.now()
                    self.requests.append({"asked_at": round(t, 3), "first_step": len(self.steps), "early": 0,
                                          "text": text})
                    self._typed_words(text)
                    self.events.put(Typed(t, text))
                elif self.core.halted or self.core.paused:
                    seq = self.gate.control("resume")
                    self.log(lx.Who.USER, "pressed Enter to go on")
                    self.events.put(Control(self.now(), "resume", seq))
        except Exception as ex:
            self.log(lx.Who.RUNTIME, f"cannot read what is typed: {type(ex).__name__}: {ex}")
        finally:
            self.typing = False

    def _listen(self, speak: Callable[[Heard], dict], rec: dict) -> None:
        key = f"{self.mark}-clip-{len(self.requests)}"
        last = [""]                              # the partial before, to see the words stop changing

        def heard(text: str, final: bool, lull: bool = False) -> None:
            t = self.now()
            if final:
                rec.update(final_at=round(t, 3), text=text)
            self._heard_words(text, final, key)
            self.events.put(Speech(t, text, final, lull))
            self._held_still(text, final, last)
        try:
            timing = speak(heard)
            opened = timing["started"] - self.t0
            rec.update(opened=round(opened, 3), speech_end=round(opened + timing["speech_end"], 3),
                       closed=round(opened + timing["closed"], 3), endpointed=timing["endpointed"])
        except Exception as ex:
            self.log(lx.Who.RUNTIME, f"recognition failed: {type(ex).__name__}: {ex}")
            if "final_at" not in rec:            # the words so far are void: nothing was said
                self.view.heard("")
                self.events.put(Speech(self.now(), "", True))
        finally:
            self.events.put(Talked(-1))

    def _held_still(self, text: str, final: bool, last: list[str]) -> None:
        """The words being spoken came again as they were: a planner that can warms its cache up with them as if said
        (VLMPlanner.warm, once it has seen them still coming). `last`: the partial before, kept per utterance."""
        if not final and text == last[0] and hasattr(self.planner, "warm") and self.planner.warm(text):
            self.log(lx.Who.RUNTIME, "the words held still: warming up as if said", passing=True)
        last[0] = "" if final else text

    def _typed_words(self, text: str) -> None:
        """The user's words, typed, wherever they are shown."""
        self.words_at = self.now()
        self.log(lx.Who.USER, lx.typed_line(text))
        self._chat("user", text)
        self.view.heard(text)

    def _heard_words(self, text: str, final: bool, key: str) -> None:
        """The user's words so far, or as they finished them, wherever they are shown; `key`: the utterance's own, for
        the panel to rewrite its line."""
        self.words_at = self.now()
        self.log(lx.Who.USER, ("said: " if final else "heard: ") + text, passing=not final)
        self._subtitle(text)
        self._chat("user", text, key=key)
        talk = final and self.core.talk and lx.bare(text) == self.core.talk
        self.view.heard("" if talk else text, final)

    def _watch_ear(self) -> None:
        """Whether the desktop passes on what the user says: one may wait to be told, and the user can turn it off."""
        while not self.over:
            try:
                self.deaf = not self.desktop.hears()
            except (OSError, http.client.HTTPException):
                pass                             # gone, or busy: as it was
            time.sleep(EAR_EVERY)

    def microphone(self, mic: Iterable[bytes], channels: int = 1) -> Iterator[bytes]:
        """A real microphone's pieces as they come (16 kHz, 16-bit; the first of its `channels`), watched for the user,
        who is told when nothing but zeros has come for SILENT seconds since it opened: muted, or not the one they speak
        into. Zeros after a sound say nothing: one that filters noise gives them whenever nobody speaks. Such a stream
        has no end of its own while the run goes on: ending, it failed."""
        zeros = 0.0
        for piece in mic:
            sound = memoryview(piece[:len(piece) // 2 * 2]).cast("h")[::channels]
            if any(sound):
                self.sounded, self.silent = True, False
            elif self.deaf:
                zeros = 0.0                      # zeros in place of what it hears
            elif not self.sounded and not self.silent:
                zeros += len(sound) / SR
                if zeros >= SILENT:
                    self.silent = True
                    self.log(lx.Who.RUNTIME, f"nothing but zeros from the microphone for {zeros:.0f} s")
                    self._tell(tr("Not a sound from the microphone in {seconds} seconds: see whether it is muted, or not "
                                  "the one you speak into.", seconds=round(zeros)))
            yield piece
        if not self.over:
            raise ConnectionError("the microphone's stream ended")

    def _tell(self, what: str) -> None:
        """Something about hearing the user went wrong: said in the panel and the terminal, with what still works."""
        if self.typing:
            what = tr("{what} Meanwhile you can type in the terminal; Enter sends it.", what=what)
        self._chat("note", what, tone="error")
        self.view.note(what)

    def _hear(self, listen: Callable[[Utterance], None]) -> None:
        """The live microphone: each utterance it hears is spoken words for the core, a request of its own once
        the first word comes (a sound with no words in it is nothing)."""
        def utterance() -> tuple[Heard, Callable[[dict], None]]:
            started = self.now()
            rec: dict = {}
            last = [""]
            self.planner.connect()               # they have begun to speak: a request is about to come
            self._voice(True)

            def heard(text: str, final: bool, lull: bool = False) -> None:
                t = self.now()
                if not rec:
                    if not text:                 # no word yet (or none at all)
                        return
                    rec.update(asked_at=round(started, 3), first_step=len(self.steps), early=0, spoken=True,
                               line=f"u{len(self.requests) + 1}")
                    self.requests.append(rec)
                if final:
                    rec.update(final_at=round(t, 3), text=text)
                self._heard_words(text, final, f"{self.mark}-{rec['line']}")
                self._heard_out(final)
                self.events.put(Speech(t, text, final, lull))
                self._held_still(text, final, last)

            def done(timing: dict) -> None:
                if timing.get("error"):          # the recognizer is down or broke: the user is told, once
                    self.log(lx.Who.RUNTIME, f"this utterance was not recognized: {timing['error']}")
                    if not self.unheard:
                        self._tell(tr("I could not make out what you said; say it again. If that does not help, press "
                                      "Ctrl-C and run kalino again."))
                self.unheard = bool(timing.get("error"))
                if timing.get("error") and rec and "final_at" not in rec:
                    self.view.heard("")
                    self.events.put(Speech(self.now(), "", True))   # the words so far are void: nothing was said
                if rec:
                    opened = timing["started"] - self.t0
                    rec.update(opened=round(opened, 3), closed=round(opened + timing["closed"], 3),
                               endpointed=timing["endpointed"])
                    if timing.get("speech_end") is not None:
                        rec["speech_end"] = round(opened + timing["speech_end"], 3)
                self._voice(False)
                self.events.put(Talked(-1))

            self.events.put(Talked(1))
            return heard, done
        self._voice(False)
        try:
            listen(utterance)
            self.typing = False                  # recordings played in place of a microphone: the run ends with them
        except Exception as ex:                  # no more listening this session: the user is told, whatever they see
            if self.over:                        # the agent closing the stream as the run ends: nothing failed
                return
            self.log(lx.Who.RUNTIME, f"microphone failed: {type(ex).__name__}: {ex}")
            self._tell(tr("The microphone stopped. To speak again, press Ctrl-C and run kalino again.") if self.sounded
                       else tr("The microphone did not open: see whether one is connected and allowed for this "
                               "terminal, then run kalino again."))
        finally:
            self.listening = False

    def _read_ahead(self, words: str) -> None:
        """Prefill only (kalino live --early prefill): the user fell silent on `words`. The request they would make were
        they final is read into the model server's cache, the screen as it is now in it, nothing asked of the model
        (planner.prefill): once they are final, the plan from them on the same screen reads only what follows them.
        What the core would send then, as it stands now: these words a request of their own once the one before is over
        (Core._next_request), else after the words it has."""
        c = self.core
        fresh = c.cfg.session and c.status in OVER
        self.n += 1
        req = Plan(f"w{self.n}", c.version, (*([] if fresh else c.segments), words), None, tuple(c.history), False,
                   c.before + (len(c.segments) if fresh else 0), c.unfinished)
        self._work(self._warm, req, name=req.request)

    def _warm(self, req: Plan) -> None:
        t = self.now()
        try:
            read = self.planner.prefill(replace(req, observation=self.desktop.observe(req.request, t)))
        except Exception as ex:                  # nothing is lost: the plan after reads it all
            self.log(lx.Who.MODEL, f"reading ahead failed: {type(ex).__name__}: {ex}", passing=True)
            return
        if read:
            self.log(lx.Who.MODEL, f"read ahead {req.request} in {self.now() - t:.2f}s: {req.transcript[-1]}",
                     passing=True)

    def _observe(self, rid: str) -> None:
        t = self.now()
        try:
            obs = self.desktop.observe(rid, t)
        except Exception as ex:
            self.log(lx.Who.SCREEN, f"observing failed: {ex}")
            time.sleep(LOOK_AGAIN)
            self.events.put(Observed(self.now(), rid, None, f"{type(ex).__name__}: {ex}"))
            return
        self.steps.append(Pass(observe=self.now() - t))
        self.screen = obs.screen
        self.log(lx.Who.SCREEN, f"observe {rid}: front {obs.frontmost or 'no window'}, {len(obs.windows)} windows",
                 passing=True, image=obs.image)
        self.events.put(Observed(self.now(), rid, obs))

    def _plan(self, req: Plan) -> None:
        t = self.now()
        planner = self.planner
        planner.writing = self._written
        kind = ""                                  # what the core is told of an error; as it came, it is in the trace
        try:
            d = planner(req)
            error = ""
        except Exception as ex:
            d, error = None, f"{type(ex).__name__}: {ex}"
            kind = trouble(ex, bool(self.core.server), self.answered)
        took = self.now() - t
        with self._telling:
            if self.long == req.request:
                self._show_written(req.request, done=not error, cut=bool(error))
                self.long = None
            self.wrote.pop(req.request, None)
            self.back.add(req.request)
        if self.steps:
            self.steps[-1].plan = took
        if req.request not in self.pending:        # cancelled meanwhile; the core drops it anyway
            self.events.put(Planned(self.now(), req.request, d, error or ""))
            return
        self.answered = self.answered or (not error and planner is self.planner)
        self.log(lx.Who.MODEL, f"{req.request} took {took:.2f}s: " + (error or _describe(d)), passing=not error)
        self.events.put(Planned(self.now(), req.request, d, kind))

    def _check_done(self, c: CheckDone) -> None:
        """A second look at the task the model called done, by the planner's model in a request of its own; one that
        fails, or that this model cannot take, lets the word through, recorded as no look (an error)."""
        t = self.now()
        try:
            (done, why), error = self.planner.check_done(c), ""
        except Exception as ex:
            done, why, error = True, "", f"{type(ex).__name__}: {ex}"
        took = round(self.now() - t, 3)
        self.done_checks.append({"request": c.request, "seconds": took, "done": done, "why": why,
                                 **({"error": error} if error else {})})
        self.log(lx.Who.JUDGE, lx.done_check_line(c.request, took, done, why, error), passing=done and not error)
        self.events.put(DoneChecked(self.now(), c.request, done, why, error))

    def _check_yes(self, c: CheckYes) -> None:
        """Whether the user's words say yes to the step put to them, read by the planner's model in a request of its
        own; a reading that fails, or that this model cannot do, is a no: the step stays the user's."""
        t = self.now()
        try:
            yes, error = self.planner.check_yes(c) is True, ""
        except Exception as ex:
            yes, error = False, f"{type(ex).__name__}: {ex}"
        self.log(lx.Who.JUDGE, lx.yes_check_line(c.request, self.now() - t, yes, c.act, c.answer, error),
                 passing=not error)
        self.events.put(YesChecked(self.now(), c.request, yes, error))

    def _check_talk(self, c: CheckTalk) -> None:
        """Whether words heard with nothing going on were said to somebody else, read by the planner's model in a
        request of its own; a reading that fails takes them as said to Kalino."""
        t = self.now()
        try:
            talk, error = self.planner.heard_talk(c.words), ""
        except Exception as ex:
            talk, error = False, f"{type(ex).__name__}: {ex}"
        self.log(lx.Who.JUDGE, f"{c.request} in {self.now() - t:.2f}s: " + (error or (
            "talk with somebody else" if talk else "said to Kalino")), passing=not error)
        self.events.put(TalkChecked(self.now(), c.request, talk))

    def _look(self, e: Plan) -> None:
        """The watcher on the screen a new plan reads, after the step before it."""
        try:
            now = data_url(e.observation)
            before, self.before = self.before, now
            seen = watch.look(self.watcher, " ".join(e.transcript), e.history, now, before)
        except Exception as ex:
            self.log(lx.Who.JUDGE, f"the watcher did not answer: {type(ex).__name__}: {ex}")
            return
        self.log(lx.Who.JUDGE, watch.seen_line(len(e.history), seen), passing=True, answers=seen.answers,
                 step=len(e.history))

    def _rest_hand(self) -> None:
        """Wait until the user's pointer has been still for HAND_REST (at once when it is)."""
        told = False
        while not self.over and (left := self.hand_at + HAND_REST - time.monotonic()) > 0:
            if not told:
                self.log(lx.Who.RUNTIME, "the mouse is moving: waiting for the hand to rest", passing=True)
                told = True
            time.sleep(left)

    def _heard_out(self, final: bool) -> None:
        """A desktop that hears the user only when asked (the Mac: its key, its menu) stops HEARD_FOR seconds after a
        finished sentence, unless more words come first: one press, one request, and talk not meant for it after
        that goes nowhere."""
        if not offers(self.desktop, "listen"):
            return
        if self.unhear:
            self.unhear.cancel()
            self.unhear = None
        if final:
            self.unhear = threading.Timer(HEARD_FOR, self._stop_hearing)
            self.unhear.daemon = True
            self.unhear.start()

    def _stop_hearing(self) -> None:
        try:
            self.desktop.listen(False, unless_within=HEARD_FOR)    # tapped again since: the next request is begun
        except Exception as ex:
            self.log(lx.Who.RUNTIME, f"could not close the microphone: {type(ex).__name__}: {ex}")

    def _written(self, request: str, text: str, typing: bool) -> None:
        """A plan's reply as far as it has come (the planner's writing): shown in the conversation once it is a long
        one (Long), WRITING_EVERY apart at most."""
        if self.now() - self.told_coming >= COMING_EVERY:
            self.told_coming = self.now()
            self.events.put(Coming(self.now(), request))
        with self._telling:
            self.wrote[request] = (text, typing)
            if request == self.long and self.now() - self.shown_at >= WRITING_EVERY:
                self._show_written(request)

    def _show_written(self, request: str, done: bool = False, cut: bool = False) -> None:
        """How far a long reply has come, in one line of the conversation rewritten as it comes: how much, and its last
        lines in small print under it."""
        text, typing = self.wrote.get(request, ("", False))
        self.shown_at = self.now()
        self._chat("assistant", lx.writing_line(text, typing, done, cut), key=f"{self.mark}-{request}",
                   detail=lx.last_lines(text))

    def _chat(self, who: str, text: str, key: str = "", detail: str = "", tone: str = "") -> None:
        """A line in the conversation panel of a desktop that shows one: see AgentDesktop.chat."""
        if text and offers(self.desktop, "chat"):
            self.desktop.chat(who, text, key=key, detail=detail, **({"tone": tone} if tone else {}))

    def _voice(self, speaking: bool) -> None:
        """Whether the user is speaking, for a desktop whose icon moves with their voice."""
        if offers(self.desktop, "voice"):
            self.desktop.voice(speaking)

    def _subtitle(self, text: str) -> None:
        """The words heard so far, as a subtitle on the screen of a desktop that shows one."""
        if offers(self.desktop, "subtitle"):
            self._spawn(self.desktop.subtitle, text)

    def _execute(self, a: Action) -> None:
        self._rest_hand()
        self.view.still(True)
        t = self.now()
        presses = any(kind in PRESSES for kind, _ in step_parts(a.kind, a.args))
        if presses:
            self.pressing = float("inf")
        try:
            status, reason, look = self._run(a)
        except Exception as ex:                  # always an answer: without one the core waits for good
            status, reason, look = "failed", f"{type(ex).__name__}: {ex}", None
        if presses:
            self.pressing = time.monotonic() + KEYS_ARRIVE
        if self.steps:
            s = self.steps[-1]
            s.act, s.kind, s.label, s.status = self.now() - t, a.kind, a.label, status
        self.log(lx.Who.EXECUTOR, f"{a.action_id} {status}" + (f" ({reason})" if reason else ""),
                 passing=status == "done")
        # held back or left to the user, nothing was done
        if status in ("done", "failed") and a.kind != "wait" and a.action_id != self.core.returning:
            self.view.step(lx.did_line(a.kind, a.target, a.args, a.label), status == "done")
        if look is not None:
            self.screen = look.screen
            # The next plan starts from this look; the screen may still move on from it (see _settle).
            self.steps.append(Pass())
            self.log(lx.Who.SCREEN, f"look first {look.obs_id}: front {look.frontmost or 'no window'}, {len(look.windows)} windows, "
                                    "screen not at rest yet", passing=True, image=look.image)
        self.events.put(Executed(self.now(), a.action_id, status, reason, look=look))
        if look is None:
            self.view.still(False)
        else:                                    # after Executed, so the core knows the look its Settled is about
            self._work(self._settle, a.action_id, name=f"settle {a.action_id}")

    def _admitted(self, a: Action, started: bool = False) -> str:
        """Why the gate holds the action back now ("" when it may start); `started`: before a later step of a batch
        under way (admit), which only for a click asks what is in front."""
        if started and a.kind != "click":
            return admit(self.gate, a, self.now(), "", started=True)
        try:
            return admit(self.gate, a, self.now(), self.desktop.focused_id(), started)
        except Exception as ex:
            return f"focus unknown: {ex}"

    def _run(self, a: Action) -> tuple[str, str, Observation | None]:
        """Run the action if it may: (status, why, the look after it). The gate is asked again right before the
        action touches the screen, since reading the controls under its clicks takes a while (a stop said meanwhile
        holds it back). A click that names what it clicks and misses it goes to the thing of that name near it (see
        aim). A batch goes out a step at a time, the gate asked before each, so a stop holds back all that is left;
        what it held down is let go. The screen comes to rest between two steps only where the next one needs it:
        after a key that may bring up what it goes to (in_place says which do not), where the model put a short wait
        (resting is what that is for, and takes only as long as the screen does), and before a click whose control is
        read again: one the steps before it changed (a page that opened under the click) ends the batch there, for the
        model to look again, as does one that names a control no longer where it goes (_named)."""
        if reason := self._admitted(a):
            return "rejected", reason, None
        if why := self._off_screen(a):
            return "failed", why, None
        seen = self._controls(a)
        if (aimed := self._aimed(a, seen)) is not a:
            a, seen = aimed, self._controls(aimed)
        if why := self._refused(a, seen):
            return "refused", why, None
        parts = step_parts(a.kind, a.args)
        status, reason, look = "done", "", None
        held: list[Action] = []                              # what lets go of each key or button a step holds down
        n = 0
        while n < len(parts):
            kind, args = parts[n]
            r = replace(a, kind=kind, args=args)
            later = n > 0 and kind == "click"
            read = self._controls(r)[0] if later and seen is not None else None
            now = self._whys(r, read) if later and seen is not None else None
            named = self._named(r, read or [], n) if later else None
            moved = (self._whys(named, self._controls(named)[0]) if isinstance(named, Action) and seen is not None
                     else None)
            if why := self._admitted(r if n else a, started=n > 0):        # last: reading the controls takes a moment
                status, reason = "rejected", why
                break

            def changed(now: list[str] | None, r: Action = r, n: int = n) -> str:
                if now is None or now == self._whys(r, seen[n]):
                    return ""
                return CHANGED_UNDER.format(n=n + 1, why=tr(", ").join(now) or "nothing to ask about")
            if why := changed(now) or (named if isinstance(named, str) else "") or changed(moved):
                status, reason = "failed", why
                break
            if isinstance(named, Action):
                r = named
            on = n + 1
            while on < len(parts) and not held and kind not in LETS_GO and parts[on][0] == "wait" \
                    and float(parts[on][1].get("seconds", 1.0)) <= SHORT_WAIT:
                on += 1
            then = parts[on] if on < len(parts) else None
            try:
                if kind == "wait":
                    status, reason = (self._hold if held else self._sit_out)(r, float(args.get("seconds", 1.0)))
                elif then is None and self.look:
                    status, reason, look = self.desktop.execute_look(r, f"{a.action_id}-look", self.now())
                else:
                    rest = (then is None or on > n + 1 or not in_place(kind, args)
                            or (then[0] == "click" and seen is not None))
                    status, reason = self.desktop.execute(r, rest=rest)
                    if not rest and kind == then[0] == "keys":
                        time.sleep(KEY_PACE)
            except Exception as ex:
                status, reason = "failed", f"{type(ex).__name__}: {ex}"
            if status != "done":
                break
            if "x" in r.args and "y" in r.args:
                self.placed = (r.args["x"], r.args["y"])
            if kind in LETS_GO:
                held.append(replace(r, kind=LETS_GO[kind]))
            elif held and kind in LETS_GO.values():
                held.pop()
            n = on
        if status != "done":
            reason = RAN_IN_PART.format(n=n, all=len(parts), why=reason) if n else reason
            for up in reversed(held):
                self.desktop.execute(up, rest=False)
        return status, reason, look

    def _hold(self, r: Action, seconds: float) -> tuple[str, str]:
        """Let `seconds` pass with a key or button down, or as many of them as the gate stays open for the batch."""
        end = self.now() + seconds
        while (left := end - self.now()) > 0 and not self._admitted(r, started=True):
            time.sleep(min(left, 0.05))
        return "done", ""

    def _sit_out(self, r: Action, seconds: float) -> tuple[str, str]:
        """A wait, over as soon as the screen changes; a piece at a time, so that a stop or new words end it."""
        while True:
            t, piece = self.now(), min(seconds, WAIT_PIECE)
            status, reason = self.desktop.execute(replace(r, args={**r.args, "seconds": piece}))
            seconds -= piece
            if status != "done" or seconds <= 0 or self.now() - t < piece or self._admitted(r, started=True):
                return status, reason

    def _named(self, r: Action, under: list, n: int) -> Action | str | None:
        """Whether a later click of a batch still has the control it names where it goes, once the steps before it ran
        and `under` is what is read under its point (judge.aim.found): None where it does, or where nothing near the
        point says what it is (nothing to check), and for a click that names nothing; the click moved where that
        control is near (as aim moves a click); why the batch ends before the click where it is neither
        (NAMED_GONE)."""
        name = str(r.args.get("name") or "").strip()
        if self.screen is None or "x" not in r.args or "y" not in r.args or not name:
            return None
        x, y = r.args["x"], r.args["y"]
        reach = REACH * self.screen.width

        def near() -> list:
            if not offers(self.desktop, "near"):
                return []
            try:
                return list(self.desktop.near(x, y, reach))
            except Exception as ex:
                self.log(lx.Who.RUNTIME, f"cannot read what is near ({x}, {y}): {type(ex).__name__}: {ex}")
                return []
        verdict, to = found(x, y, name, under, near, reach)
        if verdict == "near":
            self._aim_said(r.action_id, (x, y), to)
            return replace(r, args={**r.args, "x": to[0], "y": to[1]})
        return NAMED_GONE.format(n=n + 1, name=repr(name)) if verdict == "gone" else None

    def _aim_said(self, action_id: str, at: tuple, to: tuple) -> None:
        """The trace's line on a click moved onto the thing of its name."""
        self.log(lx.Who.CORE, f"aim {action_id}: ({at[0]}, {at[1]}) -> ({to[0]}, {to[1]}), onto "
                              f"{to[2].role} {to[2].label or to[2].value!r}", passing=True)

    def _aimed(self, a: Action, seen: list[list | None] | None) -> Action:
        """The action with each click that names what it clicks, and is not on a thing of that name, moved onto the
        one near it (see aim); the action itself where none moves, or on a desktop that reads nothing near a point."""
        if not offers(self.desktop, "near") or self.screen is None:
            return a
        reach = REACH * self.screen.width
        given = step_parts(a.kind, a.args)
        parts, moved = [], False
        for (kind, args), under in zip(given, seen or [None] * len(given)):
            name = str(args.get("name") or "").strip() if kind == "click" else ""
            if name and "x" in args and "y" in args and not any(reads_as(name, e) for e in (under or [])[:3]):
                try:
                    to = aim(args["x"], args["y"], name, self.desktop.near(args["x"], args["y"], reach), reach)
                except Exception as ex:
                    self.log(lx.Who.RUNTIME, f"cannot read what is near ({args['x']}, {args['y']}): "
                                             f"{type(ex).__name__}: {ex}")
                    to = None
                if to is not None:
                    self._aim_said(a.action_id, (args["x"], args["y"]), to)
                    args, moved = {**args, "x": to[0], "y": to[1]}, True
            parts.append((kind, args))
        if not moved:
            return a
        if a.kind != "seq":
            return replace(a, args=parts[0][1])
        return replace(a, args={**a.args, "steps": [{**s, "args": args} for s, (_, args) in zip(a.args["steps"], parts)]})

    def _off_screen(self, a: Action) -> str:
        """Why an action may not run ("" when it may): a point it goes to lies off the screen last seen."""
        if self.screen is None:
            return ""
        for _, args in step_parts(a.kind, a.args):
            if "x" in args and "y" in args and not (0 <= args["x"] < self.screen.width
                                                    and 0 <= args["y"] < self.screen.height):
                return OFF_SCREEN
        return ""

    def _controls(self, a: Action) -> list[list | None] | None:
        """The controls under each step of the action, as the desktop's accessibility tree (AT-SPI, the Mac's) reads
        them now: per step, the elements under its click ([] where none is read), None for a step that clicks
        nothing; None for a desktop that reads no controls. A click with no point of its own is where the steps before
        it left the pointer."""
        if not offers(self.desktop, "elements_at"):
            return None
        out: list[list | None] = []
        at = self.placed
        for kind, args in step_parts(a.kind, a.args):
            if "x" in args and "y" in args:
                at = (args["x"], args["y"])
            if kind != "click" or at is None:
                out.append(None)
                continue
            try:
                out.append(list(self.desktop.elements_at(*at)))
            except Exception as ex:
                self.log(lx.Who.RUNTIME, f"cannot read the control at {at}: {type(ex).__name__}: {ex}")
                out.append([])
        return out

    def _whys(self, a: Action, found: list | None) -> list[str]:
        """What a click would do that the user is asked about first, from the controls under it (a button named Send
        or Delete, whatever the model called the step); where nothing is read at the point, from the model's words
        for the step, as the core's check does on a desktop that reads no controls."""
        if found is None:
            return []
        args = step_parts(a.kind, a.args)[0][1] if a.kind != "seq" else {}
        if not found:
            why = refuse(Step("click", args=args, label=a.label), None, asks=self.core.cfg.asks)
            return [why] if why else []
        whys = (refuse(Step("click", args=args), el, asks=self.core.cfg.asks) for el in found)
        return list(dict.fromkeys(w for w in whys if w))

    def _refused(self, a: Action, seen: list[list | None] | None) -> str:
        """Why a click may not run after all ("" when it may), from the controls under each point it clicks: every
        act the action would do is named at once, so a yes is to them all and the user is not asked one after the
        other (a batch that deletes and sends). The acts the user said yes to (Action.yes) run."""
        if seen is None:
            return ""
        parts = step_parts(a.kind, a.args)
        whys = [w for (kind, args), found in zip(parts, seen)
                for w in self._whys(replace(a, kind=kind, args=args), found)]
        why = tr(", ").join(whys)
        return "" if not why or self._yes(a, why) else why

    def _yes(self, a: Action, why: str) -> bool:
        if not same_act(why, a.yes):
            return False
        self.log(lx.Who.RUNTIME, f"{a.action_id}: {why} runs, the user was asked about it and answered")
        return True

    def _settle(self, action_id: str) -> None:
        """Once the screen has come to rest after an action's look: whether it moved on from the look."""
        try:
            moved = self.desktop.settled()
        except Exception as ex:
            moved = True
            self.log(lx.Who.RUNTIME, f"cannot see the screen settle: {type(ex).__name__}: {ex}")
        self.view.still(False)
        self.log(lx.Who.SCREEN, f"settled after {action_id}: " + ("changed again, looking again" if moved
                                                                  else "same as the first look"), passing=True)
        self.events.put(Settled(self.now(), action_id, moved))


def _describe(d: Decision | None) -> str:
    if d is None:
        return "no reply"
    if d.kind == "act" and d.step is not None:
        wrong = check_decision(d)
        return (f"{d.step.kind} {json.dumps(d.step.args, ensure_ascii=False)} {d.step.label!r}"
                + (f" ({wrong})" if wrong else ""))
    return f"{d.kind} {d.text!r}" if d.text else "nothing to do or to say"


def _plain(o):
    if is_dataclass(o):
        return asdict(o)
    return str(o)
