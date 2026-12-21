"""Planner on the models of the user's ChatGPT plan, through the Responses API (Sign in with ChatGPT).

The plan's route does not offer OpenAI's computer-use tool, so the computer is a handful of plain functions (click,
drag, move, scroll, type, key, wait, and zoom, a closer look answered here before any action runs) whose points are
pixels of the latest screenshot as sent; a screenshot goes at
most `width` pixels wide and points are scaled back to the screen. Several calls in one reply run in order as one
action. Store is off, so every request carries the whole conversation: the screenshot and the user's words first,
then each reply's items as they came (reasoning encrypted), each call answered with what became of it, and the
screenshot after the action in a user message of its own. A reply with no call is the model's last word to the user.
Speech comes in the way the other planners take it. Once the conversation is long, its older steps are summarized in
the background (planner.compact; the plan's own compaction, or a summary the model writes on a chat API), and after
max_calls steps on one request the planner asks whether to go on.
"""
from __future__ import annotations

import json
import re
import threading
from dataclasses import dataclass, field
from typing import Callable

from ..base.lexicon import (KEY_REFUSED_LINE, NO_CREDIT_LINE, PLAN_LIMIT_LINE, PLAN_REFUSED_LINE, SPEND_LIMIT_LINE,
                            steps_line, unpriced_line)
from ..base.protocol import CheckDone, CheckYes, Decision, Plan, Record, Step
from ..models.chatgpt import LIMIT, ChatGPTClient, PlanError
from ..models.reply import AccountError, Reply
from ..models.spend import SpendCapReached, Unpriced, priced_like
from .brief import (BATCH_TEXT, COLLAPSED, LONGEST_WAIT, LOOK_FIRST, NOT_EXECUTED, SPEECH_TEXT, WATCH_TEXT, ZOOMS, Call, Words,
                    as_action, check_answer, closer, computer, done_question, folded, key_names, laid_out,
                    not_carried_out, number, picture, reply_text, round_and_round, screen_date, spend_of, url_size,
                    yes_answer, yes_question)
from .compact import MAX_STEPS, Compaction, Steps, starts_over

INT = {"type": "integer"}


def _fn(name: str, description: str, props: dict) -> dict:
    return {"type": "function", "name": name, "description": description, "strict": True,
            "parameters": {"type": "object", "properties": props, "required": list(props),
                           "additionalProperties": False}}


FUNCTIONS = [
    _fn("click", "Click at a point.",
        {"x": INT, "y": INT, "button": {"type": "string", "enum": ["left", "right", "middle"]},
         "count": {"type": "integer", "enum": [1, 2, 3]},
         "hold": {"type": "string", "description": 'keys held down during the click, e.g. "ctrl"; "" for none'},
         "name": {"type": "string", "description": 'the text or label of what is clicked, as the screen shows it; "" '
                                                   'when it has none'}}),
    _fn("drag", "Press the left button at one point, move to another and release it.",
        {"x1": INT, "y1": INT, "x2": INT, "y2": INT}),
    _fn("move", "Move the pointer to a point.", {"x": INT, "y": INT}),
    _fn("scroll", "Scroll at a point.",
        {"x": INT, "y": INT, "direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
         "amount": INT}),
    _fn("type", "Type text with the keyboard.", {"text": {"type": "string"}}),
    _fn("key", 'Press a key or a combination of keys, e.g. "enter", "ctrl+s".', {"keys": {"type": "string"}}),
    _fn("wait", "Wait some seconds.", {"seconds": {"type": "number"}}),
    _fn("zoom", "Look closer at an area of the latest screenshot, given by its top-left and bottom-right corners: it "
                "comes back enlarged, from the screen at full resolution. Nothing on the screen changes.",
        {"x0": INT, "y0": INT, "x1": INT, "y1": INT}),
]
BUTTONS = {"left", "right", "middle"}
# What each function cannot run without; the rest has defaults. A provider that does not hold the model to the schema
# lets it leave these out, or call a function it was not given.
NEEDS = {"click": ("x", "y"), "drag": ("x1", "y1", "x2", "y2"), "move": ("x", "y"), "scroll": (), "type": ("text",),
         "key": ("keys",), "wait": (), "zoom": ("x0", "y0", "x1", "y1")}


_TEXT = re.compile(r'"text"\s*:\s*"')
_ESCAPES = {"n": "\n", "t": "\t", "r": "", "b": "", "f": ""}


def to_type(calls: str) -> str:
    """The text a reply's calls type (type's text), read out of their arguments as far as they have come, JSON cut
    anywhere; each call's on a line of its own."""
    out = []
    for m in _TEXT.finditer(calls):
        got, i, n = [], m.end(), len(calls)
        while i < n and calls[i] != '"':
            if calls[i] != "\\":
                got.append(calls[i])
                i += 1
                continue
            e = calls[i + 1:i + 2]
            if e == "u":
                code = calls[i + 2:i + 6]
                if len(code) < 4:
                    break
                got.append(chr(int(code, 16)) if all(c in "0123456789abcdefABCDEF" for c in code) else "")
                i += 6
            elif e:
                got.append(_ESCAPES.get(e, e))
                i += 2
            else:
                break
        out.append("".join(got).encode("utf-16", "surrogatepass").decode("utf-16", "replace"))
    return "\n".join(out)


def chatgpt_system(today: str, width: int, height: int, spoken: bool, mac: bool = False) -> str:
    return (f"You operate {computer(mac)} for the user. What they say is a request to carry out on it: do it yourself "
            "with the computer functions. Points are pixel coordinates in the latest screenshot, which is "
            f"{width}x{height}.\n"
            f"The current date is {today}.\n"
            f"Earlier screenshots may appear as text: {COLLAPSED}\n"
            f"{WATCH_TEXT}\n"
            f"{BATCH_TEXT}\n"
            "When the task is done, or cannot be done, reply in one short sentence without calling a function."
            + ("\n\n" + SPEECH_TEXT if spoken else ""))


@dataclass
class _Turn:
    user: list[dict]           # the input items that asked for the reply ([] once a summary holds them)
    reply: list[dict]          # the reply's items as they came
    seen: int                  # history records there were when it was asked for
    heard: Words               # the words it was asked with
    tokens: int = 0            # the prompt it was asked with, in tokens
    gen: int = 0               # the summary in front of it when it was asked for (Compaction.gen)
    between: list[dict] = field(default_factory=list)   # closer looks before the reply: each reply and its answers

    @property
    def calls(self) -> list[dict]:
        return [i for i in self.reply if i.get("type") == "function_call"]


@dataclass
class ChatGPTPlanner:
    client: ChatGPTClient
    think: str = "on"          # "off" asks for the least reasoning the model takes ("minimal"), else `effort`
    effort: str = "low"
    width: int = 1280          # a screenshot wider than this is shrunk to it
    max_calls: int = MAX_STEPS  # steps on one request (one thing the user asked for) before it asks to go on
    # Every request carries the whole conversation, and a hosted model takes longer the more screenshots it carries
    # (DeepSeek, 12-19: a step 1.3 s at 2.4k prompt tokens, 1.9 s at 20k, the same words out): the latest image_max
    # show, older ones collapse to text, fold at a time, so the cached prefix holds between folds.
    image_max: int = 6
    fold: int = 3
    spoken: bool = False
    mac: bool = False          # the desktop is a Mac: the system prompt says so
    calls: list[Call] = field(default_factory=list)
    warmups: list = field(default_factory=list)       # what VLMPlanner reports; nothing here
    resalted: list = field(default_factory=list)
    capped: bool = False       # the plan turned the session down: it stopped there
    _turns: list[_Turn] = field(default_factory=list)
    _pending: dict = field(default_factory=dict)      # request -> the turn it would add
    _today: str = ""
    _size: tuple[int, int] = (0, 0)
    _folded: int = 0           # screenshots collapsed so far, the first ones
    _summary: Compaction = field(default_factory=Compaction)
    _steps: Steps = field(default_factory=Steps)
    _lock: threading.Lock = field(default_factory=threading.Lock)
    _stops: dict = field(default_factory=dict)        # request -> set once the core gives it up (cancel)
    # Told what a reply has written as it comes: the request, the text its calls type so far (or, with none, its
    # words), and whether that is text to type.
    writing: Callable[[str, str, bool], None] | None = None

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
        pw, ph = url_size(url)
        with self._lock:
            if not self._today:
                self._today, self._size = screen_date(req.observation), (pw, ph)
            self._turns, gone = self._summary.swap(self._turns)
            self._folded = max(0, self._folded - gone)
            if starts_over(self._turns, said.first, self._summary):
                self._turns.clear()
                self._summary.restart()
                self._folded = 0
            if self._steps.of(said.first) >= self.max_calls:
                return Decision("say", text=steps_line(self._steps.of(said.first)))
            user = self._user(url, said, req.history)
            self._folded = folded([1] * (len(self._turns) + 1), self._folded, self.image_max, self.fold)
            items = self._items() + user
            gen = self._summary.gen
        words: list[str] = []
        calls: list[str] = []
        between: list[dict] = []

        def grew(kind: str, piece: str) -> None:
            (calls if kind == "call" else words).append(piece)
            if self.writing is not None:
                typed = to_type("".join(calls))
                self.writing(req.request, typed or "".join(words), bool(typed))

        def ask() -> Reply:
            words.clear()
            calls.clear()
            return self.client.send(instructions=self._system(), items=items + between, tools=FUNCTIONS,
                                    effort=self._effort(), stop=stop, grew=grew)
        try:
            r = ask()
            for _ in range(ZOOMS):         # closer looks answered here, before any action runs
                if stop.is_set() or not any(c.get("name") == "zoom" for c in _calls(r.content)):
                    break
                self.calls.append(_call(req.request, r, self.think != "off"))
                between += r.content + self._closer(r.content, req.observation, (pw, ph))
                r = ask()
        except PlanError as e:
            self.capped = True
            return Decision("say", text=PLAN_LIMIT_LINE if e.code == LIMIT else PLAN_REFUSED_LINE)
        except SpendCapReached as e:
            self.capped = True
            return Decision("say", text=unpriced_line(e.model, priced_like(e.model)) if isinstance(e, Unpriced) else
                            SPEND_LIMIT_LINE)
        except AccountError as e:
            self.capped = True
            return Decision("say", text=NO_CREDIT_LINE if e.why == "credit" else KEY_REFUSED_LINE)
        self.calls.append(_call(req.request, r, self.think != "off"))
        if r.stop == "max_output_tokens":
            raise RuntimeError("the model's reply ran out of tokens")
        s = req.observation.screen
        d = chatgpt_decision(r.content, s.width / pw, s.height / ph, s.width, s.height)
        waiting = req.partial and (d.kind != "act" or d.step is None or d.step.kind == "wait")
        if not waiting and not stop.is_set():          # given up meanwhile: it joins nothing
            with self._lock:
                self._pending[req.request] = _Turn(user, r.content, len(req.history), said, r.prompt_tokens, gen,
                                                   between)
        return d

    def _closer(self, content: list[dict], obs, sent: tuple[int, int]) -> list[dict]:
        """A reply's calls answered when it looks closer: each zoom with the area enlarged (in a user message after
        the answers), each other call not run."""
        out, seen = [], []
        for c in _calls(content):
            if c.get("name") != "zoom":
                out.append(_output(c, LOOK_FIRST))
                continue
            a = _args(c)
            url, said = ("", _fault(c)) if _fault(c) else closer(obs, (a["x0"], a["y0"], a["x1"], a["y1"]), sent,
                                                                self.width)
            out.append(_output(c, said))
            seen += [{"type": "input_image", "image_url": url, "detail": "high"}] if url else []
        return out + ([{"role": "user", "content": seen}] if seen else [])

    def cancel(self, request: str) -> None:
        """The core no longer wants this reply: it stays out of the conversation, and a long one still coming is
        cut off (ChatGPTClient.send's stop), its connection freed for the requests after it."""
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
                sent = self._items(cut)
                self._summary.start(cut, lambda: self._compact(sent))

    def _items(self, cut: int | None = None) -> list[dict]:
        """The conversation as a request carries it: the summary, then each step's input items (the first
        screenshots collapsed) and reply; with `cut`, up to the input items of step `cut`."""
        out = list(self._summary.head)
        for k, t in enumerate(self._turns if cut is None else self._turns[:cut + 1]):
            old = k < self._folded
            out += _collapsed(t.user) if old else t.user
            out += (_collapsed(t.between) if old else t.between) + t.reply if cut is None or k < cut else []
        return out

    def _system(self) -> str:
        return chatgpt_system(self._today, *self._size, self.spoken, self.mac)

    def _effort(self) -> str:
        return "minimal" if self.think == "off" else self.effort

    def _compact(self, items: list[dict]) -> list[dict]:
        """The summary of a conversation (compact.Compaction runs this in its thread)."""
        r, head = self.client.compact(instructions=self._system(), items=items, tools=FUNCTIONS, effort=self._effort())
        self.calls.append(_call("compaction", r, self.think != "off"))
        return head

    def spend(self) -> dict:
        """What the session spent on a paid API; nothing when a subscription pays (no ledger)."""
        ledger = getattr(self.client, "ledger", None)
        return spend_of(self.client.model, self.calls, ledger, self.capped) if ledger is not None else {}

    def check_yes(self, c: CheckYes) -> bool:
        """Whether the user's words say yes to the step put to them (protocol.CheckYes), in a request of its own (the
        functions go along: a chat API may refuse an empty list)."""
        r = self.client.send(instructions="Answer the question.", items=[
            {"role": "user", "content": [{"type": "input_text", "text": yes_question(c)}]}], tools=FUNCTIONS,
            effort="minimal")
        self.calls.append(_call(c.request, r, False))
        return yes_answer(reply_text(r.content), r.stop)

    def check_done(self, c: CheckDone) -> tuple[bool, str]:
        """A second look at the model's last word on a task (protocol.CheckDone): the user's words, its words and the
        screen as it is, in a request of its own; (done, what is left)."""
        r = self.client.send(instructions="Answer the question.", items=[{"role": "user", "content": [
            {"type": "input_image", "image_url": picture(c.observation, self.width), "detail": "high"},
            {"type": "input_text", "text": done_question(c)}]}], tools=FUNCTIONS, effort="minimal")
        self.calls.append(_call(c.request, r, False))
        return check_answer(reply_text(r.content))

    def _user(self, url: str, said: Words, history: tuple[Record, ...]) -> list[dict]:
        """The input items after the conversation so far: each call of the last reply answered, then the screenshot
        with what became of the action when it did not go through or went round, and the words when they changed."""
        picture = {"type": "input_image", "image_url": url, "detail": "high"}
        if not self._turns:
            return [{"role": "user", "content": [picture, {"type": "input_text",
                                                          "text": "Instruction: " + laid_out([said])[0]}]}]
        last = self._turns[-1]
        news = laid_out([last.heard, said])[1]
        words = [{"type": "input_text", "text": news}] if news else []
        calls = last.calls
        if not calls:                                 # the reply before was words to the user: they speak next
            return [{"role": "user", "content": [picture] + words}]
        why = not_carried_out(history[last.seen:])
        if why:
            outputs = [_output(c, why if k == 0 else NOT_EXECUTED) for k, c in enumerate(calls)]
            return outputs + [{"role": "user", "content": [picture] + words}]
        loop = round_and_round(self._run())
        outputs = [_output(c, _fault(c) or "OK") for c in calls]
        note = [{"type": "input_text", "text": loop}] if loop else []
        return outputs + [{"role": "user", "content": [picture] + note + words}]

    def _run(self) -> list[str]:
        """The actions of the replies since the model last spoke to the user, oldest first, as sorted JSON."""
        run: list[str] = []
        for t in reversed(self._turns):
            if not t.calls:
                break
            run[:0] = [json.dumps([c.get("name"), _args(c)], sort_keys=True) for c in t.calls]
        return run


def chatgpt_decision(items: list[dict], sx: float, sy: float, width: float, height: float) -> Decision:
    """The core's decision for one reply: its calls as one action, points scaled from the screenshot to the screen
    by (sx, sy); with no call, its words as the last word to the user."""
    words = "\n".join(c.get("text", "") for i in items if i.get("type") == "message"
                      for c in i.get("content") or [] if c.get("type") == "output_text").strip()
    calls = [i for i in items if i.get("type") == "function_call"]
    if not calls:
        if not words:
            raise RuntimeError("the model's reply holds neither a call nor words")
        return Decision("say", text=words)
    return as_action([s for c in calls if not _fault(c) for s in _steps(c.get("name", ""), _args(c), sx, sy, width,
                                                                         height)], words)


def _fault(call: dict) -> str:
    """Why a call cannot run, for its output; "" when it can."""
    name = call.get("name", "")
    if name not in NEEDS:
        return f"There is no function named {name!r}; nothing was done for this call."
    try:
        a = json.loads(call.get("arguments") or "{}")
    except json.JSONDecodeError:
        a = None
    if not isinstance(a, dict):
        return "The arguments of this call are not a JSON object; nothing was done for this call."
    missing = [k for k in NEEDS[name] if k not in a]
    return f"This call lacks {', '.join(missing)}; nothing was done for this call." if missing else ""


def _calls(items: list[dict]) -> list[dict]:
    return [i for i in items if i.get("type") == "function_call"]


def _args(call: dict) -> dict:
    try:
        a = json.loads(call.get("arguments") or "{}")
    except json.JSONDecodeError:
        return {}
    return a if isinstance(a, dict) else {}


def _steps(name: str, a: dict, sx: float, sy: float, width: float, height: float) -> list[Step]:
    def point(kx: str = "x", ky: str = "y") -> dict:
        if kx not in a or ky not in a:
            return {}
        return {"x": min(max(round(number(a[kx]) * sx), 0), int(width) - 1),
                "y": min(max(round(number(a[ky]) * sy), 0), int(height) - 1)}

    if name == "click":
        hold = "+".join(key_names(a.get("hold", "")))
        button = a.get("button") if a.get("button") in BUTTONS else "left"
        count = max(1, min(int(number(a.get("count"), 1)), 3))
        name = str(a.get("name") or "").strip()
        return [Step("click", args={**point(), "button": button, "count": count, **({"hold": hold} if hold else {}),
                                    **({"name": name} if name else {})})]
    if name == "drag":
        return [Step("move", args=point("x1", "y1")), Step("drag", args=point("x2", "y2"))]
    if name == "move":
        return [Step("move", args=point())]
    if name == "scroll":
        way = str(a.get("direction", "down")).lower()
        n = max(1, int(number(a.get("amount"), 3)))
        return [Step("scroll", args={"amount": n if way in ("up", "right") else -n,
                                     "axis": "h" if way in ("left", "right") else "v", **point()})]
    if name == "type":
        return [Step("type", args={"text": str(a.get("text", ""))})]
    if name == "key":
        return [Step("keys", args={"combo": "+".join(key_names(a.get("keys", "")))})]
    if name == "wait":
        return [Step("wait", args={"seconds": max(0.0, min(number(a.get("seconds"), 1.0), LONGEST_WAIT))})]
    return []


def _collapsed(items: list[dict]) -> list[dict]:
    """A turn's input items with its screenshot as COLLAPSED text."""
    return [{**i, "content": [{"type": "input_text", "text": COLLAPSED} if c.get("type") == "input_image" else c
                              for c in i["content"]]} if isinstance(i.get("content"), list) else i for i in items]


def _output(call: dict, text: str) -> dict:
    return {"type": "function_call_output", "call_id": call.get("call_id", ""), "output": text}


def _call(request: str, r: Reply, think: bool) -> Call:
    """The request for the trace: its reply as the reasoning summary, the words and the calls."""
    parts = []
    for i in r.content:
        if i.get("type") == "reasoning":
            text = " ".join(s.get("text", "") for s in i.get("summary") or [])
            if text:
                parts.append(f"<think>\n{text}\n</think>")
        elif i.get("type") == "message":
            parts += [c.get("text", "") for c in i.get("content") or [] if c.get("type") == "output_text"]
        elif i.get("type") == "function_call":
            parts.append(f"{i.get('name')} {i.get('arguments')}")
    return Call(request, r.seconds, r.prompt_tokens, r.output_tokens, r.cache_read, "\n".join(parts), r.stop, think,
                round(r.first, 3), -1, r.cache_write, round(r.cost, 6), r.model)
