"""Planner on Claude through Anthropic's API, in Anthropic's own computer-use loop (computer_toolset_20260801).

The toolset goes in the request's tools; the first request carries the screenshot and the user's words, and Claude
answers with calls to the toolset's members (left_click, type, key, scroll ...), often several in one reply, which
run in order as one action. The next request answers each call with a tool_result, the last one carrying the
screenshot after them, and says what became of the action when it did not go through, or when the latest actions go
round in a loop. A reply with no call is Claude's last word to the user.

1280 pixels is the width Anthropic recommends for a desktop's screenshot; it turns 1920x1080 into 1280x720. Replies go
back as they came, thinking blocks included: the API checks them against the conversation they were made in, so a
summary is cut at the end of a request already sent, where it keeps the thinking after it valid. The summary also
keeps a prompt far under the 100,000 tokens above which Claude Haiku 5.5 costs five times as much.

The planner answers calls with what the desktop does. The desktop does not report where the pointer is, so
cursor_position is switched off; hold_key runs as key_down, wait, key_up. The rest is every hosted planner's
(planner.hosted).
"""
from __future__ import annotations

import json
import threading
from dataclasses import dataclass

from ..base import keys
from ..base.protocol import Decision, Observation, Step
from ..models.reply import CUT_SHORT, Reply
from .brief import (ALONGSIDE_TEXT, BATCH_TEXT, CLICKS, LOOK_FIRST, NOTHING_THERE, OPEN_APP, SPEECH_TEXT, STAY_QUIET,
                    WATCH_TEXT, Machine, closer, identity, number, open_app, own_tools, point_at, wait_seconds)
from .hosted import HostedPlanner, ToolCall, decided

TOOLS = [{"type": "computer_toolset_20260801", "configs": {"cursor_position": {"enabled": False}}}]
# The toolset's members this planner runs. A model may still call another name (the toolset's own, "computer"): that
# call comes without toolset_name, runs nothing, and its result says there is no such tool.
MEMBERS = frozenset({*CLICKS, "left_click_drag", "mouse_move", "left_mouse_down", "left_mouse_up", "scroll",
                     "type", "key", "hold_key", "wait", "screenshot", OPEN_APP.name, STAY_QUIET.name})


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


def claude_system(today: str, spoken: bool, machine: Machine = Machine(), alongside: bool = False,
                  runs_on: str = "") -> str:
    """The system prompt; the API puts its own computer-use instructions ahead of it. The model is told it is Kalino
    (based on the model it runs on, `runs_on`, when the planner knows that) and the computer it drives."""
    return (f"You are {identity(runs_on)}, and you operate {machine.called} for the user. What they say is a request to "
            "carry out on it: do it yourself with the computer tool.\n"
            f"The current date is {today}.\n"
            f"{WATCH_TEXT}\n"
            f"{BATCH_TEXT}\n"
            "When the task is done, or cannot be done, reply in one short sentence without calling a tool."
            + ("\n\n" + SPEECH_TEXT + ("\n\n" + ALONGSIDE_TEXT if alongside else "") if spoken else ""))


def _tool_calls(content: list[dict]) -> list[ToolCall]:
    """A reply's calls; one to a tool Claude was not given says so."""
    return [ToolCall(name := b.get("name", ""), b.get("input") or {}, b, "" if name in MEMBERS else
                     f"There is no tool named {name!r}; nothing was done for this call.")
            for b in content if b.get("type") == "tool_use"]


def claude_decision(content: list[dict], sx: float, sy: float, width: float, height: float) -> Decision:
    """The core's decision for one reply (hosted.decided), points scaled from the screenshot to the screen by
    (sx, sy)."""
    words = "\n".join(b.get("text", "") for b in content if b.get("type") == "text").strip()
    return decided(ClaudePlanner.who, words, _tool_calls(content),
                   lambda c: _steps(c.name, c.args, sx, sy, width, height))


def _steps(name: str, inp: dict, sx: float, sy: float, width: float, height: float) -> list[Step]:
    """One call as the steps it runs; none for one that changes nothing on the screen (screenshot)."""
    def point(key: str = "coordinate") -> dict:
        xy = inp.get(key)
        if not (isinstance(xy, (list, tuple)) and len(xy) >= 2):
            return {}
        return point_at(xy[0], xy[1], sx, sy, width, height)

    hold = {"hold": keys.combo(inp["text"])} if inp.get("text") and name != "type" else {}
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
        combo = keys.combo(str(inp.get("text", "")))
        return [Step("keys", args={"combo": combo})] * max(1, min(int(number(inp.get("repeat"), 1)), 100))
    if name == "hold_key":
        held = keys.names(str(inp.get("text", "")))
        return ([Step("key_down", args={"key": k}) for k in held]
                + [Step("wait", args={"seconds": wait_seconds(inp.get("duration"))})]
                + [Step("key_up", args={"key": k}) for k in reversed(held)])
    if name == "wait":
        return [Step("wait", args={"seconds": wait_seconds(inp.get("duration"))})]
    if name == OPEN_APP.name:
        return open_app(inp)
    return []                  # screenshot changes nothing


def _result(call: ToolCall, content, error: bool = False) -> dict:
    """The answer to one call. It names the toolset only when the call did: the API refuses a result that names it
    for a call outside the toolset."""
    return {"type": "tool_result", "tool_use_id": call.raw.get("id", ""),
            **({"toolset_name": call.raw["toolset_name"]} if call.raw.get("toolset_name") else {}),
            "content": content if isinstance(content, list) else [_text(content)],
            **({"is_error": True} if error else {})}


def _user(content) -> dict:
    return {"role": "user", "content": content}


def _text(text: str) -> dict:
    return {"type": "text", "text": text}


def _image(url: str) -> dict:
    head, _, data = url.partition(",")
    return {"type": "image", "source": {"type": "base64", "media_type": head[5:].split(";")[0], "data": data}}


@dataclass
class ClaudePlanner(HostedPlanner):
    who = "Claude"
    _calls, _decide = staticmethod(_tool_calls), staticmethod(claude_decision)

    def _request(self, conversation: list[dict]) -> dict:
        return {"system": claude_system(self._today, self.spoken, self.machine, self.alongside, self.runs_on),
                "messages": conversation,
                "tools": self._tools(), "thinking": thinking_for(self.client.model, self.think), "effort": self.effort}

    def _tools(self) -> list[dict]:
        return TOOLS + [{"name": t.name, "description": t.text, "input_schema": {
            "type": "object", "properties": t.args, "required": list(t.args)}}
            for t in own_tools(self.machine, self.spoken)]

    def _question(self, text: str, url: str = "") -> Reply:
        return self.client.send(system="", messages=[_user([_image(url), _text(text)] if url else text)], tools=[],
                                thinking=thinking_for(self.client.model, "off"), effort="low", max_tokens=1024)

    def _looks(self, r: Reply, stop: threading.Event) -> bool:
        """Not in a reply refused or cut short. One given up meanwhile still looks, as `stop` is not asked."""
        return r.stop != "refusal" and r.stop not in CUT_SHORT

    def _next(self, url: str, answers: list[tuple[ToolCall, str, bool]], note: str, words: str) -> list[dict]:
        results = [_result(c, said, failed) for c, said, failed in answers]
        shown, told = [_image(url)] + [_text(note)] * bool(note), [_text(words)] * bool(words)
        if answers and not answers[-1][2]:      # the last call ran: its result carries the screenshot after it
            last = answers[-1][0]
            results[-1] = _result(last, ([] if last.name == "screenshot" else [_text("OK")]) + shown)
            shown = []
        return [_user(results + shown + told)]

    def _closer(self, reply: list[dict], obs: Observation, sent: tuple[int, int]) -> list[dict]:
        out = []
        for c in _tool_calls(reply):
            if c.name != "zoom":
                out.append(_result(c, c.fault or LOOK_FIRST, True))
                continue
            region = c.args.get("region")
            ok = isinstance(region, (list, tuple)) and len(region) == 4
            url = closer(obs, region, sent, self.width)[0] if ok else ""
            out.append(_result(c, [_image(url)]) if url else _result(c, NOTHING_THERE, True))
        return [_user(out)]

    def _said(self, reply: list[dict]) -> list[dict]:
        return [{"role": "assistant", "content": reply}]

    def _shown(self, reply: list[dict]) -> list[str]:
        parts = []
        for b in reply:
            if b.get("type") == "thinking" and b.get("thinking"):
                parts.append(f"<think>\n{b['thinking']}\n</think>")
            elif b.get("type") == "text":
                parts.append(b.get("text", ""))
            elif b.get("type") == "tool_use":
                parts.append(f"{b.get('name')} {json.dumps(b.get('input'), ensure_ascii=False)}")
        return parts
