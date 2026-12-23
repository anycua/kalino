"""A planner on a hosted model: all that Claude's (planner.claude) and the others' (planner.chatgpt) have alike.

The conversation only grows: a request carries the steps before it as they went and came, so the API's prompt cache
reads them back, then the screenshot with what became of the last action and the words heard since. A reply the core
acts on joins it, one it gives up leaves no trace. Once it is long, its older steps are summarized in the background
(planner.compact), and after max_calls steps on one request (one thing the user asked for) the planner asks whether to
go on. A closer look (zoom) is answered here, before any action runs. A spending cap reached, or an account or a plan
turned down, ends the session with a line that says so.

The first request carries the user's words so far; what they say after it comes with the next screenshot. Where the
core plans from words still being spoken (CoreConfig.early probe or model), they come as they are recognized, marked as
still being spoken or finished (brief.laid_out), and a reply given while they are that changes nothing on the screen
joins nothing (brief.only_waits).

A planner for one API gives its message format and nothing else: how a request is put (_request), how a reply's calls
are read (_calls, _decide) and answered (_next, _closer), how a reply goes back (_said) and how the trace shows it
(_shown), and how a question of its own is asked (_question). Points are pixels of the screenshot as sent, which goes at
most `width` pixels wide, and are scaled back to the screen.
"""
from __future__ import annotations

import json
import threading
from dataclasses import dataclass, field
from typing import Callable, ClassVar

from ..base.lang import tr
from ..base.lexicon import (KEY_REFUSED_LINE, NO_CREDIT_LINE, PLAN_LIMIT_LINE, PLAN_REFUSED_LINE, REFUSED_LINE,
                            SPEND_LIMIT_LINE, steps_line, unpriced_line)
from ..base.protocol import CheckDone, CheckYes, Decision, Observation, Plan, Record, Step
from ..models.chatgpt import LIMIT, PlanError
from ..models.reply import CUT_SHORT, AccountError, Client, Reply
from ..models.spend import SpendCapReached, Uncounted, Unpriced, priced_like
from .brief import (NOT_EXECUTED, UNFINISHED, ZOOMS, Call, Machine, ModelPlanner, Words, as_action, check_answer,
                    done_question, laid_out, not_carried_out, only_waits, picture, reply_text, round_and_round,
                    screen_date, spend_of, stays_quiet, to_type, url_size, yes_answer, yes_question)
from .compact import MAX_STEPS, Compaction, Steps, starts_over


@dataclass(frozen=True)
class ToolCall:
    """One call of a reply, read out of its API's form."""
    name: str
    args: dict
    raw: dict                  # as it came, for its answer to name
    fault: str = ""            # why it cannot run, as its answer says; "" when it can


@dataclass
class Exchange:
    """One step of the conversation: a request, and the reply the core acted on."""
    user: list[dict]           # the messages that asked for the reply ([] once a summary holds them)
    reply: list[dict]          # the reply's blocks or items as they came
    seen: int                  # history records there were when it was asked for
    heard: Words               # the words it was asked with
    tokens: int = 0            # the prompt it was asked with, in tokens
    gen: int = 0               # the summary in front of it when it was asked for (Compaction.gen)
    between: list[dict] = field(default_factory=list)   # closer looks before the reply: each reply and its answers
    collapsed: bool = False    # its screenshots have gone for good, a line of text in their place


@dataclass
class HostedPlanner(ModelPlanner):
    """The conversation, and what becomes of each request and its reply; the methods that raise NotImplementedError
    are the message format, each API's own."""
    client: Client
    think: str = "on"          # "off" asks for the least thinking the model takes; "on", "auto" leave it to the model
    effort: str = "low"        # how much of it: low, medium, high, xhigh or max
    width: int = 1280          # a screenshot wider than this is shrunk to it
    max_calls: int = MAX_STEPS  # steps on one request (one thing the user asked for) before it asks to go on
    spoken: bool = False
    alongside: bool = False    # spoken words come while they are being said (brief.ALONGSIDE_TEXT)
    machine: Machine = Machine()      # the computer it drives: named in the system prompt, its own calls offered
    runs_on: str = ""          # the model it runs on as the system prompt names it ("deepseek-flash from DeepSeek")
    _turns: list[Exchange] = field(default_factory=list)
    _pending: dict = field(default_factory=dict)      # request -> the step it would add
    _stops: dict = field(default_factory=dict)        # request -> set once the core gives it up (cancel)
    _today: str = ""
    _size: tuple[int, int] = (0, 0)                   # the first screenshot's as sent
    _summary: Compaction = field(default_factory=Compaction)
    _steps: Steps = field(default_factory=Steps)
    _lock: threading.Lock = field(default_factory=threading.Lock)
    who: ClassVar[str] = "the model"                  # the model, as an error names it
    _typing: ClassVar[tuple[str, ...]] = ("type",)    # the tools whose call writes text to type (_telling)

    # ------------------------------------------------------------------ the message format, each API's own

    def _request(self, conversation: list[dict]) -> dict:
        """What a request asks for, as the client's `send` and `compact` take it: the conversation with the system
        prompt, the tools and how to think."""
        raise NotImplementedError

    @staticmethod
    def _calls(reply: list[dict]) -> list[ToolCall]:
        """A reply's calls, each with why it cannot run when it cannot."""
        raise NotImplementedError

    @staticmethod
    def _decide(reply: list[dict], sx: float, sy: float, width: float, height: float) -> Decision:
        """The core's decision for a reply (decided), its points scaled from the screenshot to the screen by
        (sx, sy)."""
        raise NotImplementedError

    def _next(self, url: str, answers: list[tuple[ToolCall, str, bool]], note: str, words: str) -> list[dict]:
        """The messages of the next request: each call of the last reply with its answer (and whether that says it
        did not run), the screenshot, a line on it and the words heard since, where there are any."""
        raise NotImplementedError

    def _closer(self, reply: list[dict], obs: Observation, sent: tuple[int, int]) -> list[dict]:
        """The answers to a reply that looks closer: each zoom with the area enlarged (brief.closer), each other call
        not run."""
        raise NotImplementedError

    def _looks(self, r: Reply, stop: threading.Event) -> bool:
        """Whether a reply's closer look is answered, and the model asked again: not once the request was given up
        (`stop` is set)."""
        return not stop.is_set()

    def _said(self, reply: list[dict]) -> list[dict]:
        """A reply as the messages it goes back as."""
        raise NotImplementedError

    def _shown(self, reply: list[dict]) -> list[str]:
        """A reply as the trace shows it: its thinking, words and calls, in order."""
        raise NotImplementedError

    def _question(self, text: str, url: str = "") -> Reply:
        """The model's answer to a question asked by itself, without thinking, with a picture when there is one."""
        raise NotImplementedError

    def _collapse(self) -> None:
        """Lets older screenshots go before the next request; a planner that keeps them all does nothing."""

    # ------------------------------------------------------------------ a request

    @property
    def address(self) -> str:
        return self.client.url

    def __call__(self, req: Plan) -> Decision:
        stop = threading.Event()
        with self._lock:
            self._stops[req.request] = stop
        try:
            return self._plan(req, stop)
        finally:
            with self._lock:
                self._stops.pop(req.request, None)

    def _plan(self, req: Plan, stop: threading.Event) -> Decision:
        said = Words.of(req)
        url = picture(req.observation, self.width)
        sent = url_size(url)
        with self._lock:
            if not self._today:
                self._today, self._size = screen_date(req.observation), sent
            self._turns = self._summary.swap(self._turns)[0]
            if starts_over(self._turns, said.first, self._summary):
                self._turns.clear()
                self._summary.restart()
            taken = self._steps.of(said.first)
            if taken >= self.max_calls:
                return Decision("say", text=steps_line(taken))
            user = self._user(url, said, req.history, req.unfinished)
            self._collapse()
            conversation = self._conversation() + user
            gen = self._summary.gen
        between: list[dict] = []

        def ask() -> Reply:
            return self.client.send(**self._request(conversation + between), stop=stop, grew=self._telling(req.request))
        try:
            r = ask()
            for _ in range(ZOOMS):         # closer looks answered here, before any action runs
                if not self._looks(r, stop) or not any(c.name == "zoom" for c in self._calls(r.content)):
                    break
                self._record(req.request, r)
                between += self._said(r.content) + self._closer(r.content, req.observation, sent)
                r = ask()
        except (SpendCapReached, AccountError, PlanError) as e:
            self.capped = True
            return Decision("say", text=stop_line(e))
        self._record(req.request, r)
        if r.stop == "refusal":
            return Decision("say", text=REFUSED_LINE)
        if r.stop in CUT_SHORT:
            raise RuntimeError(f"{self.who}'s reply ran out of tokens")
        s = req.observation.screen
        d = self._decide(r.content, s.width / sent[0], s.height / sent[1], s.width, s.height)
        if not only_waits(req, d) and not stop.is_set():          # given up meanwhile: it joins nothing
            with self._lock:
                self._pending[req.request] = Exchange(user, r.content, len(req.history), said, r.prompt_tokens, gen,
                                                      between)
        return d

    def _user(self, url: str, said: Words, history: tuple[Record, ...], unfinished: str) -> list[dict]:
        """The messages after the conversation so far: the screenshot, in answer to the last reply's calls when it
        made some; what became of the action when it did not go through or went round, or what a second look found
        against the model's last word (CheckDone); and the words heard when they changed."""
        if not self._turns:
            return self._next(url, [], "", laid_out([said], self.spoken)[0])
        last = self._turns[-1]
        words = laid_out([last.heard, said], self.spoken)[1]
        calls = self._calls(last.reply)
        if not calls:                                 # the reply before was words to the user: they speak next
            return self._next(url, [], UNFINISHED.format(why=unfinished) if unfinished else "", words)
        why = "" if stays_quiet([c.name for c in calls]) else not_carried_out(history[last.seen:])
        if why:
            return self._next(url, [(c, why if k == 0 else NOT_EXECUTED, True) for k, c in enumerate(calls)], "", words)
        ran = [(c, c.fault or "OK", bool(c.fault)) for c in calls]
        return self._next(url, ran, round_and_round(self._run()), words)

    def _run(self) -> list[str]:
        """The actions of the replies since the model last spoke to the user, oldest first, as sorted JSON; a
        screenshot asked for is none."""
        run: list[str] = []
        for t in reversed(self._turns):
            calls = self._calls(t.reply)
            if not calls or stays_quiet([c.name for c in calls]):
                break
            run[:0] = [json.dumps([c.name, c.args], sort_keys=True) for c in calls if c.fault or c.name != "screenshot"]
        return run

    def _conversation(self, cut: int | None = None) -> list[dict]:
        """The conversation as a request carries it: the summary, then each step's messages and reply; with `cut`, the
        request that asked for step `cut` (up to its own messages)."""
        out = list(self._summary.head)
        for k, t in enumerate(self._turns if cut is None else self._turns[:cut + 1]):
            out += t.user + (t.between + self._said(t.reply) if cut is None or k < cut else [])
        return out

    def _telling(self, request: str) -> Callable[[str, str], None]:
        """Hears one reply as it comes (a client's `grew`) and tells `writing` of it. Only what `type` types is typed
        (_typing): another tool's text is keys to press. An API that does not name the tool gives text to `type`
        alone."""
        words: list[str] = []
        typed: list[str] = []
        tool: list[str] = []

        def grew(kind: str, piece: str) -> None:
            if kind == "tool":
                tool.append(piece)
                return
            if kind == "call" and tool and tool[-1] not in self._typing:
                return
            (typed if kind == "call" else words).append(piece)
            if self.writing is not None:
                text = to_type("".join(typed))
                self.writing(request, text or "".join(words), bool(text))
        return grew

    def _record(self, request: str, r: Reply, aside: bool = False) -> None:
        """A request for the trace; one `aside`, a question of its own, never thinks."""
        self.calls.append(Call(request, r.seconds, r.prompt_tokens, r.output_tokens, r.cache_read,
                               "\n".join(self._shown(r.content)), r.stop, self.think != "off" and not aside,
                               round(r.first, 3), -1, r.cache_write, round(r.cost, 6), r.model))

    # ------------------------------------------------------------------ what becomes of its reply

    def cancel(self, request: str) -> None:
        """The core no longer wants this reply: it stays out of the conversation. One still coming is told so (its
        client may cut it off, or read it to its end when it is paid for either way)."""
        with self._lock:
            self._pending.pop(request, None)
            stop = self._stops.get(request)
        if stop is not None:
            stop.set()

    def accept(self, request: str) -> None:
        """The core acted on this reply: it joins the conversation, and replies asked for alongside it are void. A
        conversation long enough has its older steps summarized, in the background."""
        with self._lock:
            turn = self._pending.pop(request, None)
            self._pending.clear()
            if turn is None:
                return
            self._turns.append(turn)
            self._steps.add(turn.heard.first)
            cut = self._summary.due(self._turns)
            if cut:
                sent = self._conversation(cut)
                self._summary.start(cut, lambda: self._compact(sent))

    def _compact(self, sent: list[dict]) -> list[dict]:
        """The summary of a request as it was sent (compact.Compaction runs this in its thread)."""
        r, head = self.client.compact(**self._request(sent))
        self._record("compaction", r)
        return head

    # ------------------------------------------------------------------ beside the conversation

    def connect(self) -> None:
        self.client.connect()

    def check_yes(self, c: CheckYes) -> bool:
        """Whether the user's words say yes to the step put to them (brief.YES_QUESTION), in a request of its own."""
        r = self._question(yes_question(c))
        self._record(c.request, r, aside=True)
        return yes_answer(reply_text(r.content), r.stop)

    def check_done(self, c: CheckDone) -> tuple[bool, str]:
        """A second look at the model's last word on a task: the user's words, its words and the screen as it is
        (brief.done_question), in a request of its own; (done, what is left)."""
        r = self._question(done_question(c), picture(c.observation, self.width))
        self._record(c.request, r, aside=True)
        return check_answer(reply_text(r.content))

    def spend(self) -> dict:
        ledger = self.client.ledger
        return spend_of(self.client.model, self.calls, ledger, self.capped) if ledger is not None else {}


def decided(who: str, words: str, calls: list[ToolCall], steps: Callable[[ToolCall], list[Step]]) -> Decision:
    """The core's decision for one reply: its calls as one action (several run in order, "seq"), those that cannot run
    left out; with no call, its words as the last word to the user. `steps`: what one call does on the screen."""
    if not calls:
        if not words:
            raise RuntimeError(f"{who}'s reply holds neither a call nor words")
        return Decision("say", text=words)
    if stays_quiet([c.name for c in calls]):
        return Decision("say")
    return as_action([s for c in calls if not c.fault for s in steps(c)], words)


def stop_line(e: SpendCapReached | AccountError | PlanError) -> str:
    """What the user hears when no more requests can be made: why, and what to do about it."""
    if isinstance(e, PlanError):
        return PLAN_LIMIT_LINE if e.code == LIMIT else PLAN_REFUSED_LINE
    if isinstance(e, AccountError):
        return NO_CREDIT_LINE if e.why == "credit" else KEY_REFUSED_LINE
    if isinstance(e, Unpriced):
        return unpriced_line(e.model, priced_like(e.model))
    if isinstance(e, Uncounted):
        return tr("Kalino cannot keep count of what this API costs in {file} ({error}), so it makes no paid calls. "
                  "Stopping here.", file=e.path, error=e.why)
    return SPEND_LIMIT_LINE
