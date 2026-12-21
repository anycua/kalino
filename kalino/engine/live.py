"""Live runtime: the same core on a real clock, a real screen and a real model.

An offline replay puts the core, a simulated Mac and a stand-in model on one virtual clock. Here the
core's effects go to a desktop and a planner that run on worker threads; their answers come back as events on one
queue, and the core's timers run on the wall clock. The executor checks the gate right before an action touches the
screen, in the executor's own thread, as the Mac side does. Esc on the desktop (when the desktop hears keys) and
Ctrl-C here both shut the gate at once and then tell the core: Esc stops the request under way (the run goes on
listening when it is a session), Esc twice pauses the whole session, Ctrl-C ends the run.
"""
from __future__ import annotations

import heapq
import json
import queue
import statistics
import sys
import threading
import time
import uuid
from collections.abc import Sequence
from dataclasses import asdict, dataclass, field, is_dataclass, replace
from pathlib import Path
from typing import Callable, Protocol

from ..base import lexicon as lx
from ..base.frames import data_url
from ..base.lang import tr
from ..judge.gate import GateState, admit
from ..judge import watch
from ..judge.aim import REACH, aim, reads_as
from ..judge.safety import refuse, same_act
from .machine import OVER, Core, CoreConfig
from .terminal import Terminal
from ..base.protocol import (CHANGED_UNDER, OFF_SCREEN, Accepted, Action, CancelPlan, CheckDone, CheckYes, Control,
    Decision, Dispatch, DoneChecked, Drop, Executed, Gate, Long, Observation, Observe, Observed, Overlay, Plan, Planned,
    Planner, Probe, Probed, Say, Screen, Settled, Show, Speech, Start, StartTimer, Step, Timer, Typed, YesChecked,
    step_parts)
from ..models.systemone import SystemOne
from ..voice.qvoice import Heard, Utterance

LIVE_SESSION = "live"
# Real screens and real models are slower than the offline stand-ins: the step timeouts are wider.
LIVE_CORE = CoreConfig(action_ttl=10.0, observe_timeout=15.0, plan_timeout=90.0,
                       max_strikes=3)
# Spoken requests: what is heard so far drives planning, and the model decides whether to act on it yet.
LIVE_VOICE_CORE = replace(LIVE_CORE, commit="partial", early="model", keep_long=4.0)
ENDED = OVER + ("stuck", "cancelled")
ENDS = {"done": "done_at", "replied": "replied_at", "stopped": "stopped_at"}   # how a request's turn ended, and when


def ended_at(request: dict) -> float | None:
    """When a request's turn ended, however it did (ENDS)."""
    return next((request[k] for k in ENDS.values() if k in request), None)
HAND_REST = 0.5      # seconds the user's pointer must have been still before an action goes out
BUSY = ("working", "choosing")  # the core's states in which the user's click or key takes over from it
NOTED = (Overlay.DONE, Overlay.STUCK, Overlay.PAUSED, Overlay.HALTED, Overlay.STOPPED)  # shown in the conversation
HEARD_FOR = 3.0      # seconds after a sentence is finished, with no new words, that the Mac stops hearing the user
WRITING_EVERY = 0.5  # seconds at least between two showings of how far a long reply has come
# Steps after which a batch waits for the screen to rest before its next step: a key may bring up what the next step
# goes to (a search field, a new tab), and keys typed before it is up go elsewhere.
REST_AFTER = ("keys",)


class LiveDesktop(Protocol):
    """A desktop may also offer user_hand(after) -> (moves, presses) | None: how many times the user has moved the
    pointer, clicked, scrolled or typed, and how many of those were clicks, scrolls or keys, answered once the first
    is more than `after` (see Live._watch_hand); user_escapes(after) -> (presses, twice) | None,
    the same for the user's Esc presses, with how many of them were the second of two in quick succession (see
    Live._watch_esc); and execute_look(a, obs_id, t) -> (status,
    reason, look) with settled() -> bool: an action that answers with the screen as it took effect, before the screen
    came to rest, and then whether the screen moved on from that look (see Live._execute); and show(Show): an overlay
    that shows the core's status line and target, with subtitle(text): the words heard so far."""
    def observe(self, obs_id: str, t: float) -> Observation: ...
    def focused_id(self) -> str: ...
    def execute(self, a: Action) -> tuple[str, str]: ...


@dataclass
class Pass:
    """One pass of observe, plan and act, timed for the report."""
    observe: float = 0.0
    plan: float = 0.0
    act: float = 0.0
    kind: str = ""
    label: str = ""
    status: str = ""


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
    def __init__(self, desktop: LiveDesktop, planner: Planner, trace: Path, config: CoreConfig = LIVE_CORE,
                 echo: Callable[[str], None] | None = None, look: bool = False, enter: bool = False,
                 watcher: SystemOne | None = None):
        """`enter`: a line typed in the terminal (Enter) resumes what is paused (see _watch_enter). `watcher`: a
        System One model asked after each action whether the steps go round, get anywhere, or have done what was
        asked (judge.watch); what it says goes in the trace only."""
        self.desktop, self.planner = desktop, planner
        # The terminal's lines: each that stays; one that passes (passing) is the terminal's bottom line, rewritten.
        self.echo: Callable[[str], None] = echo or Terminal()
        self.planners = [planner]                # every planner the run has planned with, the first one first
        self.swap: Planner | None = None         # a model the user picked, to take over once nothing is under way
        self.swap_name = ""
        self.enter = enter
        # Plan from the screen as each action leaves it, before it has come to rest (the desktop must offer it).
        self.look = look and callable(getattr(desktop, "execute_look", None))
        # A desktop that reads the controls under a click checks them here (_refused); the core then leaves the
        # model's words for a click out.
        self.core = Core(LIVE_SESSION, replace(config, reads_controls=callable(getattr(desktop, "elements_at", None))))
        self.gate = GateState()
        self.events: queue.Queue = queue.Queue()
        self.timers: list[tuple[float, int, str]] = []
        self.n = 0
        self.t0 = time.monotonic()
        self.wall = time.time()                  # the same moment on the wall clock, to line the trace up with video
        self.trace = trace.open("a", encoding="utf-8")
        self.steps: list[Pass] = []
        self.screen: Screen | None = None    # the screen as last seen: a point off it is refused (_off_screen)
        self.says: list[str] = []
        self.pending: dict[str, float] = {}      # request or action id -> when it went out
        self.requests: list[dict] = []           # each request: when it was made, heard and done, from the start
        # The user's lines in the conversation panel are keyed by request; the panel outlives a run (the Mac agent
        # keeps it), so the keys carry this run's own mark, or u1 of a new run rewrites u1 of the last.
        self.mark = uuid.uuid4().hex[:6]
        self.long: str | None = None             # the plan whose reply is a long one (Long), shown as it comes
        self.wrote: dict[str, tuple[str, bool]] = {}   # each plan's reply so far: its text, and whether it is to type
        self.shown_at = 0.0                      # when how far the long one has come was last shown
        self.talking = 0                         # spoken requests whose clip is still playing
        self.listening = False                   # a live microphone is being listened to
        self.unheard = False                     # the last utterance was lost (the panel has been told)
        self.early = 0                           # actions that ran before the final came
        self.hand = 0                            # times the user took over (clicked, scrolled or typed)
        self.hand_at = -float("inf")             # when (monotonic) the user's pointer last moved
        self.unhear: threading.Timer | None = None  # stops hearing the user HEARD_FOR after a finished sentence
        self.over = False
        self.watcher = watcher
        self.watched = 0                         # steps the watcher has looked after
        self.before = ""                         # the screen it saw last, as a data URL
        self.done_checks: list[dict] = []        # each second look at a task the model called done (CheckDone)

    def now(self) -> float:
        return time.monotonic() - self.t0

    def log(self, who: str, what: str, passing: bool = False, **extra) -> None:
        """A line of the run, in its trace, and in the terminal: on a line of its own, or, `passing` (words still
        being heard, a plan asked for and dropped, a look), on the bottom line in place of the last that passed
        (Terminal), so a sentence heard and planned from many times is one line there."""
        self.trace.write(json.dumps({"t": round(self.now(), 3), "who": who, "what": what, **extra},
                                    ensure_ascii=False, default=_plain) + "\n")
        self.trace.flush()
        line = f"{self.now():7.2f}s  {who}  {what}"
        if not passing:
            self.echo(line)
        elif callable(getattr(self.echo, "passing", None)):
            self.echo.passing(line)

    # ---------------------------------------------------------------- running

    def run(self, text: str = "", timeout: float = 600.0, speak: Callable[[Heard], dict] | None = None,
            then: Sequence[str | Callable[[Heard], dict]] = (), gap: float = 1.5,
            listen: Callable[[Utterance], None] | None = None) -> Result:
        """Do what the user asks: `text` typed at once, or what `speak` says into a recognizer as it is heard
        (it calls back with each partial and the final, and returns the clip's timing). `then`: more requests,
        typed or spoken, each made `gap` seconds after the one before is done (run the core with session).
        `listen`: a live microphone (voice.hear with its microphone bound), listened to until it ends or the time is
        up; whatever the user says, whenever, goes to the core (run it with session): the words of the request under
        way while it is being worked on, a new request once it is done."""
        self.log(lx.Who.RUNTIME, "start", wall=round(self.wall, 3))
        self.deliver(Start(self.now()))
        if callable(getattr(self.desktop, "user_hand", None)):
            self._spawn(self._watch_hand)
        if callable(getattr(self.desktop, "user_escapes", None)):
            self._spawn(self._watch_esc)
        if self.enter:
            self._spawn(self._watch_enter)
        if listen is not None:
            self.listening = True
            self._spawn(self._hear, listen)
        if speak is not None or text or listen is None:
            self._ask(speak if speak is not None else text)
        left = list(then)
        deadline = self.t0 + timeout
        was = self.core.status
        try:
            while (self.core.status not in ENDED or self.pending or self.talking or left or self.listening) \
                    and not (listen is not None and not self.requests and not self.listening):
                if self.core.status in OVER and self.core.status != was:   # all said so far ended so (more may
                    for r in self.requests:                                  # come in a session)
                        if ended_at(r) is None:
                            r[ENDS[self.core.status]] = round(self.now(), 3)
                was = self.core.status
                if time.monotonic() > deadline:
                    self.log(lx.Who.RUNTIME, "timed out, stopping")
                    self.stop()
                    break
                # Stuck, the core waits for other words; with a live microphone they can still come. Cancelled is
                # the end either way: the core takes no words after it.
                if (self.core.status == "cancelled" or self.core.status == "stuck" and listen is None) \
                        and not self.pending:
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
        self.over = True
        if self.core.status in OVER and self.requests and ended_at(self.requests[-1]) is None:
            self.requests[-1][ENDS[self.core.status]] = round(self.now(), 3)
        self.log(lx.Who.RUNTIME, f"end: {self.core.status}")
        if callable(getattr(self.echo, "close", None)):
            self.echo.close()
        first = self.requests[0] if self.requests else {}
        return Result(self.core.status, self.now(), self.steps, self.says, first if first.get("spoken") else {},
                      self.early, self.hand, self.requests)

    def use(self, planner: Planner, name: str = "") -> None:
        """Plan with `planner` from now on (a model the user picked): it takes over once nothing is under way, so a
        request is planned by one model from its start to its end; any thread."""
        self.swap = planner
        self.swap_name = name

    def _swap(self) -> None:
        """The model the user picked takes over, when one is waiting and nothing is under way."""
        if self.swap is None or self.pending or self.talking or self.core.status in BUSY + ("paused", "halted"):
            return
        self.planner, self.swap = self.swap, None
        self.planners.append(self.planner)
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
            self.log(lx.Who.USER, lx.typed_line(req))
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
        if ev is not None:
            self.deliver(ev)
        while self.timers and self.timers[0][0] <= self.now():
            _, _, name = heapq.heappop(self.timers)
            self.deliver(Timer(self.now(), name))

    def deliver(self, ev) -> None:
        for e in self.core.handle(ev):
            self.effect(e)

    def effect(self, e) -> None:
        if isinstance(e, Gate):
            self.gate.update(e)
        elif isinstance(e, Observe):
            self.pending[e.request] = self.now()
            self._spawn(self._observe, e.request)
        elif isinstance(e, Plan):
            self.pending[e.request] = self.now()
            self.log(lx.Who.CORE, f"plan {e.request} (v{e.version})", passing=True)
            self._spawn(self._plan, e)
            if self.watcher is not None and len(e.history) > self.watched and e.observation.image:
                self.watched = len(e.history)
                self._spawn(self._look, e)
        elif isinstance(e, Probe):
            self.events.put(Probed(self.now(), e.request, 1.0))
        elif isinstance(e, CheckDone):
            self._spawn(self._check_done, e)
        elif isinstance(e, CheckYes):
            self._spawn(self._check_yes, e)
        elif isinstance(e, CancelPlan):
            self.pending.pop(e.request, None)
            if hasattr(self.planner, "cancel"):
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
            # whatever its language.
            said = lx.caption(a.kind, a.target, a.args, "")
            self._chat("assistant", said, detail="" if a.label == said else a.label)
            self._spawn(self._execute, a)
        elif isinstance(e, Show):
            if e.label or e.candidates:
                self.log(lx.Who.OVERLAY, f"{e.status}: {e.label}", passing=True)
            if e.status in NOTED:
                self._chat("note", tr(e.status) + (tr(": {names}", names=e.label) if e.label else ""))
            if callable(getattr(self.desktop, "show", None)):       # a desktop with an overlay (the Mac's) shows it
                self._spawn(self.desktop.show, e)
        elif isinstance(e, Say):
            self.says.append(e.text)
            self._chat("assistant", e.text)
            self.log(lx.Who.ASSISTANT, e.text)
        elif isinstance(e, StartTimer):
            self.n += 1
            heapq.heappush(self.timers, (e.at, self.n, e.timer))
        elif isinstance(e, Drop):
            self.log(lx.Who.CORE, lx.drop_line(e.request, e.reason), passing=True)
        elif isinstance(e, Accepted):
            if hasattr(self.planner, "accept"):
                self.planner.accept(e.request)
        elif isinstance(e, Long):
            self.long = e.request
            self.log(lx.Who.CORE, f"{e.request} is a long reply", passing=True)
            self._show_written(e.request)
        else:
            raise TypeError(f"unknown effect {e!r}")

    def _spawn(self, fn: Callable, *args) -> None:
        threading.Thread(target=fn, args=args, daemon=True).start()

    # ---------------------------------------------------------------- workers

    def _watch_hand(self) -> None:
        """The user's hand. A click, a scroll or a key press while a request is under way takes over: the executor's
        gate shuts at once and the core pauses, as at the pause button (with nothing under way the user is just using
        the computer). The pointer only moving holds the next action until it has been still
        for HAND_REST. An agent that does not tell them apart counts every move as taking over. What the hand did
        before the run does not count."""
        try:
            seen = self.desktop.user_hand(-1)
            while seen is not None and not self.over:
                got = self.desktop.user_hand(seen[0])
                if got is None or self.over:
                    return
                if got[1] > seen[1] and self.core.status in BUSY:
                    self.hand += 1
                    seq = self.gate.control("pause")
                    self.log(lx.Who.USER, "took over (clicked, scrolled or pressed a key)")
                    self.events.put(Control(self.now(), "pause", seq))
                elif got[0] > seen[0]:
                    self.hand_at = time.monotonic()
                seen = got
        except Exception as ex:
            if not self.over:                    # the agent stopping after the run cuts the long poll: no news
                self.log(lx.Who.RUNTIME, f"cannot see the mouse: {type(ex).__name__}: {ex}")

    def _watch_esc(self) -> None:
        """The user pressed Esc: the executor's gate shuts at once and the request under way stops (a session then
        listens for the next one; otherwise the run ends). Esc pressed twice in quick succession pauses the whole
        session: its first press stops the request, as one press does. Presses made before the run do not count."""
        try:
            got = self.desktop.user_escapes(-1)
            while got is not None and not self.over:
                seen, twice = got
                got = self.desktop.user_escapes(seen)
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

    def _watch_enter(self) -> None:
        """A line typed in the terminal (Enter) resumes what is paused: the whole session after Esc twice, or the
        request after the user took the mouse."""
        for _ in sys.stdin:
            if self.over:
                return
            if self.core.halted or self.core.paused:
                seq = self.gate.control("resume")
                self.log(lx.Who.USER, "pressed Enter to go on")
                self.events.put(Control(self.now(), "resume", seq))

    def _listen(self, speak: Callable[[Heard], dict], rec: dict) -> None:
        last = [""]                              # the partial before, to see the words stop changing

        def heard(text: str, final: bool) -> None:
            t = self.now()
            if final:
                rec.update(final_at=round(t, 3), text=text)
            self.log(lx.Who.USER, ("said: " if final else "heard: ") + text, passing=not final)
            self._subtitle(text)
            self.events.put(Speech(t, text, final))
            if not final and text == last[0] and hasattr(self.planner, "warm") and self.planner.warm(text):
                self.log(lx.Who.RUNTIME, "the words held still: warming up as if said", passing=True)
            last[0] = "" if final else text
        try:
            timing = speak(heard)
            opened = timing["started"] - self.t0
            rec.update(opened=round(opened, 3), speech_end=round(opened + timing["speech_end"], 3),
                       closed=round(opened + timing["closed"], 3), endpointed=timing["endpointed"])
        except Exception as ex:
            self.log(lx.Who.RUNTIME, f"recognition failed: {type(ex).__name__}: {ex}")
            if last[0]:                          # the words so far are void: nothing was said
                self.events.put(Speech(self.now(), "", True))
        finally:
            self.talking -= 1

    def _hear(self, listen: Callable[[Utterance], None]) -> None:
        """The live microphone: each utterance it hears is spoken words for the core, a request of its own once
        the first word comes (a sound with no words in it is nothing)."""
        def utterance() -> tuple[Heard, Callable[[dict], None]]:
            started = self.now()
            rec: dict = {}
            last = [""]

            def heard(text: str, final: bool) -> None:
                t = self.now()
                if not rec:
                    if not text:                 # no word yet (or none at all)
                        return
                    rec.update(asked_at=round(started, 3), first_step=len(self.steps), early=0, spoken=True,
                               line=f"u{len(self.requests) + 1}")
                    self.requests.append(rec)
                if final:
                    rec.update(final_at=round(t, 3), text=text)
                self.log(lx.Who.USER, ("said: " if final else "heard: ") + text, passing=not final)
                self._subtitle(text)
                self._chat("user", text, key=f"{self.mark}-{rec['line']}")
                self._heard_out(final)
                self.events.put(Speech(t, text, final))
                if not final and text == last[0] and hasattr(self.planner, "warm") and self.planner.warm(text):
                    self.log(lx.Who.RUNTIME, "the words held still: warming up as if said", passing=True)
                last[0] = "" if final else text

            def done(timing: dict) -> None:
                if timing.get("error"):          # the recognizer is down or broke: said in the panel too, once
                    self.log(lx.Who.RUNTIME, f"this utterance was not recognized: {timing['error']}")
                    if not self.unheard:
                        self._chat("note", tr("Speech recognition failed on that: {error}", error=timing["error"]),
                                   tone="error")
                self.unheard = bool(timing.get("error"))
                if timing.get("error") and rec and "final_at" not in rec:
                    self.events.put(Speech(self.now(), "", True))   # the words so far are void: nothing was said
                if rec:
                    opened = timing["started"] - self.t0
                    rec.update(opened=round(opened, 3), closed=round(opened + timing["closed"], 3),
                               endpointed=timing["endpointed"])
                    if timing.get("speech_end") is not None:
                        rec["speech_end"] = round(opened + timing["speech_end"], 3)
                self.talking -= 1

            self.talking += 1
            return heard, done
        try:
            listen(utterance)
        except Exception as ex:                  # said in the panel too: no more listening this session
            if self.over:                        # the agent closing the stream as the run ends: nothing failed
                return
            self.log(lx.Who.RUNTIME, f"microphone failed: {type(ex).__name__}: {ex}")
            self._chat("note", tr("The microphone stopped ({error}); to speak again, quit (Ctrl-C) and run kalino again",
                                  error=f"{type(ex).__name__}: {ex}"), tone="error")
        finally:
            self.listening = False

    def _observe(self, rid: str) -> None:
        t = self.now()
        try:
            obs = self.desktop.observe(rid, t)
        except Exception as ex:                    # the core times the observation out and strikes
            self.pending.pop(rid, None)
            self.log(lx.Who.SCREEN, f"observing failed: {ex}")
            return
        self.steps.append(Pass(observe=self.now() - t))
        self.screen = obs.screen
        self.pending.pop(rid, None)
        self.log(lx.Who.SCREEN, f"observe {rid}: front {obs.frontmost or 'no window'}, {len(obs.windows)} windows",
                 passing=True, image=obs.image)
        self.events.put(Observed(self.now(), rid, obs))

    def _plan(self, req: Plan) -> None:
        t = self.now()
        planner = self.planner
        if hasattr(planner, "writing"):
            planner.writing = self._written
        try:
            d = planner(req)
            error = ""
        except Exception as ex:
            d, error = None, f"{type(ex).__name__}: {ex}"
        took = self.now() - t
        if self.long == req.request:
            self._show_written(req.request, done=not error)
            self.long = None
        self.wrote.pop(req.request, None)
        if self.steps:
            self.steps[-1].plan = took
        if req.request not in self.pending:        # cancelled meanwhile; the core drops it anyway
            self.events.put(Planned(self.now(), req.request, d, error or ""))
            return
        self.pending.pop(req.request, None)
        self.log(lx.Who.MODEL, f"{req.request} took {took:.2f}s: " + (error or _describe(d)), passing=not error)
        self.events.put(Planned(self.now(), req.request, d, "network" if error.startswith("URLError") else error))

    def _check_done(self, c: CheckDone) -> None:
        """A second look at the task the model called done, by the planner's model in a request of its own; a planner
        that cannot take one, or a look that fails, lets the word through, recorded as no look (an error)."""
        t = self.now()
        check = getattr(self.planner, "check_done", None)
        try:
            done, why = check(c) if callable(check) else (True, "")
            error = "" if callable(check) else "this model cannot take a second look"
        except Exception as ex:
            done, why, error = True, "", f"{type(ex).__name__}: {ex}"
        took = round(self.now() - t, 3)
        self.done_checks.append({"request": c.request, "seconds": took, "done": done, "why": why,
                                 **({"error": error} if error else {})})
        self.log(lx.Who.JUDGE, lx.done_check_line(c.request, took, done, why, error), passing=done and not error)
        self.events.put(DoneChecked(self.now(), c.request, done, why, error))

    def _check_yes(self, c: CheckYes) -> None:
        """Whether the user's words say yes to the step put to them, read by the planner's model in a request of its
        own; a planner that cannot read them, or a reading that fails, is a no: the step stays the user's."""
        t = self.now()
        check = getattr(self.planner, "check_yes", None)
        try:
            yes, error = (check(c) is True, "") if callable(check) else (False, "this model cannot read the answer")
        except Exception as ex:
            yes, error = False, f"{type(ex).__name__}: {ex}"
        self.log(lx.Who.JUDGE, lx.yes_check_line(c.request, self.now() - t, yes, c.act, c.answer, error),
                 passing=not error)
        self.events.put(YesChecked(self.now(), c.request, yes, error))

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
        if not callable(getattr(self.desktop, "listen", None)):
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
        self.wrote[request] = (text, typing)
        if request == self.long and self.now() - self.shown_at >= WRITING_EVERY:
            self._show_written(request)

    def _show_written(self, request: str, done: bool = False) -> None:
        """How far a long reply has come, in one line of the conversation rewritten as it comes: how much, and its last
        lines in small print under it."""
        text, typing = self.wrote.get(request, ("", False))
        self.shown_at = self.now()
        self._chat("assistant", lx.writing_line(text, typing, done), key=f"{self.mark}-{request}",
                   detail=lx.last_lines(text))

    def _chat(self, who: str, text: str, key: str = "", detail: str = "", tone: str = "") -> None:
        """A line in the conversation panel of a desktop that shows one (the Mac's): see MacDesktop.chat."""
        if text and callable(getattr(self.desktop, "chat", None)):
            self.desktop.chat(who, text, key=key, detail=detail, **({"tone": tone} if tone else {}))

    def _subtitle(self, text: str) -> None:
        """The words heard so far, as a subtitle on the screen of a desktop that shows one (the Mac's)."""
        if callable(getattr(self.desktop, "subtitle", None)):
            self._spawn(self.desktop.subtitle, text)

    def _execute(self, a: Action) -> None:
        self._rest_hand()
        t = self.now()
        status, reason, look = self._run(a)
        if self.steps:
            s = self.steps[-1]
            s.act, s.kind, s.label, s.status = self.now() - t, a.kind, a.label, status
        self.log(lx.Who.EXECUTOR, f"{a.action_id} {status}" + (f" ({reason})" if reason else ""),
                 passing=status == "done")
        if look is not None:
            self.screen = look.screen
            # The next plan starts from this look; the screen may still move on from it (see _settle).
            self.steps.append(Pass())
            self.log(lx.Who.SCREEN, f"look first {look.obs_id}: front {look.frontmost or 'no window'}, {len(look.windows)} windows, "
                                    "screen not at rest yet", passing=True, image=look.image)
            self.pending[a.action_id + ":rest"] = self.now()
        self.pending.pop(a.action_id, None)
        self.events.put(Executed(self.now(), a.action_id, status, reason, look=look))
        if look is not None:                     # after Executed, so the core knows the look its Settled is about
            self._spawn(self._settle, a.action_id)

    def _admitted(self, a: Action) -> str:
        """Why the gate holds the action back now ("" when it may start)."""
        try:
            return admit(self.gate, a, self.now(), self.desktop.focused_id())
        except Exception as ex:
            return f"focus unknown: {ex}"

    def _run(self, a: Action) -> tuple[str, str, Observation | None]:
        """Run the action if it may: (status, why, the look after it). The gate is asked again right before the
        action touches the screen, since reading the controls under its clicks takes a while (a stop said meanwhile
        holds it back). A click that names what it clicks and misses it goes to the thing of that name near it (see
        aim). A batch whose later steps click, or that presses keys before its last step, runs one step at a time,
        each coming to rest before the next: before each later click the gate is asked again and the control under
        it read again, and a control that the steps before it changed (a page that opened under the click) ends the
        batch there, for the model to look again."""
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
        apart = a.kind == "seq" and (seen is not None and any(k == "click" for k, _ in parts[1:])
                                     or any(k in REST_AFTER for k, _ in parts[:-1]))
        runs = [replace(a, kind=k, args=args) for k, args in parts] if apart else [a]
        status, reason, look = "done", "", None
        for n, (r, part) in enumerate(zip(runs, seen or [None] * len(runs))):
            if reason := self._admitted(a):
                return "rejected", reason, None
            if n and seen is not None and r.kind == "click" and \
                    (now := self._whys(r, self._controls(r)[0])) != self._whys(r, part):
                return "failed", CHANGED_UNDER.format(n=n + 1, why=tr(", ").join(now) or "nothing to ask about"), None
            try:
                if self.look and n == len(runs) - 1:
                    status, reason, look = self.desktop.execute_look(r, f"{a.action_id}-look", self.now())
                else:
                    status, reason = self.desktop.execute(r)
            except Exception as ex:
                return "failed", f"{type(ex).__name__}: {ex}", None
            if status != "done":
                return status, reason, None
        return status, reason, look

    def _aimed(self, a: Action, seen: list[list | None] | None) -> Action:
        """The action with each click that names what it clicks, and is not on a thing of that name, moved onto the
        one near it (see aim); the action itself where none moves, or on a desktop that reads nothing near a point."""
        look = getattr(self.desktop, "near", None)
        if look is None or self.screen is None:
            return a
        reach = REACH * self.screen.width
        given = step_parts(a.kind, a.args)
        parts, moved = [], False
        for (kind, args), under in zip(given, seen or [None] * len(given)):
            name = str(args.get("name") or "").strip() if kind == "click" else ""
            if name and "x" in args and "y" in args and not any(reads_as(name, e) for e in (under or [])[:3]):
                try:
                    to = aim(args["x"], args["y"], name, look(args["x"], args["y"], reach), reach)
                except Exception as ex:
                    self.log(lx.Who.RUNTIME, f"cannot read what is near ({args['x']}, {args['y']}): "
                                             f"{type(ex).__name__}: {ex}")
                    to = None
                if to is not None:
                    self.log(lx.Who.CORE, f"aim {a.action_id}: ({args['x']}, {args['y']}) -> ({to[0]}, {to[1]}), onto "
                                          f"{to[2].role} {to[2].label or to[2].value!r}", passing=True)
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
        nothing; None for a desktop that reads no controls."""
        lookup = getattr(self.desktop, "elements_at", None)
        if lookup is None:
            return None
        out: list[list | None] = []
        for kind, args in step_parts(a.kind, a.args):
            if kind != "click" or "x" not in args or "y" not in args:
                out.append(None)
                continue
            try:
                out.append(list(lookup(args["x"], args["y"])))
            except Exception as ex:
                self.log(lx.Who.RUNTIME, f"cannot read the control at ({args['x']}, {args['y']}): {type(ex).__name__}: {ex}")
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
        self.pending.pop(action_id + ":rest", None)
        self.log(lx.Who.SCREEN, f"settled after {action_id}: " + ("changed again, looking again" if moved
                                                                  else "same as the first look"), passing=True)
        self.events.put(Settled(self.now(), action_id, moved))


def _describe(d: Decision | None) -> str:
    if d is None:
        return "no reply"
    if d.kind == "act" and d.step is not None:
        return f"{d.step.kind} {json.dumps(d.step.args, ensure_ascii=False)} {d.step.label!r}"
    return f"{d.kind} {d.text!r}"


def _plain(o):
    if is_dataclass(o):
        return asdict(o)
    return str(o)
