"""Planner on Claude through Anthropic's API, in Anthropic's own computer-use loop (computer_toolset_20260801).

The toolset goes in the request's tools; the first request carries the screenshot and the user's words, and Claude
answers with calls to the toolset's members (left_click, type, key, scroll ...), often several in one reply, which
run in order as one action. The next request answers each call with a tool_result, the last one carrying the
screenshot after them, and says what became of the action when it did not go through, or when the latest actions go
round in a loop. A reply with no call is Claude's last word to the user.

Points are pixels of the screenshot as sent, scaled back to the screen. A screenshot goes at most `width` pixels
wide: 1280 is the size Anthropic recommends for a desktop, and turns 1920x1080 into 1280x720. The conversation only
grows: replies go back as they came, thinking blocks included (the API checks them against the conversation they were
made in), so a request reads everything before its new turn from the prompt cache. Once it is long, Claude summarizes
its older steps in the background (planner.compact: compaction on demand, cut at the end of a request already sent,
where the API keeps the thinking after it valid), which keeps a prompt far under the 100,000 tokens above which Claude
Haiku 5.5 costs five times as much. After max_calls steps on one request (one thing the user asked for) it asks
whether to go on.

The planner answers calls with what the desktop does. A zoom is answered here, before any action runs: the area cut
from the screen's full picture, enlarged (brief.closer). The desktop does not report where the pointer is, so
cursor_position is switched off; hold_key runs as key_down, wait, key_up. Speech comes in the way
VLMPlanner takes it: the first message carries the words heard by then, and when they change, the next screenshot
comes with them, marked as still being spoken or finished.
"""
from __future__ import annotations

import json
import threading
from dataclasses import dataclass, field

from ..base.lexicon import KEY_REFUSED_LINE, NO_CREDIT_LINE, REFUSED_LINE, SPEND_LIMIT_LINE, steps_line, unpriced_line
from ..base.protocol import CheckDone, CheckYes, Decision, Plan, Record, Step
from ..models.claude import ClaudeClient
from ..models.reply import AccountError, Reply
from ..models.spend import SpendCapReached, Unpriced, priced_like
from .brief import (BATCH_TEXT, CLICKS, LONGEST_WAIT, LOOK_FIRST, NOT_EXECUTED, NOTHING_THERE, SPEECH_TEXT, WATCH_TEXT, ZOOMS, Call,
                    Words, as_action, check_answer, closer, computer, done_question, key_names, laid_out, not_carried_out, number, picture, reply_text,
                    round_and_round, screen_date, spend_of, url_size, yes_answer, yes_question)
from .compact import MAX_STEPS, Compaction, Steps, starts_over

TOOLS = [{"type": "computer_toolset_20260801", "configs": {"cursor_position": {"enabled": False}}}]
# The toolset's members this planner runs. A model may still call another name (the toolset's own, "computer"): that
# call comes without toolset_name, runs nothing, and its result says there is no such tool.
MEMBERS = frozenset({*CLICKS, "left_click_drag", "mouse_move", "left_mouse_down", "left_mouse_up", "scroll",
                     "type", "key", "hold_key", "wait", "screenshot"})


def thinking_for(model: str, think: str) -> dict:
    """The request's thinking setting. With thinking off: Haiku 5.5 takes it disabled (at effort high or below);
    Sonnet 5.5 refuses that and thinks only between tool calls instead; Opus 5.5 and Fable always think (effort is
    their only control), so they keep adaptive thinking."""
    on = {"type": "adaptive", "display": "summarized"}
    if think != "off":
        return on
    if "sonnet-5-5" in model:
        return {"type": "between_tools"}
    if "opus-5-5" in model or "fable" in model or "mythos" in model:
        return on
    return {"type": "disabled"}

def claude_system(today: str, spoken: bool, mac: bool = False) -> str:
    """The system prompt; the API puts its own computer-use instructions ahead of it."""
    return (f"You operate {computer(mac)} for the user. What they say is a request to carry out on it: do it yourself "
            "with the computer tool.\n"
            f"The current date is {today}.\n"
            f"{WATCH_TEXT}\n"
            f"{BATCH_TEXT}\n"
            "When the task is done, or cannot be done, reply in one short sentence without calling a tool."
            + ("\n\n" + SPEECH_TEXT if spoken else ""))


@dataclass
class _Turn:
    user: list[dict]           # the user message that asked for the reply ([] once a summary holds it)
    reply: list[dict]          # the reply's blocks as they came
    seen: int                  # history records there were when it was asked for
    heard: Words               # the words it was asked with
    tokens: int = 0            # the prompt it was asked with, in tokens
    gen: int = 0               # the summary in front of it when it was asked for (Compaction.gen)
    between: list[dict] = field(default_factory=list)   # closer looks before the reply: each reply and its answers

    @property
    def calls(self) -> list[dict]:
        return [b for b in self.reply if b.get("type") == "tool_use"]


@dataclass
class ClaudePlanner:
    client: ClaudeClient
    think: str = "on"          # "on" and "auto" think as Claude decides (adaptive); "off" not at all
    effort: str = "low"        # output_config.effort: low, medium, high, xhigh or max
    width: int = 1280          # a screenshot wider than this is shrunk to it
    max_calls: int = MAX_STEPS  # steps on one request (one thing the user asked for) before it asks to go on
    max_tokens: int = 8192
    spoken: bool = False
    mac: bool = False          # the desktop is a Mac: the system prompt says so
    calls: list[Call] = field(default_factory=list)
    warmups: list = field(default_factory=list)       # what VLMPlanner reports; nothing here
    resalted: list = field(default_factory=list)
    capped: bool = False       # the approved sum was spent: the session stopped there
    _turns: list[_Turn] = field(default_factory=list)
    _pending: dict = field(default_factory=dict)      # request -> the turn it would add
    _today: str = ""
    _summary: Compaction = field(default_factory=Compaction)
    _steps: Steps = field(default_factory=Steps)
    _lock: threading.Lock = field(default_factory=threading.Lock)

    def __call__(self, req: Plan) -> Decision:
        said = Words.of(req)
        url = picture(req.observation, self.width)
        pw, ph = url_size(url)
        with self._lock:
            if not self._today:
                self._today = screen_date(req.observation)
            self._turns = self._summary.swap(self._turns)[0]
            if starts_over(self._turns, said.first, self._summary):
                self._turns.clear()
                self._summary.restart()
            if self._steps.of(said.first) >= self.max_calls:
                return Decision("say", text=steps_line(self._steps.of(said.first)))
            user = self._user(url, said, req.history)
            messages = self._messages() + [{"role": "user", "content": user}]
            gen = self._summary.gen
        thinking = thinking_for(self.client.model, self.think)
        between: list[dict] = []

        def ask() -> Reply:
            return self.client.send(system=claude_system(self._today, self.spoken, self.mac),
                                    messages=messages + between, tools=TOOLS, thinking=thinking, effort=self.effort,
                                    max_tokens=self.max_tokens)
        try:
            r = ask()
            for _ in range(ZOOMS):         # closer looks answered here, before any action runs
                if r.stop in ("refusal", "max_tokens") or not any(
                        b.get("type") == "tool_use" and b.get("name") == "zoom" for b in r.content):
                    break
                self.calls.append(_call(req.request, r, self.think != "off"))
                between += [{"role": "assistant", "content": r.content},
                            {"role": "user", "content": self._closer(r.content, req.observation, (pw, ph))}]
                r = ask()
        except SpendCapReached as e:
            self.capped = True
            return Decision("say", text=unpriced_line(e.model, priced_like(e.model)) if isinstance(e, Unpriced) else
                            SPEND_LIMIT_LINE)
        except AccountError as e:
            self.capped = True
            return Decision("say", text=NO_CREDIT_LINE if e.why == "credit" else KEY_REFUSED_LINE)
        self.calls.append(_call(req.request, r, self.think != "off"))
        if r.stop == "refusal":
            return Decision("say", text=REFUSED_LINE)
        if r.stop == "max_tokens":
            raise RuntimeError("Claude's reply ran out of tokens")
        s = req.observation.screen
        d = claude_decision(r.content, s.width / pw, s.height / ph, s.width, s.height)
        waiting = req.partial and (d.kind != "act" or d.step is None or d.step.kind == "wait")
        if not waiting:
            with self._lock:
                self._pending[req.request] = _Turn(user, r.content, len(req.history), said, r.prompt_tokens, gen,
                                                   between)
        return d

    def _closer(self, content: list[dict], obs, sent: tuple[int, int]) -> list[dict]:
        """A reply's calls answered when it looks closer: each zoom with the area enlarged, each other call not
        run."""
        out = []
        for c in (b for b in content if b.get("type") == "tool_use"):
            if c.get("name") != "zoom":
                out.append(_result(c, LOOK_FIRST, error=True) if c.get("name") in MEMBERS else _unknown(c))
                continue
            region = (c.get("input") or {}).get("region")
            ok = isinstance(region, (list, tuple)) and len(region) == 4
            url = closer(obs, region, sent, self.width)[0] if ok else ""
            out.append(_result(c, [_image(url)]) if url else _result(c, NOTHING_THERE, error=True))
        return out

    def cancel(self, request: str) -> None:
        with self._lock:
            self._pending.pop(request, None)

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
                sent = self._messages(cut)
                self._summary.start(cut, lambda: self._compact(sent))

    def _messages(self, cut: int | None = None) -> list[dict]:
        """The conversation as a request carries it: the summary, then each step's user message and reply; with
        `cut`, the request that asked for step `cut` (up to its user message)."""
        out = list(self._summary.head)
        for k, t in enumerate(self._turns if cut is None else self._turns[:cut + 1]):
            out += [{"role": "user", "content": t.user}] if t.user else []
            out += t.between + [{"role": "assistant", "content": t.reply}] if cut is None or k < cut else []
        return out

    def _compact(self, messages: list[dict]) -> list[dict]:
        """The summary of a request as it was sent (compact.Compaction runs this in its thread)."""
        r, head = self.client.compact(system=claude_system(self._today, self.spoken, self.mac), messages=messages, tools=TOOLS,
                                      thinking=thinking_for(self.client.model, self.think), effort=self.effort)
        self.calls.append(_call("compaction", r, self.think != "off"))
        return head

    def spend(self) -> dict:
        return spend_of(self.client.model, self.calls, self.client.ledger, self.capped)

    def check_yes(self, c: CheckYes) -> bool:
        """Whether the user's words say yes to the step put to them (protocol.CheckYes), in a request of its own."""
        r = self.client.send(system="", messages=[{"role": "user", "content": yes_question(c)}], tools=[],
                             thinking=thinking_for(self.client.model, "off"), effort="low", max_tokens=1024)
        self.calls.append(_call(c.request, r, False))
        return yes_answer(reply_text(r.content), r.stop)

    def check_done(self, c: CheckDone) -> tuple[bool, str]:
        """A second look at the model's last word on a task (protocol.CheckDone): the user's words, its words and the
        screen as it is, in a request of its own; (done, what is left)."""
        r = self.client.send(system="", messages=[{"role": "user", "content": [
            _image(picture(c.observation, self.width)), {"type": "text", "text": done_question(c)}]}], tools=[],
            thinking=thinking_for(self.client.model, "off"), effort="low", max_tokens=1024)
        self.calls.append(_call(c.request, r, False))
        return check_answer(reply_text(r.content))

    def _user(self, url: str, said: Words, history: tuple[Record, ...]) -> list[dict]:
        """The user message after the conversation so far: the screenshot (in answer to the last reply's calls, when
        it made some), what became of the action when it did not go through or went round, and the words heard when
        they changed."""
        picture = _image(url)
        if not self._turns:
            return [picture, {"type": "text", "text": "Instruction: " + laid_out([said])[0]}]
        last = self._turns[-1]
        news = laid_out([last.heard, said])[1]
        words = [{"type": "text", "text": news}] if news else []
        calls = last.calls
        if not calls:                                 # the reply before was words to the user: they speak next
            return [picture] + words
        why = not_carried_out(history[last.seen:])
        if why:
            results = [_result(c, why if k == 0 else NOT_EXECUTED, error=True) for k, c in enumerate(calls)]
            return results + [picture] + words
        loop = [{"type": "text", "text": text}] if (text := round_and_round(self._run())) else []
        results = [_result(c, "OK") if c.get("name") in MEMBERS else _unknown(c) for c in calls[:-1]]
        last = calls[-1]
        if last.get("name") not in MEMBERS:
            return results + [_unknown(last), picture] + loop + words
        tail = [picture] if last.get("name") == "screenshot" else [{"type": "text", "text": "OK"}, picture]
        return results + [_result(last, tail + loop)] + words

    def _run(self) -> list[str]:
        """The actions of the replies since Claude last spoke to the user, oldest first, as sorted JSON."""
        run: list[str] = []
        for t in reversed(self._turns):
            if not t.calls:
                break
            run[:0] = [json.dumps([c.get("name"), c.get("input")], sort_keys=True) for c in t.calls
                       if c.get("name") != "screenshot"]
        return run


def claude_decision(content: list[dict], sx: float, sy: float, width: float, height: float) -> Decision:
    """The core's decision for one reply: its calls as one action (several run in order, "seq"), points scaled from
    the screenshot to the screen by (sx, sy); with no call, its words as the last word to the user."""
    words = "\n".join(b.get("text", "") for b in content if b.get("type") == "text").strip()
    calls = [b for b in content if b.get("type") == "tool_use"]
    if not calls:
        if not words:
            raise RuntimeError("Claude's reply holds neither a call nor words")
        return Decision("say", text=words)
    steps = [s for c in calls for s in _steps(c.get("name", ""), c.get("input") or {}, sx, sy, width, height)]
    return as_action(steps, words)


def _steps(name: str, inp: dict, sx: float, sy: float, width: float, height: float) -> list[Step]:
    """One call as the steps it runs; none for one that changes nothing on the screen (screenshot)."""
    def point(key: str = "coordinate") -> dict:
        xy = inp.get(key)
        if not (isinstance(xy, (list, tuple)) and len(xy) >= 2):
            return {}
        return {"x": min(max(round(number(xy[0]) * sx), 0), int(width) - 1),
                "y": min(max(round(number(xy[1]) * sy), 0), int(height) - 1)}

    hold = {"hold": "+".join(key_names(inp["text"]))} if inp.get("text") and name != "type" else {}
    if name in CLICKS:
        button, count = CLICKS[name]
        return [Step("click", args={**point(), "button": button, "count": count, **hold})]
    if name == "left_click_drag":
        return [Step("move", args=point("start_coordinate")), Step("drag", args=point())]
    if name == "mouse_move":
        return [Step("move", args=point())]
    if name in ("left_mouse_down", "left_mouse_up"):
        return [Step("mouse_down" if name == "left_mouse_down" else "mouse_up", args=point())]
    if name == "scroll":
        way = str(inp.get("scroll_direction", "down")).lower()
        n = int(number(inp.get("scroll_amount"), 3))
        return [Step("scroll", args={"amount": n if way in ("up", "right") else -n,
                                     "axis": "h" if way in ("left", "right") else "v", **point(), **hold})]
    if name == "type":
        return [Step("type", args={"text": str(inp.get("text", ""))})]
    if name == "key":
        combo = "+".join(key_names(inp.get("text", "")))
        return [Step("keys", args={"combo": combo})] * max(1, min(int(number(inp.get("repeat"), 1)), 100))
    if name == "hold_key":
        keys = key_names(inp.get("text", ""))
        seconds = max(0.0, min(number(inp.get("duration"), 1.0), LONGEST_WAIT))
        return ([Step("key_down", args={"key": k}) for k in keys] + [Step("wait", args={"seconds": seconds})]
                + [Step("key_up", args={"key": k}) for k in reversed(keys)])
    if name == "wait":
        return [Step("wait", args={"seconds": max(0.0, min(number(inp.get("duration"), 1.0), LONGEST_WAIT))})]
    return []                  # screenshot and zoom change nothing; cursor_position is switched off


def _result(call: dict, content, error: bool = False) -> dict:
    """The answer to one call. It names the toolset only when the call did: the API refuses a result that names it
    for a call outside the toolset."""
    return {"type": "tool_result", "tool_use_id": call.get("id", ""),
            **({"toolset_name": call["toolset_name"]} if call.get("toolset_name") else {}),
            "content": content if isinstance(content, list) else [{"type": "text", "text": content}],
            **({"is_error": True} if error else {})}


def _unknown(call: dict) -> dict:
    return _result(call, f"There is no tool named {call.get('name', '')!r}; nothing was done for this call.",
                   error=True)


def _image(url: str) -> dict:
    head, _, data = url.partition(",")
    return {"type": "image", "source": {"type": "base64", "media_type": head[5:].split(";")[0], "data": data}}


def _call(request: str, r: Reply, think: bool) -> Call:
    """The request for the trace: its reply as the thinking summary, the words and the calls."""
    parts = []
    for b in r.content:
        if b.get("type") == "thinking" and b.get("thinking"):
            parts.append(f"<think>\n{b['thinking']}\n</think>")
        elif b.get("type") == "text":
            parts.append(b.get("text", ""))
        elif b.get("type") == "tool_use":
            parts.append(f"{b.get('name')} {json.dumps(b.get('input'), ensure_ascii=False)}")
    return Call(request, r.seconds, r.prompt_tokens, r.output_tokens, r.cache_read, "\n".join(parts), r.stop, think,
                round(r.first, 3), -1, r.cache_write, round(r.cost, 6), r.model)
