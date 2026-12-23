"""Planner on the models of the user's ChatGPT plan, through the Responses API (Sign in with ChatGPT), and on any model
behind a chat API (models.chat speaks the same items).

The plan's route does not offer OpenAI's computer-use tool, so the computer is a handful of plain functions (click,
drag, draw, move, scroll, type, key, wait, and zoom, a closer look answered before any action runs) whose points are
pixels of the latest screenshot as sent. Several calls in one reply run in order as one action. With `act` the screen's
actions go as one function, act, whose list of 1 to ACT_MOST actions runs in order the same way, and a reply reads as if
each of them were a call of its own (_tool_calls); its answer says what became of each. Store is off, so every request
carries the whole conversation: the screenshot and the user's words first, then each reply's items as they came
(reasoning encrypted), each call answered with what became of it, and the screenshot after the action in a user
message of its own. A reply with no call is the model's last word to the user. The rest is every hosted planner's
(planner.hosted); its summaries are the plan's own compaction, or one the model writes on a chat API.
"""
from __future__ import annotations

import json
from dataclasses import dataclass

from ..base import keys
from ..base.protocol import Decision, Observation, Step
from ..models.reply import LEAST, Reply
from .brief import (ALONGSIDE_TEXT, BATCH_TEXT, COLLAPSED, LOOK_FIRST, OPEN_APP, SPEECH_TEXT, STAY_QUIET, WATCH_TEXT,
                    Machine, Tool, closer, draw, folded, identity, number, open_app, own_tools, point_at, wait_seconds)
from .hosted import HostedPlanner, ToolCall, decided

INT = {"type": "integer"}


def _fn(name: str, description: str, props: dict) -> dict:
    return {"type": "function", "name": name, "description": description, "strict": True,
            "parameters": {"type": "object", "properties": props, "required": list(props),
                           "additionalProperties": False}}


# The screen's actions: each one's name, what it does and its fields, as a function of its own has them (FUNCTIONS) and
# as one of act's actions (act_function).
SCREEN_ACTIONS = [
    Tool("click", "Click at a point.",
         {"x": INT, "y": INT, "button": {"type": "string", "enum": ["left", "right", "middle"]},
          "count": {"type": "integer", "enum": [1, 2, 3]},
          "hold": {"type": "string", "description": 'keys held down during the click, e.g. "ctrl"; "" for none'},
          "name": {"type": "string", "description": 'the text or label of what is clicked, as the screen shows it; "" '
                                                    'when it has none'}}),
    Tool("drag", "Press the left button at one point, move to another and release it.",
         {"x1": INT, "y1": INT, "x2": INT, "y2": INT}),
    Tool("draw", "Press the left button at the first point, move through the others in order and release it at the last: "
                 "a curve, a signature, a pattern to unlock.",
         {"points": {"type": "array", "items": {"type": "object", "properties": {"x": INT, "y": INT},
                                                "required": ["x", "y"], "additionalProperties": False}}}),
    Tool("move", "Move the pointer to a point.", {"x": INT, "y": INT}),
    Tool("scroll", "Scroll at a point.",
         {"x": INT, "y": INT, "direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
          "amount": INT}),
    Tool("type", "Type text with the keyboard.", {"text": {"type": "string"}}),
    Tool("key", 'Press a key or a combination of keys, e.g. "enter", "ctrl+s".', {"keys": {"type": "string"}}),
    Tool("wait", "Wait some seconds.", {"seconds": {"type": "number"}}),
]
# A closer look, its own function whether or not the screen's actions go as act.
ZOOM = _fn("zoom", "Look closer at an area of the latest screenshot, given by its top-left and bottom-right corners: it "
                   "comes back enlarged, from the screen at full resolution. Nothing on the screen changes.",
           {"x0": INT, "y0": INT, "x1": INT, "y1": INT})
FUNCTIONS = [_fn(t.name, t.text, t.args) for t in SCREEN_ACTIONS] + [ZOOM]
BUTTONS = {"left", "right", "middle"}
ACT = "act"                # the function the screen's actions go as, several to a call, with ChatGPTPlanner.act
ACT_MOST = 6               # the most actions one act call takes: its list is 1 to this many long
# What the system prompt says of act, in BATCH_TEXT's place.
ACT_TEXT = "act carries out its actions in order, and the next screenshot shows the screen after the last of them."
ACT_ABOUT = "Carry out actions on the computer."        # act as its function describes it
# What each function, and each of act's actions, cannot run without; the rest has defaults. A provider that does not
# hold the model to the schema lets it leave these out, or call a function it was not given.
NEEDS = {"click": ("x", "y"), "drag": ("x1", "y1", "x2", "y2"), "draw": ("points",), "move": ("x", "y"), "scroll": (),
         "type": ("text",), "key": ("keys",), "wait": (), "zoom": ("x0", "y0", "x1", "y1"), ACT: ("actions",),
         OPEN_APP.name: tuple(OPEN_APP.args), STAY_QUIET.name: ()}
# The actions an act call may name: the screen's, and opening an app.
ACT_NAMES = tuple(t.name for t in SCREEN_ACTIONS) + (OPEN_APP.name,)


def _act_needs(name: str) -> tuple[str, ...]:
    """What one of act's actions cannot run without: what its function needs and, for a click, the name of what it
    clicks (the engine checks a later click of a batch against it before it runs)."""
    return NEEDS[name] + ("name",) * (name == "click")


def _line(t: Tool) -> str:
    """An action's line in act: the fields it needs and those it may have, and what it does."""
    need = _act_needs(t.name)
    rest = [k for k in t.args if k not in need]
    fields = (", ".join(need) if not rest else f"optionally {', '.join(rest)}" if not need else
              f"{', '.join(need)}, and optionally {', '.join(rest)}")
    return f"{t.name} ({fields}): {t.text}"


def act_function(machine: Machine) -> dict:
    """act, as the Responses API takes a function (models.chat.chat_tools makes a chat API's of it): one argument,
    actions, a list of 1 to ACT_MOST, each an action by name with the fields its function has. The name's description
    gives each action's line (_line). A field two actions describe apart says what it is to each. Not strict: an action
    has its own fields alone. On `machine`, opening an app is one of them where its agent opens apps by name."""
    every = SCREEN_ACTIONS + own_tools(machine, False)
    fields: dict[str, list[tuple[str, dict]]] = {}
    for t in every:
        for k, v in t.args.items():
            fields.setdefault(k, []).append((t.name, v))
    properties = {"action": {"type": "string", "enum": [t.name for t in every],
                             "description": "\n".join(_line(t) for t in every)}}
    for k, seen in fields.items():
        field = seen[0][1]
        if any(v != field for _, v in seen):
            field = {**field, "description": "\n".join(f"{a}: {v['description']}" for a, v in seen if "description" in v)}
        properties[k] = field
    item = {"type": "object", "properties": properties, "required": ["action"], "additionalProperties": False}
    return {"type": "function", "name": ACT, "description": ACT_ABOUT, "strict": False,
            "parameters": {"type": "object",
                           "properties": {"actions": {"type": "array", "items": item, "minItems": 1,
                                                      "maxItems": ACT_MOST}},
                           "required": ["actions"], "additionalProperties": False}}


def chatgpt_system(today: str, width: int, height: int, spoken: bool, machine: Machine = Machine(),
                   alongside: bool = False, runs_on: str = "", act: bool = False) -> str:
    """The system prompt: the model told it is Kalino (based on the model it runs on, `runs_on`, when the planner knows
    that) and the computer it drives; with `act`, the screen's actions go as act."""
    return (f"You are {identity(runs_on)}, and you operate {machine.called} for the user. What they say is a request to "
            "carry out on it: do it yourself with the computer functions. Points are pixel coordinates in the latest "
            f"screenshot, which is {width}x{height}.\n"
            f"The current date is {today}.\n"
            f"Earlier screenshots may appear as text: {COLLAPSED}\n"
            f"{WATCH_TEXT}\n"
            f"{ACT_TEXT if act else BATCH_TEXT}\n"
            "When the task is done, or cannot be done, reply in one short sentence without calling a function."
            + ("\n\n" + SPEECH_TEXT + ("\n\n" + ALONGSIDE_TEXT if alongside else "") if spoken else ""))


def _act_calls(call: dict, args: dict) -> list[ToolCall] | str:
    """An act call's actions, each as a call of its own that answers to the act call (`call`, as it came); or why the
    call cannot run (a list not 1 to ACT_MOST long, an action that cannot be read or lacks what it needs), when nothing
    in it runs."""
    nothing = "nothing was done for this call."
    actions = args.get("actions")
    if not isinstance(actions, list):
        return f"The actions of this call are not a JSON array; {nothing}"
    if not actions:
        return f"This call has no actions; {nothing}"
    if len(actions) > ACT_MOST:
        return f"This call has {len(actions)} actions, more than {ACT_MOST}; {nothing}"
    out = []
    for n, a in enumerate(actions, 1):
        if not isinstance(a, dict):
            return f"Action {n} of this call is not a JSON object; {nothing}"
        if "action" not in a:
            return f"Action {n} of this call lacks action; {nothing}"
        name = a["action"]
        if not isinstance(name, str) or name not in ACT_NAMES:
            return f"Action {n} of this call: there is no action named {name!r}; {nothing}"
        if missing := [k for k in _act_needs(name) if k not in a]:
            return f"Action {n} of this call ({name}) lacks {', '.join(missing)}; {nothing}"
        out.append(ToolCall(name, {k: v for k, v in a.items() if k != "action"}, call))
    return out


def _tool_calls(items: list[dict]) -> list[ToolCall]:
    """A reply's calls, each with why it cannot run when it cannot; an act call's actions each a call of their own (but
    for an act call that cannot run: then it stays one, and says why)."""
    out = []
    for i in (i for i in items if i.get("type") == "function_call"):
        name, args, fault = i.get("name", ""), None, ""
        try:
            args = json.loads(i.get("arguments") or "{}")
        except json.JSONDecodeError:
            pass
        if name not in NEEDS:
            fault = f"There is no function named {name!r}; nothing was done for this call."
        elif not isinstance(args, dict):
            fault = "The arguments of this call are not a JSON object; nothing was done for this call."
        elif missing := [k for k in NEEDS[name] if k not in args]:
            fault = f"This call lacks {', '.join(missing)}; nothing was done for this call."
        elif name == ACT:
            each = _act_calls(i, args)
            if not isinstance(each, str):
                out += each
                continue
            fault = each
        out.append(ToolCall(name, args if isinstance(args, dict) else {}, i, fault))
    return out


def _of_act(c: ToolCall) -> bool:
    """Whether a call is one of an act call's actions: it answers to that call."""
    return c.name != ACT and c.raw.get("name") == ACT


def _outputs(answers: list[tuple[ToolCall, str]]) -> list[dict]:
    """The calls' outputs, each with what became of it; an act call's one output says what became of each of its
    actions, a numbered line each."""
    out: list[dict] = []
    lines: list[str] = []
    act: ToolCall | None = None
    for c, said in answers:
        if not (_of_act(c) and act is not None and act.raw == c.raw):
            if act is not None:
                out.append(_output(act, "\n".join(lines)))
                act, lines = None, []
            if not _of_act(c):
                out.append(_output(c, said))
                continue
            act = c
        lines.append(f"{len(lines) + 1}. {c.name}: {said}")
    if act is not None:
        out.append(_output(act, "\n".join(lines)))
    return out


def chatgpt_decision(items: list[dict], sx: float, sy: float, width: float, height: float) -> Decision:
    """The core's decision for one reply (hosted.decided), points scaled from the screenshot to the screen by
    (sx, sy)."""
    words = "\n".join(text for i in items if i.get("type") == "message" for text in _words(i)).strip()
    return decided(ChatGPTPlanner.who, words, _tool_calls(items),
                   lambda c: _steps(c.name, c.args, sx, sy, width, height))


def _steps(name: str, a: dict, sx: float, sy: float, width: float, height: float) -> list[Step]:
    """One call as the steps it runs; none for one that changes nothing on the screen (zoom)."""
    def point(kx: str = "x", ky: str = "y") -> dict:
        if kx not in a or ky not in a:
            return {}
        return point_at(a[kx], a[ky], sx, sy, width, height)

    if name == "click":
        hold = keys.combo(str(a.get("hold", "")))
        button = a.get("button") if a.get("button") in BUTTONS else "left"
        count = max(1, min(int(number(a.get("count"), 1)), 3))
        label = str(a.get("name") or "").strip()
        return [Step("click", args={**point(), "button": button, "count": count, **({"hold": hold} if hold else {}),
                                    **({"name": label} if label else {})})]
    if name == "drag":
        return [Step("move", args=point("x1", "y1")), Step("drag", args=point("x2", "y2"))]
    if name == "draw":
        return draw([point_at(p["x"], p["y"], sx, sy, width, height) for p in a.get("points") or []
                     if isinstance(p, dict) and "x" in p and "y" in p])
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
        return [Step("keys", args={"combo": keys.combo(str(a.get("keys", "")))})]
    if name == "wait":
        return [Step("wait", args={"seconds": wait_seconds(a.get("seconds"))})]
    if name == OPEN_APP.name:
        return open_app(a)
    return []


def _words(message: dict) -> list[str]:
    return [c.get("text", "") for c in message.get("content") or [] if c.get("type") == "output_text"]


def _collapsed(items: list[dict]) -> list[dict]:
    """A step's input items with its screenshots as COLLAPSED text."""
    return [{**i, "content": [_text(COLLAPSED) if c.get("type") == "input_image" else c for c in i["content"]]}
            if isinstance(i.get("content"), list) else i for i in items]


def _output(call: ToolCall, text: str) -> dict:
    return {"type": "function_call_output", "call_id": call.raw.get("call_id", ""), "output": text}


def _user(content: list[dict]) -> dict:
    return {"role": "user", "content": content}


def _text(text: str) -> dict:
    return {"type": "input_text", "text": text}


def _image(url: str) -> dict:
    return {"type": "input_image", "image_url": url, "detail": "high"}


@dataclass
class ChatGPTPlanner(HostedPlanner):
    # Every request carries the whole conversation, and a hosted model takes longer the more screenshots it carries,
    # the same words out: the latest image_max show, older ones collapse to text, fold at a time, so the cached prefix
    # holds between folds.
    image_max: int = 6
    fold: int = 3
    # the screen's actions go as one function, act, with a list of them; False: each a function of its own. The
    # session's planner_for sets it for every provider in the chat dialect.
    act: bool = False
    _calls, _decide = staticmethod(_tool_calls), staticmethod(chatgpt_decision)
    _typing = ("type", ACT)               # act's type actions type their text too

    def _request(self, conversation: list[dict]) -> dict:
        return {"instructions": chatgpt_system(self._today, *self._size, self.spoken, self.machine, self.alongside,
                                               self.runs_on, self.act),
                "items": conversation, "tools": self._tools(),
                "effort": LEAST if self.think == "off" else self.effort}

    def _tools(self) -> list[dict]:
        """The functions a request gives: the screen's actions each a function of its own, or with `act` all in act
        (opening an app one of them); the closer look, and our own calls."""
        return ([act_function(self.machine), ZOOM] if self.act else FUNCTIONS) + [
            _fn(t.name, t.text, t.args) for t in own_tools(self.machine, self.spoken) if not self.act or t != OPEN_APP]

    def _question(self, text: str, url: str = "") -> Reply:
        """The functions go along: a chat API may refuse an empty list."""
        return self.client.send(instructions="Answer the question.", effort=LEAST, tools=self._tools(),
                                items=[_user([_image(url)] * bool(url) + [_text(text)])])

    def _next(self, url: str, answers: list[tuple[ToolCall, str, bool]], note: str, words: str) -> list[dict]:
        """An act call's actions are answered in one output, a line each (_outputs)."""
        return _outputs([(c, said) for c, said, _ in answers]) + [
            _user([_image(url)] + [_text(t) for t in (note, words) if t])]

    def _closer(self, reply: list[dict], obs: Observation, sent: tuple[int, int]) -> list[dict]:
        """The enlarged areas go in a user message after the answers; an act call is answered once."""
        out, seen, answered = [], [], None
        for c in _tool_calls(reply):
            if _of_act(c):
                if answered == c.raw:
                    continue
                answered = c.raw
            url, said = ("", LOOK_FIRST) if c.name != "zoom" else ("", c.fault) if c.fault else closer(
                obs, [c.args[k] for k in NEEDS["zoom"]], sent, self.width)
            out.append(_output(c, said))
            seen += [_image(url)] if url else []
        return out + ([_user(seen)] if seen else [])

    def _said(self, reply: list[dict]) -> list[dict]:
        return reply

    def _shown(self, reply: list[dict]) -> list[str]:
        parts = []
        for i in reply:
            if i.get("type") == "reasoning":
                text = " ".join(s.get("text", "") for s in i.get("summary") or [])
                if text:
                    parts.append(f"<think>\n{text}\n</think>")
            elif i.get("type") == "message":
                parts += _words(i)
            elif i.get("type") == "function_call":
                parts.append(f"{i.get('name')} {i.get('arguments')}")
        return parts

    def _collapse(self) -> None:
        """For good, as folding only grows: the screenshots go out of memory too."""
        gone = sum(t.collapsed for t in self._turns)
        for t in self._turns[gone:folded([1] * (len(self._turns) + 1), gone, self.image_max, self.fold)]:
            t.user, t.between, t.collapsed = _collapsed(t.user), _collapsed(t.between), True
