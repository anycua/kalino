"""The task state machine: speech and screen in, one checked action at a time out.

Pure: it never reads a clock, never does I/O, never starts a thread. The
runtime feeds it events and carries out the effects it returns, so offline
replay and the live Mac client drive exactly the same object.

What it guarantees (each one has test cases behind it):
  * At most one operation is in flight: an observation, a plan or an action.
  * New speech, pause, resume and cancel each bump the intent version, and the
    executor gate refuses actions stamped with any other version.
  * A model reply is used only if it answers the plan in flight, for the
    current version, made from an observation no focus change has outdated.
  * Partial speech may only stop the task or bring forward an app the user
    named at the start; everything else waits for a final. With
    commit = "partial" the words still being spoken are planned from too, and
    `early` says what may come of such a plan before the final:
      - "lull": nothing, and nothing else is done while the user speaks (no app
        is brought forward either). A plan is asked for as soon as the user
        falls silent, and its reply stands once the final has the words it read.
      - "probe": a step may run once a probe rates it likely to survive the
        rest of the utterance above a bar set by how cheap the step is to
        undo; answers, choices and typing still wait.
      - "model": the model, told the user is still speaking, decides; the step
        it chooses from the words heard now runs as it is.
    With barge_in, the first words of an utterance that follows another void
    what the earlier one started, and nothing is planned until it is final.
    With settle (an open microphone, whose finals are an endpointer's guess), a
    step costlier to undo than the cheapest kinds runs only once the last spoken
    final has stood that long with no new speech.
  * A stop phrase heard pauses at once, whatever is under way, and nothing is
    sent after it until the user goes on: the rest of the utterance it is in
    starts nothing before its final, which keeps the pause unless words after
    the stop ask for something.
  * If an action's effect cannot be confirmed twice in a row, the task pauses
    and says which step it is stuck on.
  * A plan may start from a look: the screen as an action left it, before it
    came to rest. Its action runs only once the screen has come to rest as the
    look showed it; if the screen moved on, the plan is void and the screen is
    looked at again.
"""
from __future__ import annotations

import json
from dataclasses import dataclass
from typing import Callable

from ..base import lang, lexicon as lx
from ..base.lang import tr
from ..base.lexicon import Trouble
from ..base.frames import glance, same_screen
from ..base.protocol import (ELEMENT_BOUND, Accepted, Action, CancelPlan, CheckDone, CheckTalk, CheckYes, Choice,
    Coming, Control, Decision, Dispatch, DoneChecked, Drop, Executed, FocusChanged, Gate, Link, Long, Observation,
    Observe, Observed, Overlay, Plan, Planned, Probe, Probed, Record, Say, Settled, Show, Speech, Start, StartTimer, Step,
    TalkChecked, Timer, Typed, TypedWords, YesChecked, check_decision, meets, period, switch_step, LONGEST_LOOP)
from ..judge.safety import ACT_KINDS, refuse, same_act, same_step


@dataclass(frozen=True)
class CoreConfig:
    action_ttl: float = 3.0          # an action not started by then is void
    observe_timeout: float = 2.0
    plan_timeout: float = 8.0        # a plan with no sign of its reply for this long is given up (Coming: a sign)
    plan_tries: int = 2              # how many times in all a model that does not answer is asked
    # Seconds a plan may be out with no sign of its reply before the user is told that it takes long; 0: not told. It
    # goes on being waited for: a model may write its whole reply before it sends any of it.
    slow_after: float = 0.0
    # Seconds before the model is asked again when its side was too busy, or failed: one for each further try. Asked at
    # once, it would say the same.
    ask_again: tuple[float, ...] = (10.0, 30.0)
    recheck_delay: float = 0.5       # wait before looking again for an action's effect
    max_check_failures: int = 2
    max_strikes: int = 2             # consecutive plan, observe or action failures
    max_round: int = 24              # steps in a loop (protocol.period) before the core stops as stuck; 0: never
    backoff: tuple[float, ...] = (1.0, 2.0, 4.0)
    max_offline_tries: int = 8
    # Whether the words still being spoken drive the core. "final": they are planned from once they are final.
    # "partial": they are planned from as they come (as `early` says), and an utterance's first words void what the
    # one before it started.
    commit: str = "final"
    barge_in: bool = False           # commit = final: a new utterance's first words void the last one's
                                     # work, and nothing is planned until its final
    # How sure a probe must be before a step planned from unfinished speech
    # runs. Kinds not listed (typing, clicks, set_value) never run early.
    commit_bar: tuple[tuple[str, float], ...] = (
        ("activate_app", 0.5), ("press", 0.5), ("select", 0.5), ("open_with", 0.8))
    probe_timeout: float = 1.0
    settle: float = 0.0              # open microphone: seconds a spoken final stands before a costly step
    # commit = partial: what may come of a plan from words not yet final.
    #   "probe": every change of the words is planned from, and a judge rates each step the plan proposes against
    #   commit_bar; a step it lets through runs at once.
    #   "model": every change of the words is planned from, the planner is told the user is still speaking, and the
    #   step it chooses runs as it is (it may as well choose to wait); a plan in flight when the final comes is not
    #   thrown away.
    #   "lull": think while the user may be done, act once they are. The words are planned from when they fall silent
    #   (Speech.lull), as if they had finished; the reply waits for the final and stands when that has the same words;
    #   when they speak on, it is void. Words still coming are not asked about: they change every 0.3 to 0.5 s, and most
    #   plans from them would be spent for nothing.
    early: str = "probe"
    # early = model: when the words change while a plan from the words before is out, that plan is cancelled and
    # asked again at once on the same picture; off, the plan out comes back first and is then asked again.
    ahead: bool = False
    # commit = partial, early probe or model: seconds the words being spoken hold still before a plan is asked from
    # them; 0 asks at every change (early = lull asks where the user falls silent, with no hold). A plan from words that
    # change again can act on nothing (see _tentative), so asking while they still change is spent for nothing (a
    # recognizer that writes the words anew every 0.3 to 0.5 s left 58 to 77% of the requests of three sessions unused;
    # holding 0.5 s asked 31% fewer). A final is planned at once.
    hold: float = 0.0
    # A finished request leaves the core listening: the next utterance or typed line is a new request. What to do
    # is then its words alone; the planner keeps the earlier ones in its conversation.
    session: bool = False
    # The runtime reads the controls under each click and refuses one named for an act this release does not do
    # (judge.safety): the model's words for a click or press then decide nothing. Without it they do.
    reads_controls: bool = False
    # The kinds of act asked about before a step runs (judge.safety.ACT_KINDS); --dangerously-skip-approvals leaves
    # some or all out.
    asks: tuple[str, ...] = ACT_KINDS
    # The model's word that the task is done goes to the user only after a second look (CheckDone) finds nothing on
    # the screen against the user's words. When it finds something, the model is told and goes on, at most this many
    # times; after that a finding ends the request with it, said to the user. 0: no second look.
    check_done: int = 0
    check_timeout: float = 15.0      # a second look that has not answered by then lets the word through
    # Most of what a microphone that is always on hears may be talk with somebody else. For this many seconds after
    # Kalino's last step or words the user is taken to be speaking to it (four times as many after a question); from
    # then on, with nothing going on, a request of its own reads whether words heard were (CheckTalk), beside the plan
    # made from them, whose reply waits for it, talk_timeout at most. Once some were talk, the next are planned from
    # only when they have been read: a long call beside it costs no plans. 0: not read, all words are for Kalino.
    with_it: float = 0.0
    talk_timeout: float = 3.0
    # Seconds a plan from finished words has been out after which its reply is a long one (a program typed out takes
    # half a minute): the user is shown it being written (Long), and words heard meanwhile wait for it and the step it
    # takes, then go in in the order heard. Asked again from them, it would start over, and again at each word more,
    # and never be written while anyone talks. Words that say stop go in at once. 0: words void it at once, as they
    # void a short one.
    keep_long: float = 0.0


# A request whose turn is over: the model finished it (done) or spoke to the user (replied: an answer, a question, or
# why it could not), or Esc stopped it. In a session the next words are a new request.
OVER = ("done", "replied", "stopped")
QUESTION = tuple(lang.marks("question"))     # what ends one
SAID_AGAIN = 20.0        # seconds in which words taken for talk and said again are for Kalino after all


def _asking(why: str) -> str:
    """What the user is told of a step put to them for their yes (Core._left_to_user)."""
    return tr("This step needs your yes: {why}. Say yes and I will do it, or do it yourself and tell me what is next.",
              why=why)


class Core:
    def __init__(self, session: str, config: CoreConfig | None = None,
                 fast_path: Callable[[str], str | None] | None = None):
        """`fast_path` reads an app to bring forward from words still being said ("open Finder"), before any
        planner; without one, every step comes from a planner."""
        self.session = session
        self.cfg = config or CoreConfig()
        self.fast_path = fast_path
        self.lease = 0
        self.version = 0
        self.controls = 0
        self.paused = False
        self.cancelled = False
        self.halted = False          # session: Esc twice paused all of it, until it is resumed
        self.status = "idle"         # listening working choosing done replied paused stuck offline cancelled stopped halted
        self.segments: list[str] = []
        self.before = 0              # session: utterances the requests before this one had (Plan.first)
        # commit = partial: the utterance being spoken, as far as it is planned from: its words as heard so far, or
        # (early = lull) those the user last fell silent on, "" once they speak on
        self.partial = ""
        self.speaking = False        # an utterance is open: partials heard, no final yet
        self.void = False            # session: the utterance open when Esc stopped the request, none of which counts
        self.esc_stopped = False     # session: the latest Esc stopped a request (the first press of Esc twice)
        self.final_at: float | None = None   # when the last spoken final came (settle)
        self.settling: tuple | None = None   # step, version, element: a costly step waiting out settle
        self.speech_paused = False   # the pause came from a stop phrase the user spoke
        self.stopped: list[str] = [] # the words of the request the user last stopped, for "continue" to take up again
        self.stops_heard = 0         # stop phrases already acted on in the current segment
        self.switched: set[str] = set()      # apps brought forward in this request (fast_path)
        self.obs: Observation | None = None
        self.observing: str | None = None
        self.planning: tuple[str, int, int] | None = None   # request, version, focus epoch
        self.plan_from: tuple[str, ...] = ()                 # transcript the latest plan was made from
        self.plan_partial = False    # its last entry was still being spoken (see _at_lull)
        self.plan_at = 0.0           # when it was asked for
        self.came_at = -float("inf")  # when more of a plan's reply last came
        self.writing: str | None = None    # a long plan (keep_long) out while words wait for it
        self.after: object | None = None   # what its reply set going (its step, or a second look), waited for too
        self.later: list[Speech] = []      # the words heard meanwhile
        self.used = False            # the plan reply being handled was acted on (see _planned)
        self.probing: tuple[str, Step, int, object] | None = None   # request, step, version, element
        self.held: tuple[str, Step, int, object] | None = None      # a probed step told to wait for more words
        self.bar = dict(self.cfg.commit_bar)
        self.acting: Action | None = None
        self.unsettled: str | None = None      # the action whose look the current plan reads: its Settled is due
        self.early_reply: Planned | None = None   # a plan's reply, back before the screen came to rest or, at a lull,
                                                  # before the user was done
        self.want_cycle = False
        self.timer: str | None = None
        self.holding: str | None = None        # the timer that asks from the words being spoken once they hold still
        self.checking: Action | None = None
        self.check_failures = 0
        # A refused step, why, and the window it was in, while the user's answer is awaited; the same once they said
        # yes to it: the model may take it once, in that window.
        self.asked: tuple[str, Step, str] | None = None
        self.yes: tuple[str, Step, str] | None = None
        self.answering: tuple[str, tuple[str, Step, str]] | None = None  # a check on the user's answer out (CheckYes)
        self.after_answer: tuple[float, Decision, int, str] | None = None  # that step retaken meanwhile, its plan
        self.back_to = ""            # the app a step waits for a yes in: the answer was typed elsewhere, in the terminal,
        self.returning = ""          # and it comes back in front before the next look, by this action
        self.with_it = -float("inf")  # until when the user is taken to be speaking to Kalino (CoreConfig.with_it)
        self.whose: dict[str, str] = {}      # the checks out (CheckTalk): each one's request, and the utterance it reads
        self.ours = ""               # the utterance last read to be for Kalino
        self.let_go = ""             # the one last read to be talk, and until when the same words again are for Kalino:
        self.again_until = 0.0       # they were not heeded
        self.talk = ""               # one read to be talk while still being spoken: its final is nothing asked
        self.among = False           # the latest utterance read was talk: there may be more
        self.judging: tuple[str, Decision, int] | None = None   # request, the model's word it is done, version
        self.sent_back = 0           # second looks that sent the task back to the model, since the words last changed
        self.unfinished = ""         # what the latest of them found, for the next plan to carry (Plan.unfinished)
        self.request_from = 0        # session: the history records before the current request's
        self.let_by = -1             # the version whose words the model left alone in the middle of a request (_let_by)
        self.kept = False            # the user took over while they spoke: what they said waits for "continue"
        self.strikes = 0
        self.unanswered = 0          # plans in a row that got no answer from the model's side
        self.slow = False            # the user was told that the model takes long, and it still does
        self.server = ""             # the address of the user's own model server, as the runtime has it; "": hosted
        self.offline_tries = 0
        self.link_back = False       # the model link came back while a request was in flight
        self.focus_epoch = 0
        self.bridge_up = True
        self.history: list[Record] = []
        self.steps_run: list[tuple[str, str]] = []  # the steps since the planner last spoke, to see them go round:
                                                     # each with the picture it was planned from
        self._n = 0
        self._handlers = {
            Start: self._start, Speech: self._speech, Typed: self._typed, Control: self._control,
            Choice: self._choice, Observed: self._observed, Coming: self._coming, Planned: self._planned,
            Probed: self._probed, Executed: self._executed, Settled: self._settled, FocusChanged: self._focus,
            Link: self._link, Timer: self._timer, DoneChecked: self._done_checked, YesChecked: self._yes_checked,
            TalkChecked: self._talk_checked,
        }

    def handle(self, ev) -> list:
        out = self._handled(ev)
        for e in out:
            if isinstance(e, (Dispatch, Say)):
                asks = isinstance(e, Say) and e.text.rstrip().endswith(QUESTION)
                self.with_it = ev.t + self.cfg.with_it * (4 if asks else 1)
        return out

    def _handled(self, ev) -> list:
        if self.later and isinstance(ev, (Typed, Control)):
            return self._let_in() + self._handlers[type(ev)](ev)   # the words heard first, then what came after
        acting, judging = self.acting, self.judging
        out = self._handlers[type(ev)](ev)
        if not self.later:
            return out
        if self.writing is not None:
            if self.planning is not None and self.planning[0] == self.writing:
                return out                   # still being written
            self.writing = None
            if self.acting is not None and self.acting is not acting:
                self.after = self.acting
            elif self.judging is not None and self.judging is not judging:
                self.after = self.judging
        if self.after is not None and self.after in (self.acting, self.judging):
            return out
        return out + self._let_in()

    def _let_in(self) -> list:
        """The words heard while a long reply was written and acted on (keep_long), in the order heard."""
        later, self.later = self.later, []
        self.writing = self.after = None
        self.asked = None                    # said before that reply put its question: no answer to it
        out: list = []
        for ev in later:
            out += self._spoken(ev)
        return out

    # ------------------------------------------------------------ helpers

    def _next(self, prefix: str) -> str:
        self._n += 1
        return f"{prefix}{self._n}"

    def _gate(self) -> Gate:
        return Gate(self.session, self.lease, self.version, self.controls, self.paused, self.cancelled)

    def _idle(self) -> bool:
        return not (self.observing or self.planning or self.probing or self.acting or self.settling or self.judging)

    def _speculating(self) -> bool:
        """commit = partial: all that is in flight reads words still being spoken
        (an observation, a plan from a partial, or a probe of what it proposed)."""
        return (self.cfg.commit == "partial" and self.speaking and not self.acting
                and self.checking is None and (self.planning is None or self.plan_partial))

    def _plan_input(self) -> tuple[tuple[str, ...], bool]:
        """What to plan from, and whether its last entry is still being spoken: the user's words so far; none while
        they speak, which may change what to do, but those of them planned from (commit = partial: as they come, or
        at a lull, when what they said may be all of it)."""
        if self.cfg.commit == "partial" and self.partial and lx.after_last_stop(self.partial):
            return (*self.segments, self.partial), True
        if self.speaking and (self.cfg.commit == "partial" or self.cfg.barge_in):
            return (), False
        return tuple(self.segments), False

    def _said(self) -> tuple[str, ...]:
        """What to plan from (_plan_input)."""
        return self._plan_input()[0]

    def _probes(self) -> bool:
        """commit = partial, early = probe: a judge decides whether a step planned from unfinished speech runs."""
        return self.cfg.commit == "partial" and self.cfg.early == "probe"

    def _at_lull(self) -> bool:
        """early = lull: the plan out was asked for while the user may be done speaking; it acts once they are."""
        return self.plan_partial and self.cfg.early == "lull"

    def _fresh(self) -> bool:
        """Whether the words the latest plan read are those heard now, punctuation and spacing aside. A recognizer's
        revision of them, or more of them, leaves the plan out of date: only one from the words heard now acts."""
        return lx.bare(" ".join(self.plan_from)) == lx.bare(" ".join(self._said()))

    def _bump(self, paused: bool | None = None, cancelled: bool = False) -> list:
        """A new intent version: whatever was planned or sent before it is void."""
        self.version += 1
        if paused is not None:
            self.paused = paused
        if cancelled:
            self.cancelled = True
        out: list = [self._gate()]
        if self.planning:
            out.append(CancelPlan(self.planning[0]))
            self.planning = None
        self.probing = self.held = self.settling = self.judging = self.unsettled = self.early_reply = None
        self.timer = None
        self.unanswered = 0
        self.sent_back, self.unfinished = 0, ""
        return out

    def _wait(self, at: float, name: str) -> list:
        self.timer = self._next(name)
        return [StartTimer(self.timer, at)]

    # ------------------------------------------------------------- speech

    def _start(self, ev: Start) -> list:
        self.status = "listening"
        return [self._gate(), Show(Overlay.LISTENING)]

    def _speech(self, ev: Speech) -> list:
        """Words heard while a long reply is written wait for it (keep_long; see handle), unless they say stop."""
        if self.writing is None and self.after is None:
            p = self.planning
            if not (self.cfg.keep_long and p is not None and not self.plan_partial and not self.paused
                    and not self.cancelled and ev.t - self.plan_at >= self.cfg.keep_long):
                return self._spoken(ev)
            self.writing = p[0]
        self.later.append(ev)
        if lx.count_stops(ev.text):
            self.writing = self.after = None             # in now, the words before them first (handle)
        return []

    def _spoken(self, ev: Speech) -> list:
        if self.cancelled:
            return []
        if self.void:
            # The rest of the utterance starts nothing, and a stop in it stops what is under way all the same (Enter
            # may have set it going again before the user was done speaking).
            heard = lx.count_stops(ev.text)
            stops = heard > self.stops_heard and not self.paused and self._under_way()
            self.stops_heard = max(self.stops_heard, heard)
            if not ev.final:
                return self._pause(by_speech=True) if stops else []
            self.void = self.speaking = False
            self.partial, self.stops_heard = "", 0
            talk, self.talk = self.talk, ""
            if not self.kept or self.halted or lx.says_nothing(ev.text) or lx.bare(ev.text) == talk:
                return []
            self.kept = False
            self.segments.append(ev.text)
            if self.paused:
                return []
            # gone on with before they were done speaking, unless their last words stopped it
            return self._pause(by_speech=True) if lx.ends_on_stop(ev.text) else self._new_intent(ev.t)
        if not ev.final and not self.speaking and lx.says_nothing(ev.text):
            return []                        # a sound, no words yet (um, a cough): nothing to stop or plan for
        if self.halted and not ev.final:     # only a final can lift it (see _final)
            self.speaking = True
            return []
        partial_mode = self.cfg.commit == "partial"
        if ev.final:
            self.final_at = ev.t
            return self._final(ev.t, ev.text, continuing=partial_mode and self.speaking)
        out: list = []
        if not self.speaking:
            if self.cfg.session and self.status in OVER:
                self._next_request()
            self.speaking = True
            if partial_mode or (self.cfg.barge_in and self.segments):
                # A new utterance is a new intent: what was planned or sent for the
                # previous one is void, as a final makes it when waiting for finals.
                out += self._bump()
                self.checking = None
                self.check_failures = self.strikes = 0
        if partial_mode and ev.text:         # an empty partial: speech heard, no word of it yet
            said = "" if lx.says_nothing(ev.text) else ev.text
            # Planned from: every change of the words, or (lull) the words the user fell silent on; not those read to
            # be talk with somebody else (_talk_checked).
            if (ev.lull or self.cfg.early != "lull") and (not self.talk or lx.bare(said) != self.talk):
                self.partial = said
            elif lx.bare(said) != lx.bare(self.partial):
                self.partial = ""            # they speak on: nothing to plan from until they fall silent again
        heard = lx.count_stops(ev.text)
        if heard > self.stops_heard:
            self.stops_heard = heard
            return out + self._pause(by_speech=True)
        if (self.fast_path and not self.segments and not self.paused and not (partial_mode and self.cfg.early == "lull")
                and self.bridge_up and (self._idle() or self._speculating())):
            app = self.fast_path(ev.text)
            if app and app not in self.switched:
                self.switched.add(app)
                # Work started from fewer words is out of date: the switch goes first,
                # and its check starts a fresh cycle on what has been heard by then.
                if self.planning:
                    out.append(CancelPlan(self.planning[0]))
                self.observing = self.planning = self.probing = self.held = None
                step = switch_step(app, lx.switch_label(app))
                return out + self._send(ev.t, step, self.version)
        if not partial_mode:
            return out
        if self.paused:
            # A stop holds for the rest of the utterance it was heard in, however the words in it are written anew:
            # its final says whether words after the stop ask for something (_heard). The next utterance's go on.
            if self.speech_paused and not self.stops_heard and lx.after_last_stop(ev.text):
                return out + self._resume(ev.t)      # spoke again after "wait": go on with the new words
            return out
        if self._said() or not self.talk:
            self.status = "working"
        if self.cfg.hold and self.cfg.early != "lull":
            self.holding = self._next("hold")
            return out + [StartTimer(self.holding, ev.t + self.cfg.hold)]
        return out + self._heard_more(ev.t)

    def _heard_more(self, t: float) -> list:
        """The words being spoken changed (and held still, see hold): ask from them. A plan out from words the user
        fell silent on can act on nothing once they speak on (early = lull): it is void at once."""
        out = self._void("the user spoke on") if self._at_lull() and self.planning and not self._fresh() else []
        if self._idle() and not self._fresh():
            return out + self._cycle(t, "speech")
        return out + self._overtake(t)

    def _typed(self, ev: Typed) -> list:
        if self.cancelled:
            return []
        self.final_at = None
        self.back_to = self.obs.frontmost if self.asked is not None and self.obs else ""
        out = self._final(ev.t, TypedWords(ev.text))
        self.back_to = ""                    # nothing was asked after all
        return out

    def _final(self, t: float, text: str, continuing: bool = False) -> list:
        """`continuing`: the end of an utterance whose words were planned from as they came (commit = partial)."""
        if lx.says_nothing(text):
            return self._no_words(t)
        if self.cfg.session and self.status in OVER:
            self._next_request()
        # Words after a refused step answer it: a request of its own reads whether they say yes (CheckYes), and the
        # model may take that very step once only on a yes (_blocked); later words take the answer back.
        asked, self.asked, self.yes, self.answering, self.after_answer = self.asked, None, None, None, None
        out: list = []
        if asked is not None:
            rid = self._next("y")
            self.answering = (rid, asked)
            out = [CheckYes(rid, asked[0], asked[1].label, _asking(asked[0]), text),
                   StartTimer("yes:" + rid, t + self.cfg.check_timeout)]
        return out + self._heard(t, text, continuing)

    def _heard(self, t: float, text: str, continuing: bool) -> list:
        """The user's finished words, once any answer in them is out to be read (_final)."""
        self.stops_heard = 0
        self.speaking = False
        self.partial = ""
        self.holding = None
        talk, self.talk = self.talk, ""
        if self.halted:
            return self._unhalt() if lx.is_resume(text) else []
        if talk and lx.bare(text) == talk:
            return self._as_before(t)
        if lx.is_resume(text) and self.paused:
            return self._resume(t)
        if lx.is_resume(text) and self.stopped and not self.segments:
            # "continue" once the request the user stopped has ended (it said it stopped, or Esc ended it): it goes on
            self.segments, self.stopped = self.stopped, []
            return self._new_intent(t)
        if lx.ends_on_stop(text):
            # "... wait": keep what was asked, and hold it until "continue" or new words.
            if lx.strip_stops(text):
                self.segments.append(text)
            return self._pause(by_speech=True)
        self.segments.append(text)
        if not continuing or self.paused:
            return self._new_intent(t)
        self.status = "working"
        out: list = []
        settled = self._fresh()                              # the latest plan read these words
        if self.planning and self.plan_partial:
            if self.cfg.early == "model":
                # The model planned while told the user was still speaking. From these words, an action it chose
                # runs, and anything else is planned again from the finished words (see _tentative); from other
                # words it acts on nothing, and is asked again now with ahead, or once it is back.
                return self._overtake(t)
            if settled:                      # the plan out read these very words: it is one from the final
                self.plan_partial = False
                return self._long_after(t) + self._reply_stands()
            out = self._void("the final has other words")    # it read half a sentence; the whole one is here now
        elif settled and (self.probing or self.held) and (self.probing or self.held)[2] == self.version:
            # The step waiting on the judge was planned from these very words: it needs no judge now.
            _, step, version, el = self.probing or self.held
            self.probing = self.held = None
            return self._commit(t, step, version, el)
        return out + self._cycle(t, "final")

    def _next_request(self) -> None:
        """session: the request before is done, and its words are no longer what to do."""
        self.before += len(self.segments)
        self.request_from = len(self.history)
        self.kept = False
        self.segments = []
        self.switched = set()
        self.plan_from = ()
        self.asked = self.yes = self.answering = self.after_answer = None   # asked in the request before

    def _choice(self, ev: Choice) -> list:
        if self.cancelled or self.halted:
            return []
        self.segments.append(TypedWords(tr("Pick number {n}", n=ev.index)))
        self.final_at = None
        return self._new_intent(ev.t)

    def _no_words(self, t: float) -> list:
        """An utterance ended with no words in it (um, a cough): nothing was asked. If words heard on the way
        started anything (or the utterance's start voided what was under way), that is undone: the request before
        it goes on, or with none the core listens."""
        was = self.speaking
        self.speaking, self.partial, self.stops_heard = False, "", 0
        if not was:
            return []
        return self._as_before(t)

    def _as_before(self, t: float) -> list:
        """An utterance that asked nothing is over: the request before it goes on, or with none the core listens."""
        if self.segments and not self.paused and not self.halted and self._under_way():
            return self._new_intent(t)
        return self._nothing_asked()

    def _nothing_asked(self) -> list:
        """Whatever the words heard started is undone, and the core listens."""
        out = self._bump()
        self.want_cycle, self.plan_from = False, ()
        if self.status in ("working", "offline"):
            self.status = "listening"
        return out

    def _new_intent(self, t: float) -> list:
        out = self._bump(paused=False)
        self.status = "working"
        self.checking = None
        self.check_failures = self.strikes = 0
        return out + self._cycle(t, "intent")

    # ----------------------------------------------------------- controls

    def _control(self, ev: Control) -> list:
        self.controls = max(self.controls, ev.seq)
        if self.cancelled:
            return [self._gate()]
        if ev.kind == "cancel" or ev.kind in ("stop", "halt") and not self.cfg.session:
            out = self._bump(cancelled=True)
            self.status = "cancelled"
            self.want_cycle = False
            self.checking = None
            return out + [Show(Overlay.STOPPED), Say(tr("Okay, stopped."))]
        if self.halted:
            return self._unhalt() if ev.kind == "resume" else [self._gate()]
        if ev.kind == "stop":
            return self._stop()
        if ev.kind == "halt":
            return self._halt()
        if ev.kind == "pause":
            # The user's hand (or the pause control) while they speak: the rest of that utterance starts nothing. Its
            # final, taken for a new request, would lift the pause at once; the next utterance can. Its words are kept
            # for when they go on: scrolling the page they talk about must not lose what they said of it.
            self.kept = self.kept or (self.speaking and not self.void)
            self.void = self.void or self.speaking
            return self._pause() if not self.paused else [self._gate()]
        if ev.kind == "resume":
            return self._resume(ev.t)
        return [self._gate()]

    def _pause(self, by_speech: bool = False) -> list:
        if self.paused:
            return []
        out = self._bump(paused=True)
        self.speech_paused = by_speech
        self.stopped = list(self.segments) or self.stopped
        self.status = "paused"
        return out + [Show(Overlay.PAUSED)]

    def _resume(self, t: float) -> list:
        if not self.paused or self.cancelled:
            return [self._gate()]
        out = self._bump(paused=False)
        self.speech_paused = False
        self.checking = None
        self.check_failures = self.strikes = 0
        if not self._said():
            self.status = "listening"
            return out
        self.status = "working"
        return out + [Show(Overlay.RESUMED)] + self._cycle(t, "resume")

    def _stop(self) -> list:
        """Esc in a session: the request under way stops. Whatever was planned or sent for it is void, its words
        (the utterance still being spoken too) are no longer what to do, and the core listens for the next request.
        With none under way there is nothing to say: Esc was for some app's own sake."""
        busy = self._under_way()
        self.esc_stopped = busy
        out = self._bump(paused=False)
        if busy and self.segments:
            self.stopped = list(self.segments)
        self._next_request()
        self.void = busy and self.speaking
        self.partial = "" if busy else self.partial
        self.speech_paused = False
        self.checking = None
        self.check_failures = self.strikes = 0
        self.steps_run = []
        self.want_cycle = False
        if not busy:
            return out
        self.status = "stopped"
        return out + [Show(Overlay.STOPPED), Say(tr("Okay, stopped."))]

    def _halt(self) -> list:
        """Esc twice in a session: the request under way stops and the whole session pauses. Nothing is planned or
        done, and nothing heard is a request, until it is resumed: "continue" said on its own, or the resume control. If
        its first press stopped nothing, and nothing is under way now, it was for some app's own sake: the session
        goes on listening."""
        if not self._under_way() and not self.esc_stopped:
            return self._stop()
        out = self._stop() + self._bump(paused=True)
        self.halted = True
        self.status = "halted"
        return out + [Show(Overlay.HALTED), Say(tr("All paused. Say “continue” to go on."))]

    def _under_way(self) -> bool:
        return self.status not in ("idle", "listening") + OVER

    def _unhalt(self) -> list:
        out = self._bump(paused=False)
        self.halted = False
        self.status = "listening"
        return out + [Show(Overlay.LISTENING), Say(tr("Okay, listening again."))]

    def _stuck(self, why: str, said: str = "") -> list:
        if self.halted or self.status == "stopped":      # what was under way is gone: nothing to be stuck on
            return []
        out = self._pause() if not self.paused else []
        self.status = "stuck"
        return out + [Show(Overlay.STUCK, label=why), Say(said or tr("Stuck on this step: {why}. I have stopped; say it another way, or tell me to go on.", why=why))]

    def _refuse(self, t: float, step: Step, version: int, el, why: str) -> list:
        """A step the model chose that this release leaves to the user (judge.safety). As when the executor refuses
        one, the reply stays in the model's conversation and the history records the step as refused, so the model
        hears why and goes on with what the user asks next; never told, it would take the step again and again."""
        a = self._action(t, step, version, el)
        self.history.append(Record(a, "refused", why))
        self.used = True
        return self._left_to_user(why, step, a.window)

    def _left_to_user(self, why: str, step: Step, window: str) -> list:
        """The user is asked about a refused step: once they answer, the model may take it once, in the window it was
        in (_final, _blocked); else the user does it or says what is next. The session waits on them as when stuck. Words
        they are saying as it is put are no answer to it: the model, planning from them, proposes the step again."""
        self.asked = None if self.speaking else (why, step, window)
        return self._stuck(tr("Needs your yes: {why}", why=why), _asking(why))

    def _blocked(self, step: Step, el) -> str:
        """Why the step may not run (judge.safety), or "": the step the user was asked about and said yes to may."""
        why = refuse(step, el, not self.cfg.reads_controls, self.cfg.asks)
        return "" if self._answered(why, step) else why

    def _answered(self, why: str, step: Step) -> bool:
        return self._yes_for(step) and same_act(why, self.yes[0])

    def _yes_for(self, step: Step) -> bool:
        """Whether the user said yes to this step, in the window in front now (the same point in another window is
        another control)."""
        return (self.yes is not None and same_step(step, self.yes[1])
                and self.yes[2] == (self.obs.focused if self.obs else ""))

    def _answering(self, step: Step) -> bool:
        """Whether the step is the one whose answer is being read: it waits for the reading (_yes_checked), whether
        or not the core finds it needs a yes (where the desktop reads the controls, the runtime decides)."""
        return self.answering is not None and same_step(step, self.answering[1][1])

    def _yes_checked(self, ev: YesChecked) -> list:
        a = self.answering
        if a is None or ev.request != a[0]:
            return []                        # an answer since taken back
        self.answering = None
        self.yes = a[1] if ev.yes and not ev.error else None
        held, self.after_answer = self.after_answer, None
        if held is None or held[2] != self.version:
            return []
        self.used = False
        return self._taken(held[3], self._decide(ev.t, held[1], held[2], held[3]))

    # -------------------------------------------------------------- cycle

    def _cycle(self, t: float, reason: str, look: tuple[str, Observation] | None = None) -> list:
        """Observe, then plan for the current version, once nothing is in flight. With a look (the action it
        followed, and the screen as that action left it), plan from the look at once (see _settled)."""
        if self.cancelled or self.paused or not self._said():
            self.want_cycle = False
            return []
        if not self._idle() or not self.bridge_up:
            self.want_cycle = True
            return []
        self.want_cycle = False
        self.timer = None
        self.unsettled = self.early_reply = None
        if self.back_to:
            self.acting = self._stamped(t, Step("activate_app", args={"app": self.back_to}), self.version)
            self.back_to, self.returning = "", self.acting.action_id
            return [Dispatch(self.acting)]
        reading = self._whose_words(t)
        if self.among and self._unread(self._said()):
            return reading
        if look is not None:
            self.unsettled = look[0]
            return reading + self._seen(t, look[1])
        self.observing = self._next("o")
        return reading + [Observe(self.observing, reason),
                          StartTimer("obs:" + self.observing, t + self.cfg.observe_timeout)]

    def _observed(self, ev: Observed) -> list:
        if ev.request != self.observing:
            return []
        self.observing = None
        if ev.observation is None:
            return self._strike(ev.t, tr("The screen could not be read"))
        return self._seen(ev.t, ev.observation)

    def _seen(self, t: float, observation: Observation) -> list:
        """A new picture of the screen: check the last action's effect on it, then plan."""
        self.obs = observation
        self.want_cycle = False
        if self.cancelled or self.paused or not self._said():
            return []
        if self.checking is not None:
            a = self.checking
            if not meets(observation, a.expect):
                self.check_failures += 1
                if self.check_failures >= self.cfg.max_check_failures:
                    self.checking = None
                    return self._stuck(tr("“{label}” did not take effect", label=a.label))
                return self._wait(t + self.cfg.recheck_delay, "recheck")
            self.checking = None
            self.check_failures = self.strikes = 0
        return self._plan(t)

    def _plan(self, t: float) -> list:
        """Ask the model. A plan at a lull tells it the words are finished, as they may be (_at_lull)."""
        rid = self._next("p")
        self.held = None
        transcript, partial = self._plan_input()
        self.planning = (rid, self.version, self.focus_epoch)
        self.plan_from, self.plan_partial, self.plan_at = transcript, partial, t
        return [Plan(rid, self.version, transcript, self.obs, tuple(self.history), partial and not self._at_lull(),
                     self.before, self.unfinished),
                StartTimer("plan:" + rid, t + self.cfg.plan_timeout)] + ([] if partial else self._long_after(t)) + (
            [StartTimer("slow:" + rid, t + self.cfg.slow_after)] if self.cfg.slow_after else [])

    def _overtake(self, t: float) -> list:
        """early = model with ahead: the words changed while a plan from the words before is out. That plan can act on
        nothing now (see _tentative): it is cancelled, and asked again at once on the same picture, once the words are
        read where they must be (_whose_words)."""
        if not (self.cfg.ahead and self.cfg.early == "model" and self.planning and self.obs is not None
                and self._said() and not self._fresh() and not self.paused
                and not (self.observing or self.probing or self.acting or self.settling or self.unsettled)):
            return []
        out = [CancelPlan(self.planning[0])]
        self.planning = None
        reading = self._whose_words(t)
        if self.among and self._unread(self._said()):
            return out + reading
        return out + reading + self._plan(t)

    def _unread(self, words: tuple[str, ...]) -> bool:
        """Whether one of these utterances is being read for whether it was said to Kalino."""
        return any(lx.bare(w) in self.whose.values() for w in words)

    def _whose_words(self, t: float) -> list:
        """The utterances to plan from are read for whether they were said to Kalino (CoreConfig.with_it), each once:
        those of a request nothing has been done for yet, when none is known to be for it."""
        said = {lx.bare(w): w for w in self._said()}
        if (not self.cfg.with_it or t < self.with_it or self.history[self.request_from:]
                or any(isinstance(w, TypedWords) for w in said.values()) or self.ours in said
                or t < self.again_until and self.let_go in said):
            return []
        out = []
        for bare, words in said.items():
            if bare not in self.whose.values():
                rid = self._next("w")
                self.whose[rid] = bare
                out += [CheckTalk(rid, words), StartTimer("whose:" + rid, t + self.cfg.talk_timeout)]
        return out

    def _talk_checked(self, ev: TalkChecked) -> list:
        """An utterance has been read: one for Kalino is planned from, or the reply that waited for the reading stands; talk
        is dropped, and with it a request made of nothing else."""
        said = self.whose.pop(ev.request, "")
        waited = self.among and self._idle() and self.timer is None      # nothing has been planned from it yet
        if said:
            self.among = ev.talk
        if said and not ev.talk:
            self.ours = said
            if waited:
                return self._cycle(ev.t, "said to it")
        still = bool(self.partial) and lx.bare(self.partial) == said      # it is still being spoken
        rest = [w for w in self.segments if lx.bare(w) != said]
        if not (said and ev.talk) or not still and len(rest) == len(self.segments):
            return self._reply_stands()      # for Kalino, or an utterance since gone on with, or of a request that is over
        self.let_go, self.again_until, self.segments = said, ev.t + SAID_AGAIN, rest
        if still:
            self.talk, self.partial = said, ""
        if rest or self.speaking and not still:
            return self._bump() + self._cycle(ev.t, "talk")
        return self._nothing_asked() + [Show(Overlay.LISTENING)]

    def _long_after(self, t: float) -> list:
        """The plan out is from finished words: its reply may prove a long one (keep_long)."""
        at = self.plan_at + self.cfg.keep_long
        return [StartTimer("long:" + self.planning[0], max(t, at))] if self.cfg.keep_long else []

    def _void(self, why: str) -> list:
        """The plan out can act on nothing any more: it is dropped, its reply too if that is back."""
        rid, reply = self.planning[0], self.early_reply
        self.planning = self.early_reply = None
        return [Drop(rid, why) if reply is not None else CancelPlan(rid)]

    def _reply_stands(self) -> list:
        """What the plan's reply was waiting for has come: it is handled now, if it is back."""
        reply, self.early_reply = self.early_reply, None
        return self._planned(reply) if reply is not None else []

    def _coming(self, ev: Coming) -> list:
        if self.planning and ev.request == self.planning[0]:
            self.came_at = ev.t
        return []

    def _planned(self, ev: Planned) -> list:
        p = self.planning
        current = (p is not None and ev.request == p[0] and p[1] == self.version
                   and p[2] == self.focus_epoch and not self.paused and not self.cancelled)
        if current and (self.unsettled or self._at_lull() or self._unread(self.plan_from)) and not ev.error:
            self.early_reply = ev            # it stands once the screen has come to rest as the look it read showed
            return []                        # it, and the user is done having said what it read, to Kalino
        if not current:
            return [Drop(ev.request, "stale")]
        self.planning = None
        if ev.error:
            return self._plan_error(ev.t, ev.error)
        self.unanswered = 0
        if ev.t - self.plan_at < self.cfg.slow_after:
            self.slow = False
        if ev.decision is None or check_decision(ev.decision):
            return self._strike(ev.t, tr("The model gave an action that does not work"))
        self.used = False
        if self.plan_partial or not self._fresh():
            out = self._tentative(ev.t, ev.decision, p[1])
        else:
            out = self._decide(ev.t, ev.decision, p[1], ev.request)
        return self._taken(ev.request, out)

    def _taken(self, request: str, out: list) -> list:
        """The plan's reply is acted on (used): the planner keeps it, and what it was told is told."""
        if not self.used:
            return out
        self.unfinished = ""
        return [Accepted(request)] + out

    def _tentative(self, t: float, d: Decision, version: int) -> list:
        """A plan made before the user finished, or from words heard before the ones heard now: only an action may
        go ahead, and only from the words heard now. Early = probe: once a probe rates it likely to survive the rest
        of the utterance. Early = model: as the model chose it, told the user was still speaking. Early = lull: none
        (its reply waits for the final, see _planned, and one that comes here has words since gone on with)."""
        if self.status == "offline":
            self.status = "working"
        self.offline_tries = 0
        step = d.step if d.kind == "act" else None
        el = self.obs.element(step.target) if (step is not None and self.obs and step.kind in ELEMENT_BOUND) else None
        if self.cfg.early == "model":
            # Waiting while the user speaks is waiting for their words; words to them wait for the words to end. A
            # plan from words the recognizer has since revised or added to acts on nothing (a plan from "in the map"
            # clicked Start Game once the words had become "search in the address bar").
            if step is None or step.kind == "wait" or not self._fresh() or (
                    step.kind in ELEMENT_BOUND and el is None):
                return self._hold(t)
            if self._answering(step):
                return self._hold(t)
            why = self._blocked(step, el)
            if why:                          # asked about it: the answer is in the words still coming
                return self._hold(t) if self.asked or self.answering else self._refuse(t, step, version, el, why)
            return self._send(t, step, version, el)
        if (not self._probes() or step is None or step.kind not in self.bar
                or (step.kind in ELEMENT_BOUND and el is None) or self._blocked(step, el)):
            return self._hold(t)
        transcript, partial = self._plan_input()
        if not transcript:
            return []                        # nothing left to act on, e.g. it ended on "wait"
        pid = self._next("q")
        self.probing = (pid, step, version, el)
        self.used = True
        return [Probe(pid, version, transcript, partial, self.obs, tuple(self.history), step),
                StartTimer("probe:" + pid, t + self.cfg.probe_timeout)]

    def _probed(self, ev: Probed) -> list:
        q = self.probing
        if q is None or ev.request != q[0]:
            return []
        self.probing = None
        _, step, version, el = q
        if ev.error or ev.p < self.bar[step.kind]:
            self.held = q
            return self._hold(ev.t)
        return self._send(ev.t, step, version, el)

    def _hold(self, t: float) -> list:
        """Wait for more words; plan again at once if they came while this plan was out, or if the user
        finished meanwhile."""
        if not self._fresh():
            return [] if self.holding else self._cycle(t, "speech")     # held: asked once the words hold still
        if self.plan_partial and not self.speaking:
            return self._cycle(t, "final")
        return []

    def _plan_error(self, t: float, error: str) -> list:
        """No answer from the model, and why (lexicon.Trouble): it is asked again where that may help, the user told
        what happened and what comes next; else, and after the last try, the request stops there, with what they can
        do about it. The user's words, whenever they come, start the tries over (_bump). Before they are done speaking
        nothing is said of it: the plan from their finished words meets the same, and says it once."""
        if self.plan_partial:
            return self._hold(t)
        if error in (Trouble.NETWORK, Trouble.DOWN):
            return self._out_of_reach(t, error)
        if error in (Trouble.TIMEOUT, Trouble.BUSY, Trouble.BROKE):
            waits = (0.0,) * (self.cfg.plan_tries - 1) if error == Trouble.TIMEOUT else self.cfg.ask_again
            self.unanswered += 1
            if self.unanswered <= len(waits):
                after = waits[self.unanswered - 1]
                return [Say(lx.again_line(error, after or t - self.plan_at))] + (
                    self._wait(t + after, "again") if after else self._cycle(t, "retry"))
        elif error not in (Trouble.KEY, Trouble.BLIND):      # an answer that could not be used: another may be
            self.strikes += 1
            if self.strikes < self.cfg.max_strikes:
                return self._cycle(t, "retry")
        return self._stuck(lx.trouble_line(error, self.server), lx.gave_up_line(error, self.server))

    def _out_of_reach(self, t: float, error: str) -> list:
        """The model cannot be reached (the network is away, or the user's own server is down): tried again and again,
        a little further apart, until it can, or max_offline_tries is over."""
        self.offline_tries += 1
        if self.offline_tries > self.cfg.max_offline_tries:
            self.offline_tries = 0           # told to go on, it is tried as many times again
            return self._stuck(lx.trouble_line(error, self.server), lx.gave_up_line(error, self.server))
        out = []
        if self.status != "offline":
            self.status = "offline"
            out += [Show(Overlay.OFFLINE), Say(lx.again_line(error, 0, self.server))]
        if self.link_back:
            self.link_back = False
            return out + self._cycle(t, "reconnect")
        delay = self.cfg.backoff[min(self.offline_tries, len(self.cfg.backoff)) - 1]
        return out + self._wait(t + delay, "backoff")

    def _slow(self, t: float) -> list:
        """The plan has been out for slow_after: the user is told, once until a reply comes quicker again, so a model
        that is always slow says it once. Not when the reply is on its way (Coming) or back, nor before they are done
        speaking."""
        if (self.slow or self.plan_partial and self.speaking or self.early_reply is not None
                or self.came_at >= self.plan_at):
            return []
        self.slow = True
        return [Say(tr("The model has not answered yet; it has been {seconds} seconds.",
                       seconds=round(t - self.plan_at)))]

    def _strike(self, t: float, why: str) -> list:
        self.strikes += 1
        if self.strikes >= self.cfg.max_strikes:
            return self._stuck(why)
        return self._cycle(t, "retry")

    def _decide(self, t: float, d: Decision, version: int, request: str = "") -> list:
        if self.status == "offline":
            self.status = "working"
        self.offline_tries = 0
        if d.kind == "act":
            step = d.step
            el = self.obs.element(step.target) if (self.obs and step.kind in ELEMENT_BOUND) else None
            if step.kind in ELEMENT_BOUND and el is None:
                return self._strike(t, tr("The control the model pointed at is not there"))
            if self._answering(step):
                self.after_answer = (t, d, version, request)  # the user's answer is being read: it goes on by it
                return []
            why = self._blocked(step, el)
            if why:
                return self._refuse(t, step, version, el, why)
            if step.kind != "wait":               # waiting (for more words, for a page) is no going round
                self.steps_run.append((json.dumps([step.kind, step.target, step.args], sort_keys=True,
                                                  ensure_ascii=False), self.obs.image if self.obs else ""))
                p, n = period([s for s, _ in self.steps_run])
                if self.cfg.max_round and n * p >= self.cfg.max_round and self._came_back(p):
                    self.steps_run = []
                    return self._stuck(lx.round_line(p, n))
            return self._commit(t, step, version, el)
        self.steps_run = []
        self.strikes = 0
        self.used = True
        out: list = []
        if d.kind == "choose":
            self.status = "choosing"
            return out + [Show(Overlay.CHOOSING, label=d.text, candidates=d.candidates),
                          Say(d.text or lx.choose_prompt(len(d.candidates)))]
        if self._let_by(d, version):
            return self._cycle(t, "not for it")
        if d.kind in ("done", "say") and self._to_check(d):
            rid = self._next("k")
            self.judging = (rid, d, version)
            return [CheckDone(rid, self._said(), self.obs, d.text, d.kind == "say"),
                    StartTimer("judge:" + rid, t + self.cfg.check_timeout)]
        return out + self._last_word(d)

    def _let_by(self, d: Decision, version: int) -> bool:
        """Whether the model, in the middle of a request, does nothing and says nothing about words just heard: they
        were not for it, and it goes on with what it was doing. The same again with no more words is its last word."""
        middle = len(self.segments) > 1 and bool(self.history[self.request_from:])
        if d.kind != "say" or d.text or not middle or self.let_by == version:
            return False
        self.let_by = version
        return True

    def _last_word(self, d: Decision) -> list:
        """The model's last word on the request: it is done, or words to the user (an answer, a question, why not),
        which make it their turn, not Done; no words at all when what was heard was not for it."""
        if d.kind == "done":
            self.status = "done"
            out: list = [Show(Overlay.DONE, label=lx.closing(d.text))]
        else:
            self.status = "replied"
            out = [Show(Overlay.LISTENING)]
        return out + ([Say(d.text)] if d.text else [])

    def _to_check(self, d: Decision) -> bool:
        """Whether the model's word that it is done takes a second look first: not when a step of the request was left
        to the user (the screen shows it undone, and the model is not to take it), nor with no screen or words, nor
        when it did nothing and says nothing."""
        steps = self.history[self.request_from:]
        return bool(self.cfg.check_done and self.obs and self.obs.image and self._said()
                    and (d.text or steps) and not any(r.status == "refused" for r in steps))

    def _done_checked(self, ev: DoneChecked) -> list:
        j = self.judging
        if j is None or ev.request != j[0]:
            return []                        # a look at a request since voided
        self.judging = None
        if ev.done or ev.error:
            return self._last_word(j[1])
        if self.sent_back < self.cfg.check_done:
            self.sent_back += 1
            self.unfinished = ev.why or "?"
            return self._cycle(ev.t, "unfinished")
        return self._last_word(Decision("say", text=tr("I could not get it done as asked: {why}", why=ev.why)))

    def _came_back(self, p: int) -> bool:
        """Whether the screen is back where it was one round (p steps) ago, or a few rounds: steps that go round
        while the screen moves on (arrow keys in a game) are no loop; cmd+tab again and again, two apps taking turns,
        is. A picture that cannot be read counts as the same."""
        try:
            now = glance(self.steps_run[-1][1]) if self.steps_run[-1][1] else None
            return any(same_screen(now, glance(self.steps_run[-1 - k][1]) if self.steps_run[-1 - k][1] else None)
                       for k in range(p, LONGEST_LOOP + 1, p) if len(self.steps_run) > k)
        except (OSError, ValueError):
            return True

    def _commit(self, t: float, step: Step, version: int, el=None) -> list:
        """Send a step planned from what was finally said. With settle, one costlier to undo
        than the cheapest kinds first waits until the last spoken final has stood that long;
        new speech voids it meanwhile."""
        due = None if self.final_at is None else self.final_at + self.cfg.settle
        if (self.cfg.settle and due is not None and t < due
                and self.bar.get(step.kind, 1.0) > min(self.bar.values())):
            self.settling = (step, version, el)
            self.used = True
            return self._wait(due, "settle")
        return self._send(t, step, version, el)

    def _action(self, t: float, step: Step, version: int, el=None) -> Action:
        """The model's step stamped. An answer goes with the first of them after it if that is the step asked about, and
        with no other."""
        yes = self.yes[0] if self._yes_for(step) else ""
        self.yes = None
        if self.answering is not None and not same_step(step, self.answering[1][1]):
            self.answering = self.after_answer = None    # another step first: the answer read later lets nothing run
        return self._stamped(t, step, version, el, yes)

    def _stamped(self, t: float, step: Step, version: int, el=None, yes: str = "") -> Action:
        obs = self.obs
        return Action(
            action_id=self._next("a"), session=self.session, lease=self.lease, version=version,
            obs_id=obs.obs_id if obs else "", window=obs.focused if obs else "",
            kind=step.kind, target=step.target, args=dict(step.args), expect=dict(step.expect),
            expires_at=t + self.cfg.action_ttl, label=step.label or step.kind,
            frame=el.frame if el is not None else None, yes=yes,
        )

    def _send(self, t: float, step: Step, version: int, el=None) -> list:
        a = self._action(t, step, version, el)
        self.acting = a
        self.used = True
        self.stopped = []                    # a step for what was asked since the stop: "continue" is for that now
        if a.kind == "activate_app":
            self.switched.add(a.args["app"])      # the fast path need not bring it forward again
        # No timer: the executor always answers (done, failed on its own timeout, or the link drops), and until it
        # has, the step may still be running, so nothing else is sent (a step sent again would run twice).
        return [Show(Overlay.ACTING, label=lx.caption(a.kind, a.target, a.args, a.label),
                                            frame=a.frame), Dispatch(a)]

    def _executed(self, ev: Executed) -> list:
        a = self.acting
        if a is None or ev.action_id != a.action_id:
            return []
        self.acting = None
        if a.action_id == self.returning:    # no step of the model's: it sees what came of it
            return self._cycle(ev.t, "answered", (a.action_id, ev.look) if ev.look is not None else None)
        status, reason = ev.status, ev.reason
        if status == "refused" and (a.version != self.version or not self._fresh()):
            # The user has said something new meanwhile, or more of the words the step was planned from (commit =
            # partial): that is what to go on with, no question about this step. It did not run, as when the gate
            # holds back a step planned from words before.
            status, reason = "rejected", "stale_version"
        self.history.append(Record(a, status, reason))
        if self.cancelled:
            return []
        if status == "done":
            self.checking = a if a.version == self.version else None
            self.check_failures = 0
            # A look comes before the effect has settled, too soon to check an expected change on: such an action's
            # next picture waits for the screen to come to rest.
            look = (a.action_id, ev.look) if ev.look is not None and not a.expect else None
            return self._cycle(ev.t, "check", look)
        if status == "rejected":
            return self._cycle(ev.t, "rejected")
        if status == "refused":
            return self._left_to_user(reason, Step(a.kind, target=a.target, args=dict(a.args), label=a.label),
                                      a.window)
        return self._strike(ev.t, tr("“{label}” did not work", label=a.label))

    def _settled(self, ev: Settled) -> list:
        """The screen came to rest after the action whose look the current plan reads. As the look showed it: the
        plan stands (its reply, if back already, is handled now). Moved on: the plan is void, look again."""
        if ev.action_id != self.unsettled:
            return []
        self.unsettled = None
        if not ev.moved:
            return self._reply_stands()
        out = self._void("the screen changed again") if self.planning else []
        return out + self._cycle(ev.t, "moved")

    # ------------------------------------------------------------- world

    def _focus(self, ev: FocusChanged) -> list:
        self.focus_epoch += 1
        self.held = None
        # Whatever we were about to check happened in a window that is no
        # longer in front; look again and let the planner start from there.
        self.checking = None
        self.check_failures = 0
        out: list = []
        if self.planning:
            out += self._void("another window came in front")
        elif self.probing:
            self.probing = None
        elif self.observing:
            self.observing = None
        elif self.timer and not self.acting:
            self.timer = None
        else:
            return []
        return out + self._cycle(ev.t, "focus")

    def _link(self, ev: Link) -> list:
        if ev.name == "model":
            if ev.up and self.status == "offline":
                self.timer = None
                self.link_back = not self._idle()
                return [Show(Overlay.ONLINE)] + self._cycle(ev.t, "reconnect")
            return []
        if not ev.up:
            self.bridge_up = False
            out: list = []
            if self.planning:
                out.append(CancelPlan(self.planning[0]))
                self.planning = None
            self.observing = self.unsettled = self.early_reply = self.acting = None
            self.probing = self.held = self.settling = None      # a step waiting to run waits for the next plan
            self.want_cycle = bool(self._said()) and self.status in ("working", "offline")
            return out
        # The Mac minted a new lease: anything sent under the old one is void.
        self.bridge_up = True
        self.lease = ev.lease
        self.observing = None
        self.acting = None
        out = [self._gate()]
        if self.want_cycle or self.status in ("working", "offline"):
            out += self._cycle(ev.t, "reconnect")
        return out

    def _timer(self, ev: Timer) -> list:
        name = ev.timer
        if self.planning and name == "long:" + self.planning[0] and not self.paused:
            return [Long(self.planning[0])]
        if name == self.holding:
            self.holding = None
            return self._heard_more(ev.t)
        if name == self.timer:
            self.timer = None
            if self.settling:
                step, version, el = self.settling
                self.settling = None
                return self._send(ev.t, step, version, el)
            return self._cycle(ev.t, "retry")
        if self.observing and name == "obs:" + self.observing:
            self.observing = None
            return self._strike(ev.t, tr("The screen could not be read"))
        if self.planning and name == "plan:" + self.planning[0] and self.early_reply is None:
            rid, more = self.planning[0], self.cfg.plan_timeout / 3
            if ev.t - self.came_at < more:       # still being written
                return [StartTimer(name, ev.t + more)]
            self.planning = None
            return [CancelPlan(rid)] + self._plan_error(ev.t, Trouble.TIMEOUT)
        if self.planning and name == "slow:" + self.planning[0]:
            return self._slow(ev.t)
        if self.judging and name == "judge:" + self.judging[0]:
            d, self.judging = self.judging[1], None
            return self._last_word(d)
        if self.answering and name == "yes:" + self.answering[0]:
            return self._yes_checked(YesChecked(ev.t, self.answering[0], False, "timeout"))
        if name.startswith("whose:"):
            return self._talk_checked(TalkChecked(ev.t, name.removeprefix("whose:")))
        if self.probing and name == "probe:" + self.probing[0]:
            self.held, self.probing = self.probing, None
            return self._hold(ev.t)
        return []
