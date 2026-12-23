"""Planner on a vision-language model behind an OpenAI-compatible endpoint, in the computer-use format Qwen trains on.

It follows Qwen's own OSWorld scaffold (xlang-ai/OSWorld `mm_agents/qwen`, Qwen-CUA, arXiv 2608.02352): the
computer_use tool is described in the system prompt with the screen presented as 1000x1000; the first user turn
carries the screenshot and the instruction, every later turn the new screenshot inside <tool_response>; the model
answers with one short "Action:" line and one <tool_call> in Qwen's XML form. Earlier turns are sent again verbatim,
so the server's prefix cache reuses them and each step computes little beyond the new picture. Screenshots older than
the last `image_max` collapse to a line of text, a few at a time, so the shared prefix stays put between folds; the
thinking of a turn whose picture has collapsed goes with it, and its words and calls stay. A conversation that still
nears the server's window leaves its oldest turns out altogether (see VLMPlanner._trim).
The picture after an action comes with a line on it when the action did not go through, or when the latest
actions go round in a loop (the same one to four actions over and over); the line states what happened and
nothing else.

Thinking is on by default, as the model ships: its thinking goes back in each past reply's reasoning field, which
vLLM hands to the chat template, so the history reads exactly as the model writes it (thinking kept, the template's
default). think="off" asks for none, and "auto" asks for it only when the request has just been heard whole or the
model may be stuck; with recheck, also before its last word: a reply with no call (the task is done, or the user is
asked something) made without thinking is asked for again with thinking, and the second reply stands. A reply made
without thinking reads back as the template wrote its prompt (an empty think block), so the conversation and its
cached prefix stay as they were.

With dialect="qwen4" the same conversation goes out in Qwen4's own message format (its native encoder renders
it): the tool in the request's tools field, each call as a structured tool call, the picture after it in a tool
message, words heard since in a user message after it. Qwen4's encoder writes its reasoning effort ahead of the
system message, so thinking switched per request in the template splits the cache. With think_switch "budget" every
request is rendered thinking and one that is not to think gets a thinking budget of 0 tokens: all share one prefix.
A server whose Qwen4 renderer continues a final message (server_continues) takes bare's opening of a call as the reply
so far, as qwen3's template does; warm() is not used where thinking is switched in the template.

The planner keeps one conversation for the whole session, so the prefix cache holds from one request to the next. What
the user says after the first message comes with the next picture, each utterance once, as a chat reads
(brief.laid_out). Where the core plans from words still being spoken (CoreConfig.early probe or model), they come as
they are recognized, marked as still being spoken or finished, and the system prompt says how (alongside: a step can
start as soon as the words heard make it clear, and `wait` waits for more words). Once the user finishes an
utterance, it reads whole with the picture that first heard it and the pieces it came in go, as a typed one reads; with
regroup="beat" that happens at every picture while they speak too (marked as still coming), which costs recomputing the
conversation after the first message whenever the words change. That recomputing is done ahead where it can be: once
the words stop changing, warm() sends the conversation as it will read when they are final, through the newest picture
a request has carried, as a prefill, so the request after the final finds all of it in the server's prefix cache and
computes only the words after the picture (the same screen gives the same picture, byte for byte).
"""
from __future__ import annotations

import contextlib
import hashlib
import http.client
import itertools
import json
import os
import re
import socket
import threading
import time
import urllib.error
import urllib.request
from collections.abc import Iterator, Sequence
from dataclasses import replace, dataclass, field

from ..base import keys
from ..base.frames import changed_parts, data_url, glance, pixels_of, same_screen, shrunk
from ..base.lang import tr
from ..base.lexicon import bare, thing_clicked
from ..base.protocol import (LONGEST_LOOP, OFF_SCREEN, CheckDone, CheckYes, Decision, Plan, Record, Step,
                             check_decision, period as loop_of)
from ..models.server import OLLAMA, VLLM
from .brief import (ALONGSIDE_TEXT, BATCH_TEXT, CLICKS, COLLAPSED, OPEN_APP, SPEECH_TEXT, STAY_QUIET, TALK_QUESTION,
                    UNFINISHED, WATCH_TEXT, Call, Machine, ModelPlanner, Tool, Words, check_answer, done_question, folded,
                    identity, is_talk, laid_out, miscalled, named, not_carried_out, number, only_waits, open_app,
                    own_tools, round_and_round, screen_date, to_type, wait_seconds, yes_answer, yes_question)

ACTION_TEXT = """* `key`: Performs key down presses on the arguments passed in order, then performs key releases in reverse order.
* `key_down`: Press and hold a single key without releasing it.
* `key_up`: Release a previously held single key.
* `left_mouse_down`: Press and hold the left mouse button.
* `left_mouse_up`: Release the left mouse button.
* `type`: Type a string of text on the keyboard.
* `mouse_move`: Move the cursor to a specified (x, y) pixel coordinate on the screen.
* `left_click`: Click the left mouse button.
* `left_click_drag`: Click and drag the cursor to a specified (x, y) pixel coordinate on the screen.
* `right_click`: Click the right mouse button.
* `middle_click`: Click the middle mouse button.
* `double_click`: Double-click the left mouse button.
* `triple_click`: Triple-click the left mouse button.
* `scroll`: Performs a scroll of the mouse scroll wheel.
* `hscroll`: Performs a horizontal scroll.
* `screenshot`: Capture a new screenshot of the current screen.
* `wait`: Wait specified seconds for the change to happen.
* `terminate`: Terminate the current task and report its completion status.
* `call_user`: Ask user for information or confirmation."""

NO_LAUNCHER = " You must click on desktop icons to start applications."
DESCRIPTION = "\n".join([
    "Use a mouse and keyboard to interact with a computer, and take screenshots.",
    "* This is an interface to a desktop GUI. You do not have access to a terminal or applications menu." + NO_LAUNCHER,
    "* Some applications may take time to start or process actions, so you may need to wait and take successive screenshots to see the results of your actions.",
    "* The screen's resolution is 1000x1000.",
    "* Whenever you intend to move the cursor to click on an element like an icon, you should consult a screenshot to determine the coordinates of the element before moving the cursor.",
    "* If you tried clicking on a program or link but it failed to load, even after waiting, try adjusting your cursor position so that the tip of the cursor visually falls on the element that you want to click.",
    "* Make sure to click any buttons, links, icons, etc with the cursor tip in the center of the element. Don't click boxes on their edges unless asked.",
])

ACTIONS = ("key", "key_down", "key_up", "left_mouse_down", "left_mouse_up", "type", "mouse_move", "left_click",
           "left_click_drag", "right_click", "middle_click", "double_click", "triple_click", "scroll", "hscroll",
           "screenshot", "wait", "terminate", "call_user")

TOOL = {
    "type": "function",
    "function": {
        "name": "computer_use",
        "description": DESCRIPTION,
        "parameters": {
            "type": "object",
            "required": ["action"],
            "properties": {
                "action": {"type": "string", "description": ACTION_TEXT, "enum": list(ACTIONS)},
                "keys": {"type": "array", "description": "Required only by `action=key`, `action=key_down`, or `action=key_up`."},
                "text": {"type": "string", "description": "Required only by `action=type` and `action=call_user`."},
                "coordinate": {"type": "array", "description": "(x, y) coordinates. Required only by `action=mouse_move` and `action=left_click_drag`, optional for `action=left_mouse_down` and `action=left_mouse_up`."},
                "pixels": {"type": "number", "description": "Scroll amount. Required only by `action=scroll` or `action=hscroll`."},
                "time": {"type": "number", "description": "Seconds to wait. Required only by `action=wait`."},
                "status": {"type": "string", "description": "Task status for terminate.", "enum": ["success", "failure"]},
            },
        },
    },
}

# Where points lie, said in the system prompt beside the tool's "The screen's resolution is 1000x1000", and again when a
# point fell off the screen. Without it Qwen4 now and then gives a point's x in the screenshot's own pixels while its
# y stays on the grid (the click lands 1.92 times as far right on a 1920 screen, or off it). Recorded OSWorld steps
# asked again did that in 10 of 649 clicks as typed, 4 of 655 with this line (5 of 661
# without the prompt's last two rules, which raised it), and in 36 of 642 as heard, 20 of 639 with it.
GRID = "Points are on the screenshot's 1000x1000 grid: x and y each from 0 to 999."

# Delta frames (VLMPlanner.delta): a screenshot after an action can come as the parts of the screen that changed.
CHANGED = "Changed parts of the screen:"
DELTA_TEXT = ("- A screenshot may show only the parts of the screen that changed since the last one, after the words "
              f"\"{CHANGED}\", each part after its number and its place on the screen as (left, top)-(right, "
              "bottom) in the screen's 1000x1000 coordinates; the rest of the screen looks as last shown.\n")
# With the whole screen after the parts (VLMPlanner.delta_whole), smaller, the model reads its points off that.
WHOLE = "The whole screen:"
DELTA_WHOLE_TEXT = ("- A screenshot may show the parts of the screen that changed since the last one, after the words "
                    f"\"{CHANGED}\", each part after its number and its place on the screen as (left, top)-(right, "
                    f"bottom) in the screen's 1000x1000 coordinates, and then the whole screen at a lower resolution, "
                    f"after the words \"{WHOLE}\".\n")
# The model reads a point off the picture it looks at, so a point in a part comes in the part's own coordinates: the
# call names the part, and the planner puts the point back on the screen (on_screen).
PART = {"type": "integer",
        "description": ("The number of the changed part that `coordinate` lies in, when it lies in one; "
                        "`coordinate` is then in that part's own 1000x1000 coordinates.")}


def tool(delta: bool = False, own: Sequence[Tool] = ()) -> dict:
    """The computer_use tool; with delta frames a call may name the changed part its point lies in (PART); the calls of
    our own (brief.own_tools) are actions of it like the others."""
    if not (delta or own):
        return TOOL
    f = TOOL["function"]
    props = {**f["parameters"]["properties"], **({"part": PART} if delta else {})}
    for t in own:
        a = props["action"]
        props["action"] = {**a, "description": f"{a['description']}\n* `{t.name}`: {t.text}", "enum": [*a["enum"], t.name]}
        props |= {arg: {**what, "description": f"Required only by `action={t.name}`: {what['description']}."}
                  for arg, what in t.args.items()}
    text = f["description"].replace(NO_LAUNCHER, "") if OPEN_APP in own else f["description"]
    return {**TOOL, "function": {**f, "description": text, "parameters": {**f["parameters"], "properties": props}}}


# What Qwen3.8's chat template writes at the top of the system message when the request thinks, by reasoning effort
# (medium writes nothing). Thinking switched per request would otherwise make two conversations that part at the
# first token, each with its own cache; in auto this stands in the system message of every request instead.
REASONING_INSTRUCTIONS = {
    "xhigh": ("Reasoning effort is set to xhigh. Please think carefully through the task, validate key assumptions, "
              "consider plausible alternatives, and prioritize correctness, consistency, and clarity in the final "
              "answer."),
    "low": ("Reasoning effort is set to low. Keep your thinking brief and focused, moving directly to the conclusion "
            "without unnecessary elaboration."),
}


def tools_text(spec: dict) -> str:
    """The tool as Qwen3's template lays it out in the system message."""
    return ("# Tools\n\n"
            "You have access to the following functions:\n\n"
            "<tools>\n" + json.dumps(spec, ensure_ascii=False) + "\n</tools>\n\n"
            "If you choose to call a function ONLY reply in the following format with NO suffix:\n\n"
            "<tool_call>\n<function=example_function_name>\n<parameter=example_parameter_1>\nvalue_1\n</parameter>\n"
            "<parameter=example_parameter_2>\nThis is the value for the second parameter\nthat can span\n"
            "multiple lines\n</parameter>\n</function>\n</tool_call>\n\n")


def system_prompt(today: str, spoken: bool = False, tools: dict | None = TOOL, batch: bool = False,
                  terse: bool = False, delta: bool = False, quiet: bool = False, whole: bool = False,
                  machine: Machine = Machine(), alongside: bool = False, runs_on: str = "") -> str:
    """The system message. tools: the computer_use tool (see tool), or None for a format whose encoder writes it from the
    request's tools field (Qwen4). batch: a reply may make several calls, run one after another before the next
    screenshot (the scaffold's own text asks for a single one). terse: the line before the call is a few words. delta: says how
    a screenshot made of the changed parts reads, and a call may name the part its point lies in (VLMPlanner.delta);
    with whole, the parts come with the whole screen after them, smaller, and points are read off that.
    quiet: a UI step is the call alone, no words. machine: named where its agent says what it is. alongside: spoken
    words come while they are being said, and a step chosen from them runs at once (brief.ALONGSIDE_TEXT). runs_on: the
    model it goes to, named where the planner knows it; who the model is (brief.identity) goes beside the machine, where
    that says what it is."""
    calls = "One or more <tool_call>...</tool_call> blocks" if batch else "A single <tool_call>...</tool_call> block"
    return (
        "You are a multi-purpose intelligent assistant. Based on my requests, you can use tools to help me complete various tasks.\n\n"
        + (tools_text(tools) if tools else "") +
        "<IMPORTANT>\nReminder:\n"
        "- Function calls MUST follow the specified format: an inner <function=...></function> block must be nested within <tool_call></tool_call> XML tags\n"
        "- Required parameters MUST be specified\n"
        + ("- Write nothing before or after the function call\n" if quiet else
           "- You may provide optional reasoning for your function call in natural language BEFORE the function call, but NOT after\n") +
        "- If there is no function call available, answer the question like normal with your current knowledge and do not tell the user about function calls\n"
        f"- The current date is {today}.\n"
        # Who it is and what it runs on, beside the computer it drives, where that computer says what it is: a desktop
        # that says nothing of itself (an OSWorld guest) keeps the prompt OSWorld's runs were measured with.
        + (f"- You are {identity(runs_on)}.\n- You operate {machine.called}.\n" if machine.platform else "") +
        f"- {GRID}\n"
        f"- Collapsed screenshots appear as text: {COLLAPSED}\n"
        + ((DELTA_WHOLE_TEXT if whole else DELTA_TEXT) if delta else "") +
        "</IMPORTANT>\n\n"
        "# Response format\n\n"
        "For normal UI interaction steps:\n"
        + ("" if quiet else "1) Action: a few words naming what to do in the UI.\n" if terse else
           "1) Action: a short imperative describing what to do in the UI.\n")
        + ("" if quiet else "2) ")
        + (f"{calls}. {BATCH_TEXT}\n\n" if batch else f"{calls}.\n\n")
        + ("Write no words before or after the call.\n\n" if quiet else "") +
        "For terminal steps, you may either:\n"
        "- output a final natural-language response with no tool call, or\n"
        "- use a terminal tool call such as call_user or terminate.\n\n"
        "Rules:\n"
        + ("- For non-terminal UI steps, output the <tool_call> block" + ("s" if batch else "") + " and nothing else.\n"
           if quiet else
           "- For non-terminal UI steps, output exactly in the order: Action, then the <tool_call> blocks.\n"
           if batch else "- For non-terminal UI steps, output exactly in the order: Action, <tool_call>.\n")
        + ("- Be brief: one short sentence for a final response.\n" if quiet else
           "- Be brief: a few words for Action, and one short sentence for a final response.\n" if terse else
           "- Be brief: one sentence for Action.\n")
        + ("- Do not output anything after the last tool call.\n" if batch else
           "- Do not output anything after a tool call.\n") +
        "- Use call_user when you need user information or confirmation.\n"
        "- Use terminate when you want to explicitly end the task with a success or failure status.\n"
        # Not told so, the model speaks to the user of the user ("The user's new instruction seems unrelated ..."), and
        # in English whatever they speak.
        "- A final response, and the text of call_user, go to me as they are: speak to me, in the language I use.\n"
        f"- {WATCH_TEXT}\n"
        "- If the task is infeasible, say so explicitly in the response."
    ) + ("\n\n" + SPEECH_TEXT + ("\n\n" + ALONGSIDE_TEXT if alongside else "") if spoken else "")


def opening(words: str, spoken: bool, before: int = 0) -> str:
    """The text of the first message: the user's words (brief.laid_out) as the scaffold asks for the next move by them.
    Words an open microphone heard come alone, as later ones do: asked for a move, the model makes one of any talk.
    `before`: the steps left out before it."""
    previous = f"{before} earlier steps, not shown." if before else "None"
    if spoken:
        return f"\n{words}" + (f"\n\nPrevious actions:\n{previous}" if before else "")
    return ("\nPlease generate the next move according to the UI screenshot, instruction and previous actions.\n\n"
            f"{words}\n\nPrevious actions:\n{previous}")


# ------------------------------------------------------------------ parsing

def tool_call_text(name: str, args: dict) -> str:
    """A call written the way Qwen writes it."""
    params = "".join(f"<parameter={k}>\n{v if isinstance(v, str) else json.dumps(v, ensure_ascii=False)}\n</parameter>\n"
                     for k, v in args.items())
    return f"<tool_call>\n<function={name}>\n{params}</function>\n</tool_call>"


def parse_reply(text: str) -> tuple[str, dict | None]:
    """The reply's one-line action and its first computer_use call (None when it made none)."""
    line, calls = parse_calls(text)
    return line, (calls[0] if calls else None)


def parse_calls(text: str) -> tuple[str, list[dict]]:
    """The reply's one-line action and its computer_use calls in the order written. The model sometimes writes
    more than one: a mouse_move to a place, then the scroll or left_click_drag that starts there. The words before
    the call may first describe the screen; their last line says what the call does, and names the step."""
    body = re.sub(r"<think>.*?</think>", "", text or "", flags=re.DOTALL)
    head = body.split("<tool_call>", 1)[0].strip()
    line = re.sub(r"^\s*(\d\)\s*)?Action\s*:\s*", "", head.splitlines()[-1] if head else "").strip()
    calls = []
    for block in re.findall(r"<tool_call>(.*?)(?:</tool_call>|$)", body, re.DOTALL):
        call = _xml_call(block) or _json_call(block)
        if call is not None:
            calls.append(call)
    return line, calls


STRINGS = {k for k, v in TOOL["function"]["parameters"]["properties"].items() if v.get("type") == "string"}
TEXT_SO_FAR = re.compile(r"<parameter=text>\n(.*?)(?:\n</parameter>|$)", re.DOTALL)      # what a call types, written so far


def _words(reply: str) -> str:
    """A reply's words, without its calls."""
    return re.sub(r"<tool_call>.*", "", reply, flags=re.DOTALL)


INTENT = re.compile(r"^(?:(?:now|so|actually|first|then|next|ok|okay),? )*(?:let me|let's|i'll|i will|i need to|i should|i can) "
                    r"(?:(?:now|first|just|also|try|start by) )*", re.IGNORECASE)


def meant(thinking: str) -> str:
    """What the model is about to do, for a reply with no words before its call: the last sentence of its thinking, as
    a line for the overlay ("Let me click on "Power" first." is "Click on "Power" first.")."""
    last = re.split(r"(?<=[.!?])\s+|\n", thinking.strip())[-1]
    said = INTENT.sub("", last)
    return said[:1].upper() + said[1:]


def in_own_form(reply: str) -> str:
    """A reply with a call written <invoke name="...">, as Qwen4 now and then does, in Qwen's own form."""
    def call(m: re.Match) -> str:
        return tool_call_text(m[1], dict(re.findall(r'<parameter name="([^"]*)">(.*?)</parameter>', m[2], re.DOTALL)))
    return re.sub(r'<invoke name="([^"]*)">(.*?)</invoke>', call, re.sub(r"</?function_calls>\s*", "", reply),
                  flags=re.DOTALL)


def _xml_call(block: str) -> dict | None:
    """Qwen's template writes a parameter as "<parameter=NAME>\\n" + value + "\\n</parameter>", a string value raw
    and any other as JSON. Only those two newlines are the format's: a text typed with its Enter ends in one of
    its own, and a text that looks like JSON is still text."""
    m = re.search(r"<function=([^>]+)>", block)
    if not m or m.group(1).strip() != "computer_use":
        return None
    params: dict = {}
    for name, value in re.findall(r"<parameter=([^>]+)>\n?(.*?)\n?</parameter>", block, re.DOTALL):
        name = name.strip()
        if name == "text":
            params[name] = value
            continue
        value = value.strip()
        if name not in STRINGS and value[:1] in "[{":
            try:
                params[name] = json.loads(value)
                continue
            except json.JSONDecodeError:
                pass
        params[name] = value
    return params or None


def _json_call(block: str) -> dict | None:
    try:
        d = json.loads(block.strip())
    except json.JSONDecodeError:
        return None
    if isinstance(d, dict) and d.get("name") == "computer_use" and isinstance(d.get("arguments"), dict):
        return d["arguments"]
    return None


def _xy(call: dict) -> tuple[float, float] | None:
    """The point a call gives in its coordinate, as written (the model's 0..999 square, or a part's)."""
    xy = call.get("coordinate")
    if isinstance(xy, str):
        xy = [float(v) for v in re.findall(r"-?\d+(?:\.\d+)?", xy)]
    if not (isinstance(xy, (list, tuple)) and len(xy) >= 2):
        return None
    return number(xy[0]), number(xy[1])


def on_screen(calls: list[dict], parts: tuple | None) -> list[dict]:
    """The calls with each point given in a changed part (its number in `part`) moved onto the screen's 0..999
    square. `parts`: every part shown in the conversation, in the order they are numbered from 1 (a part stays
    where it was cut). A number that names no part leaves the point as given."""
    out = []
    for c in calls:
        if "part" not in c:
            out.append(c)
            continue
        m = re.search(r"\d+", str(c["part"]))           # 2, "2" or "Part 2"
        n, c = int(m.group()) if m else 0, {k: v for k, v in c.items() if k != "part"}
        xy = _xy(c)
        if parts and xy and 1 <= n <= len(parts):
            l, t, r, b = parts[n - 1][2]
            c["coordinate"] = [round(999 * l + xy[0] * (r - l), 1), round(999 * t + xy[1] * (b - t), 1)]
        out.append(c)
    return out


def _keys(raw) -> str:
    """The combo a call gives, as a list of keys or as text, in its one form (keys.combo)."""
    if isinstance(raw, str):
        try:
            raw = json.loads(raw)
        except json.JSONDecodeError:
            pass
    said = "+".join(str(k) for k in raw) if isinstance(raw, list) else str(raw)
    return keys.combo(said.translate(str.maketrans("", "", " \"'[]")))


class UnusableReply(Exception):
    """The reply holds neither an action nor words for the user, or it holds the chat format's own markers, or it is
    garbled, or its call is none of the actions or lacks what they need: the generation went wrong. The core treats it
    as a failed request."""


# How a reply begins when the server computed it on corrupted state: vLLM 0.28 serving a hybrid model (Qwen3.8's
# Gated DeltaNet layers) with prefix caching, MTP and full CUDA graphs can restore NaN state from a cached block
# (vLLM issue 55766), and every token after it reads "!". The planner stops reading such a reply and asks once more
# under a fresh cache salt, which computes the conversation again in new blocks (_post).
GARBLED = "!" * 16
# The opening of a call, up to the action's name, written into a request without thinking under bare (VLMPlanner.bare):
# the reply goes on from there. The template ends the written message where it stops, dropping a trailing newline,
# so the opening stops before it; what the model then reads is, token for token, the start of a reply that opens
# with a call.
BARE = "<tool_call>\n<function=computer_use>\n<parameter=action>"
# The same opening for Qwen4, on a server that continues the message (VLMPlanner.server_continues: vLLM's Qwen4
# renderer patched to continue the last message). The text goes on the prompt as it
# stands, and Qwen4 writes ">" and the newline after it as two tokens, so the opening keeps the newline: the model's
# first token is the action's name, and the 15 tokens before it are those the model writes itself.
BARE_QWEN4 = BARE + "\n"


def to_decision(line: str, call: dict | list[dict] | None, width: float, height: float,
                text: str = "") -> Decision:
    """The core's decision for one reply; coordinates go from the model's 0..999 square to screen pixels.
    A reply with no call is the model's last word to the user (`text` is the reply without its think block).
    Several calls run as one action, in order ("seq"); what is not an action among them (a screenshot, a last
    word) waits for the next turn, which brings the new picture."""
    calls = call if isinstance(call, list) else ([] if call is None else [call])
    steps = []
    for c in calls if len(calls) > 1 else ():
        d = _decision(line, c, width, height)
        if d.kind == "act" and d.step is not None and not (d.step.kind == "wait" and not d.step.args.get("seconds")):
            steps.append(d.step)
    if len(steps) > 1:
        d = Decision("act", Step("seq", args={"steps": [{"kind": s.kind, "args": s.args} for s in steps]}, label=line))
    elif steps:
        d = Decision("act", steps[0])
    else:
        d = _decision(line, calls[0] if calls else None, width, height, text)
    if wrong := check_decision(d):
        raise UnusableReply(wrong)
    return _worded(d, line)


def _worded(d: Decision, line: str) -> Decision:
    """An action with its words for the overlay (brief.named), a click with the name they give what it clicks."""
    if d.kind != "act" or d.step is None:
        return d
    name = thing_clicked(line) if d.step.kind == "click" else ""
    return replace(d, step=named(replace(d.step, args={**d.step.args, "name": name}) if name else d.step, line))


def _decision(line: str, call: dict | None, width: float, height: float, text: str = "") -> Decision:
    """One call's decision (see to_decision)."""
    if call is None:
        said = text.strip() or line
        if not said or "<|im_start|>" in said or "<parameter" in said or said.startswith(GARBLED):
            raise UnusableReply(said[:80] or "the reply is empty")
        return Decision("say", text=said)
    action = re.sub(r"[\s-]+", "_", str(call.get("action", "")).strip().lower())   # "Left_click", "left click"

    def point() -> dict:
        xy = _xy(call)
        if xy is None:
            return {}
        x, y = xy
        if 0 <= x <= 999 and 0 <= y <= 999:      # on the scaffold's grid: a point of the screen, scaled to it
            return {"x": min(round(x * width / 999), int(width) - 1), "y": min(round(y * height / 999), int(height) - 1)}
        # Off the grid (the model wrote, say, the picture's own pixels): scaled all the same, it falls off the screen
        # and the core refuses it, so the model hears its click did not happen; pinned to the edge it clicked there.
        return {"x": round(x * width / 999), "y": round(y * height / 999)}

    label = line or action
    if action in CLICKS:
        button, count = CLICKS[action]
        args = {**point(), "button": button, "count": count}
        if call.get("text"):
            args["hold"] = _keys(call["text"])
        return Decision("act", Step("click", args=args, label=label))
    if action in ("mouse_move", "left_click_drag"):
        return Decision("act", Step("move" if action == "mouse_move" else "drag", args=point(), label=label))
    if action in ("left_mouse_down", "left_mouse_up"):
        return Decision("act", Step("mouse_down" if action == "left_mouse_down" else "mouse_up", args=point(),
                                    label=label))
    if action == "type":
        return Decision("act", Step("type", args={"text": str(call["text"])} if "text" in call else {}, label=label))
    combo = _keys(call.get("keys", []))
    if action == "key":
        return Decision("act", Step("keys", args={"combo": combo} if combo else {}, label=label))
    if action in ("key_down", "key_up"):
        return Decision("act", Step(action, args={"key": combo.split("+")[0]} if combo else {}, label=label))
    if action in ("scroll", "hscroll"):
        args = {"amount": int(number(call.get("pixels"))), "axis": "h" if action == "hscroll" else "v", **point()}
        if call.get("text"):
            args["hold"] = _keys(call["text"])
        return Decision("act", Step("scroll", args=args, label=label))
    if action == "wait":
        return Decision("act", Step("wait", args={"seconds": wait_seconds(call.get("time"))}, label=label))
    if action == "screenshot":      # nothing to do: the next turn brings a new picture anyway
        return Decision("act", Step("wait", args={"seconds": 0.0}, label=label))
    if action == OPEN_APP.name:
        return Decision("act", replace(next(iter(open_app(call)), Step("activate_app")), label=label))
    if action == STAY_QUIET.name:
        return Decision("say")
    if action == "call_user":
        return Decision("say", text=str(call.get("text", "")) or line)
    if action == "terminate":
        ok = str(call.get("status", "success")).lower() not in ("failure", "fail", "failed", "infeasible")
        return Decision("done", text=line) if ok else Decision("say", text=line or tr("This was not done."))
    return Decision("act", Step(action, label=label))       # none of the tool's: to_decision refuses it


# ---------------------------------------------------------------- the planner

@dataclass
class Turn:
    image: str                 # the picture as a data URL (PNG or JPEG); "" once collapsed for good
    reply: str                 # what the model said after thinking, its call in Qwen's XML form included
    reasoning: str = ""        # its thinking, sent back in the message's reasoning field for the template to lay out
    note: str = ""             # what became of the action this reply asked for, told with the next picture
    words: Words = Words()     # what the user had said by its picture (laid out with the others, see laid_out)
    seen: int = 0              # history records there were when this turn was asked for
    called: bool = True        # the reply made a call: the next picture comes back as its result
    ended: bool = False        # the reply was the model's last word on the task (terminate, call_user), a call though
                               # it is: the user speaks next (see told)
    parts: tuple | None = None  # how its picture went out: None whole, else the changed parts (part_views)
    glance: object = None      # its picture shrunk (frames.glance), to tell a loop from moves that change the screen;
                               # dropped once the turn is further back than a loop reaches
    hushed: bool = False       # part of a loop: goes back as its calls alone (see _hush)

    @property
    def told(self) -> bool:
        """Whether the reply spoke to the user: words alone, or the call that ends the task."""
        return not self.called or self.ended


@dataclass
class VLMPlanner(ModelPlanner):
    url: str                   # .../v1
    model: str
    key: str = ""
    think: str = "on"          # "on" (the model's default, its OSWorld numbers), "off", or "auto" (see _thinks)
    effort: str = ""           # reasoning_effort for thinking: xhigh (the template's default), medium or low
    think_switch: str = "template"  # qwen4, how thinking goes on and off per request: "template" renders the request
                                    # thinking or not, "budget" renders every request thinking and gives one that is
                                    # not to think a thinking budget of 0 tokens (see _template_kwargs)
    think_cap: int = 0         # qwen4: a request that thinks reasons at most this many tokens, then the server closes
                               # the think block (thinking_token_budget); 0 leaves it to the model
    recheck: bool = False      # auto: a last word said without thinking is asked for again with thinking (see _step)
    final_think: str = "always"  # auto, when the user finishes: "always" think it over; "changed" only when the
                                 # words are not those the model last acted on while they spoke (see _thinks)
    dialect: str = "qwen3"     # message format: "qwen3" (Qwen-CUA scaffold) or "qwen4" (see the module docstring)
    batch: bool = False        # the system prompt lets a reply make several calls (see system_prompt)
    terse: bool = False        # the system prompt asks for a few words before the call (see system_prompt)
    quiet: bool = False        # the system prompt asks for the call alone on a UI step (see system_prompt)
    bare: bool = False         # quiet, and a request without thinking writes the opening of the call (_opening);
                               # qwen4: replies go back without their words (_reply)
    server_continues: bool = False  # qwen4: the server continues a final message (CONT=1), so bare writes the
                                    # opening there too (BARE_QWEN4); vLLM's own Qwen4 renderer refuses it
    spoken: bool = False       # the request is spoken: the system prompt says how speech comes in
    alongside: bool = False    # spoken words come while they are being said (see the module docstring)
    regroup: str = "end"       # when an utterance goes back whole where it began: "end" once said, "beat" at every picture
    warm_up: bool = True       # prefill the settled conversation once the words stop changing (see warm)
    machine: Machine = Machine()    # the computer it drives: named in the system prompt, its own calls offered (tool)
    runs_on: str = ""          # the model it runs on as the system prompt names it ("qwen4-35b-a3b"); "" names none
    max_tokens: int = 4096
    timeout: float = 120.0
    image_max: int = 20        # screenshots kept as pictures; older ones collapse to text (the scaffold's numbers)
    resend: bool = False       # every picture whole in every request; by default the server gets each once (_picture)
    server: str = ""           # the server's kind (models.server.server_kind): Ollama reads no chat_template_kwargs and
                               # takes thinking as a top-level reasoning_effort (see _ollama)
    fold: int = 10             # how many collapse at once, so the cached prefix holds between folds
    image_limit: int = 24      # images one request may carry (the server's --limit-mm-per-prompt); parts count one each
    context: int = 131072      # the server's window in tokens (vLLM's max_model_len, llama-server's -c); a request it
                               # refuses as too long sets it to the window the refusal names
    delta: float = 0.0         # above 0: a picture whose changed parts cover at most this share of the screen goes as
                               # those parts alone (frames.changed_parts), read against the screen last shown
    delta_whole: int = 0       # delta: above 0, the parts come with the whole screen after them this many pixels wide
                               # (frames.shrunk), and the model reads its points off that
    _heard: Words = Words()    # the words the model saw last
    _warmed: tuple = ()        # the words last warmed, how many turns the conversation had then, and the picture
    _latest: str = ""          # the newest picture a request carried since the last reply joined the conversation
    _turns: list[Turn] = field(default_factory=list)
    _folded: int = 0
    _dropped: int = 0          # the first turns, left out of the conversation altogether (see _trim)
    _trimmed: int = 0          # len(calls) at the last trim: only requests after it say how long the conversation is
    _pending: dict = field(default_factory=dict)   # request -> (turn, note, canvas): replies not yet acted on
    _today: str = ""           # the date on the screen being driven, as the system prompt states it
    _lock: threading.Lock = field(default_factory=threading.Lock)
    _cancelled: set[str] = field(default_factory=set)
    _open: dict = field(default_factory=dict)      # request -> its reply's stream while it comes in (see cancel)
    _held: set = field(default_factory=set)        # uuids of the pictures the server has had
    _uids: dict = field(default_factory=dict)      # picture (base64) -> its uuid
    _salt: str = ""            # the prefix-cache salt every request carries once a reply has come back garbled
    _first: dict = field(default_factory=dict)     # request -> when the first word of its latest reply came
    _canvas: object = None     # delta: the screen as the model was last shown it (an RGB array)
    _base: int = 0             # delta: the step whose picture last went whole; parts are read against it and after
    _released: int = 0         # the first turns whose pictures are let go (see _release)

    @property
    def address(self) -> str:
        return self.url

    def __call__(self, req: Plan) -> Decision:
        return self._step(req)

    def cancel(self, request: str) -> None:
        """The core no longer wants this reply: stop reading it, and keep it out of the conversation. Its connection
        is shut at once, so the server drops the request even before the first word comes (a llama-server with one
        slot would otherwise compute all of it while the next request waits)."""
        with self._lock:
            self._cancelled.add(request)
            self._pending.pop(request, None)
            stream = self._open.get(request)
        if stream is not None:
            _shut(stream)

    def accept(self, request: str) -> None:
        """The core acted on this reply: it joins the conversation, and replies asked for alongside it are void."""
        with self._lock:
            got = self._pending.pop(request, None)
            self._pending.clear()
            if got is None:
                return
            turn, note, canvas = got
            if self._turns:
                self._turns[-1].note = note
            self._turns.append(turn)
            if len(self._turns) > LONGEST_LOOP:
                self._turns[-LONGEST_LOOP - 1].glance = None
            self._latest = ""
            self._heard = turn.words
            if canvas is not None:
                self._canvas = canvas
                if turn.parts is None:
                    self._base = len(self._turns)
            ahead = self._fold_ahead()
            self._release()
        if ahead:
            self._background(ahead)

    def _release(self) -> None:
        """Let go of the pictures that will not go out again: those of the turns collapsed for good (folding only
        grows), but the newest turn's, which the next request compares with its own (see _thinks), and those of
        requests given up. Once a reply joins the conversation the requests asked alongside it are void, so none still
        out can need one of them sent whole (see _whole). Kept, they would fill the memory of a long session (about
        200 KB a step)."""
        upto = min(self._folded, len(self._turns) - 1)
        for t in self._turns[self._released:upto]:
            t.image = ""
            if t.parts:
                t.parts = tuple((place, "", rest) for place, _, rest in t.parts)
        self._released = max(self._released, upto)
        kept = {url for t in self._turns[self._released:] for url in self._pictures(t)}
        for url in self._uids.keys() - kept:
            self._held.discard(self._uids.pop(url))

    def _pictures(self, t: Turn) -> list[str]:
        """What a turn's picture goes out as: whole, or its changed parts (and the whole after them, smaller)."""
        if t.parts is None:
            return [t.image]
        return [url for _, url, _ in t.parts] + ([shrunk(t.image, self.delta_whole)] if t.parts and self.delta_whole else [])

    def _fold_ahead(self) -> list[dict] | None:
        """When the next request collapses pictures: the conversation as it will read, through the newest picture
        (the one the reply just accepted answered), to prefill while the action runs. A fold changes the conversation
        from its first collapsed picture on, so the request after it computes the pictures kept all over again, and
        takes two to three times as long as the others; begun here, that work overlaps the action and the look after
        it. Only where it reads the template as the next request will (thinking always on, always off, or by budget).
        It stops at the picture, before the reply: llama-server continues a conversation that ends on a reply, and
        refuses one with a call in it (400), and a reply closed by a message after it leaves the hybrid model no
        state to go back to: the request after would find next to nothing cached. Through the picture, it computes the
        reply and the new picture alone, a tenth of the time. On vLLM the reply is the only extra."""
        if (not self.warm_up or self.delta > 0 or self._fold() <= self._folded
                or not (self.think in ("on", "off") or self._budgeted())):
            return None
        messages = self._messages(self._turns[-1].image, self._layout() + [""])
        reply = max(i for i, m in enumerate(messages) if m["role"] == "assistant")
        return _warm_cut(messages[:reply], True) if any(map(_pictured, messages[:reply])) else None

    def _step(self, req: Plan) -> Decision:
        """One request. Several may be out at once (the core asks again when the user's words change); each reads
        the conversation as it stands, and only the reply the core acts on joins it (see accept)."""
        now = Words.of(req)
        image = data_url(req.observation)
        glanced = glance(image)
        pixels = pixels_of(image) if self.delta > 0 else None
        with self._lock:
            if not self._today:
                self._today = screen_date(req.observation)
            note = self._note(req.history, glanced, req.unfinished)
            words = self._layout(now)
            self._trim()
            run = self._run()
            period, rounds = loop_of(run) if self._came_back(glanced) else (0, 0)
            self._hush(period * rounds)
            parts, canvas = self._parts(pixels)
            messages = self._messages(image, words, note, parts)
            self._latest = image if parts is None else ""      # warm() reads a whole picture in, not parts
            shown = tuple(p for t in self._turns if t.parts for p in t.parts) + (parts or ())
            think = self._thinks(now, note, image)
        t0 = time.monotonic()
        try:
            reply, reasoning, usage, finish = self._post(messages, req.request, think=think)
        except RuntimeError as ex:
            window = window_of(str(ex))
            if not window:
                raise
            with self._lock:                     # too long for the server: shorter, and once more
                self.context = min(self.context, window)
                self._trim(over=True)
                messages = self._messages(image, words, note, parts)
            reply, reasoning, usage, finish = self._post(messages, req.request, think=think)
        around = run[-period] if period else ""      # the call that would go on round the loop the note told of
        asked: set[str] = set()
        while req.request not in self._cancelled:
            why = next((w for w in self._amiss(reply, finish, think, around, req.partial) if w not in asked), "")
            if not why:
                break
            asked.add(why)
            self.calls.append(self._call(req.request, t0, usage, reply, why, think))    # it goes in the trace only
            t0, think = time.monotonic(), THINK_AGAIN.get(why, think or self.think == "auto")
            reply, reasoning, usage, finish = self._post(messages, req.request, think=think,
                                                         temperature=0.0 if why in THINK_AGAIN else SAMPLED)
        line, call = parse_calls(reply)
        line = line or (meant(reasoning) if call else "")
        full = (f"<think>\n{reasoning}\n</think>\n\n" if reasoning else "") + reply
        self.calls.append(replace(self._call(req.request, t0, usage, full,
                                             "cancelled" if req.request in self._cancelled else finish, think),
                                  parts=-1 if parts is None else len(parts)))
        s = req.observation.screen
        d = to_decision(line, on_screen(call, shown), s.width, s.height, _words(reply))
        with self._lock:
            if req.request not in self._cancelled and not only_waits(req, d):       # else it leaves no trace
                turn = Turn(image, reply, reasoning, words=now, seen=len(req.history), called=bool(call),
                            ended=d.kind != "act", parts=parts, glance=glanced)
                self._pending[req.request] = (turn, note, canvas)
        return d

    def _amiss(self, reply: str, finish: str, think: bool, around: str, partial: bool = False) -> Iterator[str]:
        """What is wrong with a reply, for each of which it is asked for once more.
        overthought: its thinking ran to the reply's cap and the reply never began, as it would each time.
        rethought (recheck): the last word of the task, said without thinking (not while the user is still speaking:
        then it is no last word).
        looped: it goes on round a loop (`around`, its next call). Each round adds a copy of the same reply to the
        history, and greedy decoding copies it again even when the thinking before it says to do something else.
        unusable: it holds neither a call that can run nor words for the user.
        miscalled: its words name one mouse button and its call clicks with another. If they still differ, the call runs
        and the overlay says what it does (brief.named)."""
        line, call = parse_calls(reply)
        if think and finish == "length" and not call:
            yield "overthought"
        if self.recheck and self.think == "auto" and not think and not call and not partial:
            yield "rethought"
        if around and json.dumps(call, sort_keys=True) == around:
            yield "looped"
        try:
            step = to_decision(line, call, 1000, 1000, _words(reply)).step
        except UnusableReply:
            yield "unusable"
        else:
            if call and miscalled(line, step):
                yield "miscalled"

    def check_done(self, c: CheckDone) -> tuple[bool, str]:
        """A second look at the model's last word on a task (protocol.CheckDone): the user's words, its words and the
        screen as it is, in a request of its own; (done, what is left)."""
        # Where the server bounds thinking (vLLM's budget), every ending is asked what is left, thinking. Elsewhere
        # it is asked without: an ending in words what is left, a done only what goes against it (brief.CHECK_QUESTION).
        think = self.dialect == "qwen4" and self.server == VLLM
        question = done_question(c, think)
        body = {"model": self.model, "max_tokens": 1024 if think else 256, "temperature": 0.0,
                "messages": [{"role": "user", "content": [
                    {"type": "image_url", "image_url": {"url": data_url(c.observation)}},
                    {"type": "text", "text": question}]}],
                "chat_template_kwargs": {"enable_thinking": think}, **self._ollama(False),
                **({"thinking_token_budget": REPLY_THINKING} if think else {})}
        return check_answer(self._answer(body)[0])

    def check_yes(self, c: CheckYes) -> bool:
        """Whether the user's words say yes to the step put to them (brief.YES_QUESTION)."""
        return yes_answer(*self._question(yes_question(c), 64))

    def heard_talk(self, words: str) -> bool:
        """Whether words heard with nothing going on were said to somebody else (brief.TALK_QUESTION)."""
        return is_talk(self._question(TALK_QUESTION.format(words=words), 8)[0])

    def _question(self, text: str, tokens: int) -> tuple[str, str]:
        """The answer to a question asked by itself, without thinking or a picture."""
        return self._answer({"model": self.model, "max_tokens": tokens, "temperature": 0.0,
                             "messages": [{"role": "user", "content": text}],
                             "chat_template_kwargs": {"enable_thinking": False}, **self._ollama(False)})

    def _answer(self, body: dict) -> tuple[str, str]:
        """The text of a reply asked for in one piece (the second looks), and why it stopped."""
        with urllib.request.urlopen(self._request(body), timeout=self.timeout) as r:
            choice = json.loads(r.read())["choices"][0]
        return choice["message"].get("content") or "", choice.get("finish_reason") or ""

    def _request(self, body: dict) -> urllib.request.Request:
        req = urllib.request.Request(self.url.rstrip("/") + "/chat/completions", data=json.dumps(body).encode(),
                                     method="POST", headers={"Content-Type": "application/json"})
        if self.key:                               # a redirect does not take it along to another host
            req.add_unredirected_header("Authorization", f"Bearer {self.key}")
        return req

    def _call(self, request: str, t0: float, usage: dict, reply: str, finish: str, think: bool) -> Call:
        first = self._first.pop(request, None)
        return Call(request, time.monotonic() - t0, usage.get("prompt_tokens", 0), usage.get("completion_tokens", 0),
                    (usage.get("prompt_tokens_details") or {}).get("cached_tokens") or 0, reply, finish, think,
                    round(first - t0, 3) if first is not None and first >= t0 else 0.0)

    def warm(self, words: str) -> bool:
        """The user's words have stopped changing: send the conversation as it will read once they are final (the
        utterance whole where it began, see laid_out), through the newest picture a request has carried since the
        last reply (up to the last reply when there is none), as a prefill in the background, so the request after
        the final computes little beyond the words after its picture. Nothing joins the conversation and a failure
        changes nothing. False when there is nothing to warm: no utterance the model saw is still coming."""
        with self._lock:
            image, h = self._latest, self._heard
            if (not (self.warm_up and self._turns and h.partial) or (self.dialect == "qwen4" and not self._budgeted())):
                return False
            now = Words(h.first, h.said[:-1] + (words,), False)
            if (now, len(self._turns), image) == self._warmed:
                return False
            words_now = self._layout(now)
            if words_now[:-1] == self._layout():
                return False                 # nothing to regroup: the cache already holds it
            messages = _warm_cut(self._messages(image, words_now[:-1] + [""]), bool(image))
            self._warmed = (now, len(self._turns), image)
        self._background(messages)
        return True

    def prefill(self, req: Plan) -> bool:
        """Read the request `req` would make into the server's cache: its words taken as final, its picture the screen
        as it is now, the conversation laid out as the request after the final will have it; continued by one token, so
        the reply is not asked for. The plan from the same words on the same screen then finds all of it cached but the
        opening of the reply. Nothing joins the conversation, and a failure changes nothing. False where the request
        after would not read it the same: thinking switched per request (auto) in Qwen4's template, which writes it on
        the first line, or parts of a screen (delta), which depend on the screen last shown."""
        if not self.warm_up or self.delta > 0 or (self.dialect == "qwen4" and self.think == "auto" and not self._budgeted()):
            return False
        now = Words.of(req)
        image = data_url(req.observation)
        glanced = glance(image)
        with self._lock:
            if not self._today:
                self._today = screen_date(req.observation)
            note = self._note(req.history, glanced, req.unfinished)
            words = self._layout(now)
            self._trim()
            run = self._run()
            period, rounds = loop_of(run) if self._came_back(glanced) else (0, 0)
            self._hush(period * rounds)
            messages = self._messages(image, words, note, None)
        self._prefill(messages)
        return True

    def _background(self, messages: list[dict]) -> None:
        threading.Thread(target=self._prefill, args=(messages,), daemon=True).start()

    def _prefill(self, messages: list[dict]) -> None:
        """Compute a conversation into the server's prefix cache: continue its last message by one token. Qwen4's
        encoder continues no message: it closes the last one, which leaves the prefix through the picture the same."""
        body = {"model": self.model, "messages": messages, "max_tokens": 1, "temperature": 0.0,
                **({} if self.dialect == "qwen4" else {"continue_final_message": True, "add_generation_prompt": False}),
                "chat_template_kwargs": self._template_kwargs(self.think != "off"), **self._salted(), **self._tools(),
                **self._ollama(self.think != "off")}
        t0 = time.monotonic()
        try:
            with urllib.request.urlopen(self._request(body), timeout=self.timeout) as r:
                usage = json.loads(r.read()).get("usage") or {}
            self._had(messages)
            self.warmups.append((round(time.monotonic() - t0, 3), usage.get("prompt_tokens", 0),
                                 (usage.get("prompt_tokens_details") or {}).get("cached_tokens") or 0))
        except Exception as e:                   # a warm-up that fails leaves the cache as it was
            if isinstance(e, urllib.error.HTTPError) and e.code == 400:
                self._held.clear()                # perhaps a picture the server no longer holds: send them whole
            self.warmups.append((round(time.monotonic() - t0, 3), 0, 0))

    def _thinks(self, now: Words, note: str, image: str) -> bool:
        """Whether this request asks the model to think. "auto" thinks when the user has just said something (a new
        utterance, or the words of one it saw still coming have come whole), and when the model may be stuck: its last
        action was not carried out, left the screen as it was, or repeated the one before; while the user is still
        speaking, only the last of these (a model that copies its last step while the words come goes on copying it
        after they end), and on ordinary steps it acts without (with recheck, a last word said without thinking is
        asked for again, see _step). With final_think "changed", the words coming whole is no reason by itself: words
        that come final as the model last acted on them while they spoke make an ordinary step."""
        if self.think != "auto":
            return self.think != "off"
        if now.partial:
            return self._repeated()
        whole = self._heard.partial and not (self.final_think == "changed" and now.ids == self._heard.ids
                                             and bare(" ".join(now.said)) == bare(" ".join(self._heard.said)))
        if note or not self._turns or now.upto != self._heard.upto or whole:
            return True
        last = self._turns[-1]
        return last.called and last.image == image or self._repeated()

    def _repeated(self) -> bool:
        """Whether the model's last two calls are the same call."""
        calls = [re.sub(r"^.*?(?=<tool_call>)", "", t.reply, flags=re.DOTALL) for t in self._turns[-2:] if t.called]
        return len(calls) == 2 and calls[0] == calls[1]

    def _layout(self, now: Words | None = None) -> list[str]:
        """The user's words with each picture: the turns' and, given what has been heard by now, the new one's."""
        return laid_out([t.words for t in self._turns] + ([now] if now is not None else []), self.spoken, self.regroup)

    def _note(self, history: tuple[Record, ...], glanced: object = None, unfinished: str = "") -> str:
        """What to tell the model with the next picture about its last action: nothing when it went through,
        unless it closed a loop (see _round_and_round) and the screen came back round with it (_came_back); after
        its word that the task was done, what a second look found against it (CheckDone)."""
        if not self._turns:
            return ""
        if unfinished and self._turns[-1].ended:
            return UNFINISHED.format(why=unfinished)
        if not self._turns[-1].called:
            return ""                        # words to the user: no action to tell of
        new = history[self._turns[-1].seen:]
        why = not_carried_out(new, "The previous action")
        if why and new and new[-1].reason == OFF_SCREEN:
            # Told only that, a model that wrote its point in pixels goes on looking for the screen's edge.
            return f"{why} {GRID}"
        if why:
            return why
        return round_and_round(self._run()) if self._came_back(glanced) else ""

    def _came_back(self, glanced: object) -> bool:
        """Whether the latest calls go round a loop (protocol.period) and the screen is back where it was one round
        ago: the same keys over and over while the screen moves on (arrow keys in a game) are no loop, and asked again
        they come back the same."""
        p = loop_of(self._run())[0]
        # Back where it was one round ago, or two: cmd+tab pressed again and again goes between two apps, the
        # screen coming back every other press.
        return bool(p) and any(len(self._turns) >= k and same_screen(self._turns[-k].glance, glanced)
                               for k in range(p, LONGEST_LOOP + 1, p))

    def _run(self) -> list[str]:
        """The model's calls since it last spoke to the user, oldest first, each as sorted JSON."""
        run: list[str] = []
        for t in reversed(self._turns):
            if t.told:
                break
            run.insert(0, json.dumps(parse_calls(t.reply)[1], sort_keys=True))
        return run

    def _template_kwargs(self, think: bool) -> dict:
        """How the chat template is to render a request: thinking or not, at what effort. In auto the effort's
        words already stand in the system message (see _system), so the template is told to add none."""
        if self.think == "auto" and self.dialect == "qwen3":
            return {"enable_thinking": think, **({"reasoning_effort": "medium"} if think else {})}
        if self._budgeted():
            # Qwen4's encoder writes the effort as the conversation's first line, "off" too, so a request rendered
            # without thinking shares no prefix with one rendered with it. Under budget every request is rendered
            # thinking at the one effort; the server ends the think block at once for a request given 0 tokens.
            return {"enable_thinking": True, **({"reasoning_effort": self.effort} if self.effort else {})}
        return {"enable_thinking": think, **({"reasoning_effort": self.effort} if self.effort and think else {})}

    def _ollama(self, think: bool) -> dict:
        """Thinking on Ollama, which renders the request itself and reads no chat_template_kwargs: its reasoning_effort,
        "none" for a request without thinking."""
        if self.server != OLLAMA:
            return {}
        return {"reasoning_effort": (self.effort or "medium") if think else "none"}

    def _opening(self, think: bool) -> str:
        """What a request writes as the reply so far: under bare, a request without thinking, the opening of a call.
        Qwen4's opening goes only to a server that continues a message (server_continues), and only on a request
        rendered without thinking: under the budget switch every request is rendered thinking, its prompt ends inside
        the think block."""
        if not self.bare or think:
            return ""
        if self.dialect == "qwen3":
            return BARE
        return BARE_QWEN4 if self.server_continues and not self._budgeted() else ""

    def _budgeted(self) -> bool:
        """Whether thinking goes on and off by a thinking budget (think_switch "budget", qwen4)."""
        return self.dialect == "qwen4" and self.think_switch == "budget"

    def _budget(self, think: bool) -> dict:
        """The request's thinking budget: 0 for one that is not to think under the budget switch, think_cap for one
        that thinks (qwen4)."""
        if self._budgeted() and not think:
            return {"thinking_token_budget": 0}
        return {"thinking_token_budget": self.think_cap} if think and self.think_cap and self.dialect == "qwen4" else {}

    def _tool(self) -> dict:
        return tool(self.delta > 0 and not self.delta_whole, own_tools(self.machine, self.spoken))

    def _tools(self) -> dict:
        """The request's tools field: Qwen4's encoder writes the tool from it (qwen3 has it in the system prompt)."""
        return {"tools": [self._tool()]} if self.dialect == "qwen4" else {}

    def _system(self) -> str:
        text = system_prompt(self._today, self.spoken, tools=self._tool() if self.dialect == "qwen3" else None,
                             batch=self.batch, terse=self.terse, delta=self.delta > 0, quiet=self.quiet or self.bare,
                             whole=self.delta > 0 and self.delta_whole > 0, machine=self.machine,
                             alongside=self.alongside, runs_on=self.runs_on)
        lead = (REASONING_INSTRUCTIONS.get(self.effort or "xhigh", "")
                if self.think == "auto" and self.dialect == "qwen3" else "")
        return f"{lead}\n\n{text}" if lead else text

    def _fold(self, new: int = 1) -> int:
        """How many of the first pictures are collapsed once a picture of `new` images joins the conversation: more
        than image_max pictures, or more than image_limit images (a delta frame's parts count one each), collapse
        `fold` at a time."""
        return folded([self._images(t.parts) for t in self._turns] + [new], self._folded, self.image_max, self.fold,
                      self.image_limit)

    def _hush(self, n: int) -> None:
        """The last n turns go round a loop: from now on they go back as their calls alone. Their words and thinking
        are the same each time, and the model copies them once more word for word whatever the next picture says, even
        sampled; with the calls alone there is nothing to copy. The prefix changes from the first
        of them, once a loop."""
        for t in self._turns[len(self._turns) - n:] if n else ():
            t.hushed = True

    def _trim(self, over: bool = False) -> None:
        """Leave the oldest turns out once the conversation nears the server's window: the last request filled
        more than ROOM of it, or (over) the server refused one as too long. The older half of the turns whose pictures
        have collapsed go (each is a line of words and its calls by then), or the older half of all when none have;
        the first message then says how many steps are left out. It happens once in a long while, and the new prefix
        holds until the next time."""
        sizes = [c.prompt_tokens for c in self.calls[self._trimmed:] if c.prompt_tokens]
        if not (over or (sizes and sizes[-1] > ROOM * self.context)):
            return
        left = len(self._turns) - self._dropped
        collapsed = self._folded - self._dropped
        self._dropped += max(1, (collapsed if collapsed > 0 else left) // 2) if left else 0
        self._folded = max(self._folded, self._dropped)
        self._trimmed = len(self.calls)

    def _parts(self, pixels) -> tuple[tuple | None, object]:
        """How the new picture goes out (delta): None for whole, or its changed parts as (place, data URL) pairs;
        and the screen as the model will have been shown it. Whole when there is no picture before it, when the
        last whole picture is about to collapse, or when the parts would cover too much of the screen."""
        if pixels is None:
            return None, None
        if self._canvas is None:
            return None, pixels
        found = changed_parts(self._canvas, pixels, self.delta)
        if found is None or self._base <= self._fold(self._images(found)):
            return None, pixels
        h, w = pixels.shape[:2]
        canvas = self._canvas.copy()
        for p in found:
            l, t, r, b = p.box
            canvas[t:b, l:r] = pixels[t:b, l:r]
        return part_views(found, w, h), canvas

    def _images(self, parts) -> int:
        """How many images a picture goes as: one whole, or its parts (and the whole screen after them, smaller)."""
        if parts is None:
            return 1
        return len(parts) + (1 if parts and self.delta_whole > 0 else 0)

    def _shown(self, img: str, parts: tuple | None, first: int = 1) -> list[dict]:
        """A picture as message parts: whole, or the changed parts each after its number and its place on the
        screen. Parts are numbered across the conversation, this picture's from `first`, so a call can name a part
        shown earlier."""
        if parts is None:
            return [self._picture(img)]
        if not parts:
            return [{"type": "text", "text": CHANGED + " none."}]
        out: list[dict] = [{"type": "text", "text": CHANGED}]
        for k, (place, url, _) in enumerate(parts, first):
            out += [{"type": "text", "text": f"\nPart {k} at {place}:"}, self._picture(url)]
        if self.delta_whole > 0:
            out += [{"type": "text", "text": "\n" + WHOLE}, self._picture(shrunk(img, self.delta_whole))]
        return out

    def _messages(self, image: str, words: list[str], note: str = "", parts: tuple | None = None) -> list[dict]:
        """The whole conversation: what was sent before, word for word, then the new picture (with the outcome of
        the last action, and the user's words when they changed). `words`: the user's words with each picture, the
        new one's last (see _layout); the first picture's are the instruction. `parts`: the new picture's changed
        parts, when it goes as those (see _parts)."""
        self._folded = self._fold(self._images(parts))
        msgs: list[dict] = [{"role": "system", "content": [{"type": "text", "text": self._system()}]}]
        images = [t.image for t in self._turns] + [image]
        shown = [t.parts for t in self._turns] + [parts]
        firsts = list(itertools.accumulate((len(p) if p else 0 for p in shown), initial=1))
        for i in range(self._dropped, len(images)):
            step = i + 1
            picture = ([{"type": "text", "text": COLLAPSED}] if step <= self._folded
                       else self._shown(images[i], shown[i], firsts[i]))
            if i == self._dropped:
                said = "\n".join(w for w in words[1:i + 1] if w)      # with the steps left out too: none of it is lost
                told = note if i == len(self._turns) else ""      # every turn before it dropped: the note goes here
                msgs.append({"role": "user", "content": picture
                             + [{"type": "text", "text": opening(words[0], self.spoken, i)}]
                             + [{"type": "text", "text": "\n" + s} for s in (said, told) if s]})
            elif not self._turns[i - 1].called:
                # The reply before was words to the user: the user speaks next, with a new picture, and what a second
                # look found against those words when it sent the task back (UNFINISHED).
                told = self._turns[i - 1].note if i < len(self._turns) else note
                msgs.append({"role": "user", "content": picture
                             + [{"type": "text", "text": "\n" + s} for s in (told, words[i]) if s]})
            else:
                told = self._turns[i - 1].note if i < len(self._turns) else note
                msgs += self._result(i - 1, picture, told, words[i])
            if i < len(self._turns):
                msgs.append(self._reply(i))
        return msgs

    def _result(self, i: int, picture: list[dict], told: str, words: str) -> list[dict]:
        """What came of turn i's calls: the new picture, what became of the action when it did not go through, and
        the user's words when they changed."""
        if self.dialect == "qwen3":
            return [{"role": "user", "content": [{"type": "text", "text": "<tool_response>\n"}] + picture
                     + ([{"type": "text", "text": "\n" + told}] if told else [])
                     + [{"type": "text", "text": "\n</tool_response>"}]
                     + ([{"type": "text", "text": "\n" + words}] if words else [])}]
        # One tool message per call; the calls ran as one action, so the picture after them comes with the last.
        ids = [f"call_{i}_{k}" for k in range(max(1, len(parse_calls(self._turns[i].reply)[1])))]
        return ([{"role": "tool", "tool_call_id": c, "content": ""} for c in ids[:-1]]
                + [{"role": "tool", "tool_call_id": ids[-1],
                    "content": picture + ([{"type": "text", "text": "\n" + told}] if told else [])}]
                + ([{"role": "user", "content": [{"type": "text", "text": words}]}] if words else []))

    def _reply(self, i: int) -> dict:
        """Turn i's reply as it goes back: in qwen3 the text with its call in Qwen's XML form; in qwen4 the words
        before the call, and the calls as structured tool calls."""
        t = self._turns[i]
        # A turn whose picture has collapsed goes back without its thinking, which is most of a reply; it goes at the
        # fold, so the cached prefix breaks no more often.
        reasoning = "" if i + 1 <= self._folded or t.hushed else t.reasoning
        if self.dialect == "qwen3":
            text = t.reply[t.reply.find("<tool_call>"):] if t.hushed and "<tool_call>" in t.reply else t.reply
            return {"role": "assistant", "content": [{"type": "text", "text": text}],
                    **({"reasoning": reasoning} if reasoning else {})}
        calls = parse_calls(t.reply)[1]
        # Under bare a reply with calls goes back as its calls alone. Qwen4 writes words before a call much as its
        # own earlier replies in the conversation have them, whatever the system prompt asks: with them kept a reply
        # is half as long again.
        words = "" if (self.bare or t.hushed) and calls else re.sub(r"<tool_call>.*?(?:</tool_call>|$)", "", t.reply,
                                                      flags=re.DOTALL).strip()
        # The thinking goes under both names: vLLM's Qwen4 build reads "reasoning" and drops "reasoning_content",
        # llama-server reads "reasoning_content" alone.
        return {"role": "assistant", "content": words, "reasoning": reasoning, "reasoning_content": reasoning,
                **({"tool_calls": [{"id": f"call_{i}_{k}", "type": "function",
                                    "function": {"name": "computer_use", "arguments": json.dumps(c, ensure_ascii=False)}}
                                   for k, c in enumerate(calls)]} if calls else {})}

    def _picture(self, img: str) -> dict:
        """A picture (a data URL) as a message part. The server keeps the pictures it has processed by uuid: one it
        has had goes out as its uuid alone, the new one whole with its uuid."""
        if self.resend:
            return {"type": "image_url", "image_url": {"url": img}}
        uid = self._uids.get(img)
        if uid is None:
            uid = self._uids[img] = "osd-" + hashlib.sha256(img.encode()).hexdigest()[:40]
        if uid in self._held:
            return {"type": "image_url", "image_url": None, "uuid": uid}
        return {"type": "image_url", "image_url": {"url": img}, "uuid": uid}

    def _whole(self, messages: list[dict]) -> list[dict]:
        """The same conversation with every picture whole, for a server that no longer holds one of them."""
        pictures = {uid: img for img, uid in self._uids.items()}

        def part(p: dict) -> dict:
            if p.get("type") == "image_url" and p.get("image_url") is None and p.get("uuid") in pictures:
                return {**p, "image_url": {"url": pictures[p["uuid"]]}}
            return p
        return [{**m, "content": [part(p) for p in m["content"]]} if isinstance(m.get("content"), list) else m
                for m in messages]

    def _had(self, messages: list[dict]) -> None:
        """The server answered a request: it now holds every picture that went out whole."""
        self._held |= {p["uuid"] for m in messages if isinstance(m.get("content"), list) for p in m["content"]
                       if p.get("type") == "image_url" and p.get("uuid") and p.get("image_url")}

    @contextlib.contextmanager
    def _streaming(self, request: str, r):
        """The reply's lines, registered so cancel can shut its connection; none once the request is cancelled."""
        with self._lock:
            if request:
                self._open[request] = r
            gone = request in self._cancelled
        try:
            yield iter(()) if gone else r
        finally:
            with self._lock:
                if self._open.get(request) is r:
                    del self._open[request]

    def _tell(self, request: str, content: str, calls: dict[int, dict]) -> None:
        """Tells `writing` how far a reply has come: the text its calls type, in the form its server gives them, else
        its words. One that is still thinking has come nowhere, and is on its way all the same."""
        if self.writing is None or not request:
            return
        typed = to_type(" ".join(c["arguments"] for c in calls.values())) or "\n".join(TEXT_SO_FAR.findall(content))
        self.writing(request, typed or content.split("<tool_call>", 1)[0].strip(), bool(typed))

    def _salted(self) -> dict:
        """The cache salt, once there is one (see GARBLED)."""
        return {"cache_salt": self._salt} if self._salt else {}

    def _post(self, messages: list[dict], request: str = "", think: bool = True,
              again: bool = True, temperature: float = 0.0) -> tuple[str, str, dict, str]:
        """Streamed, because vLLM drops a parsed tool call from a non-streamed reply when the request names no
        tools; streamed, the call arrives in delta.tool_calls. A server that does not parse leaves it in the text.
        A reply that begins GARBLED is dropped there and asked once more under a fresh cache salt.
        Under bare, a request without thinking carries the opening of a call (_opening) as the start of the reply,
        and the reply comes back with it."""
        opening = self._opening(think)
        body = {"model": self.model,
                "messages": messages + ([{"role": "assistant", "content": opening}] if opening else []),
                **({"continue_final_message": True, "add_generation_prompt": False} if opening else {}),
                "max_tokens": self.max_tokens,
                "temperature": temperature, "top_p": 0.9, "stream": True, "stream_options": {"include_usage": True},
                "chat_template_kwargs": self._template_kwargs(think), **self._salted(), **self._tools(),
                **self._budget(think), **self._ollama(think)}
        req = self._request(body)
        content, reasoning, usage, finish, garbled = "", "", {}, "", False
        calls: dict[int, dict] = {}
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as r, self._streaming(request, r) as stream:
                for raw in stream:
                    if request in self._cancelled:
                        break                       # closing the stream makes the server drop the request
                    line = raw.decode("utf-8", "replace").strip()
                    if not line.startswith("data: ") or line == "data: [DONE]":
                        continue
                    chunk = json.loads(line[6:])
                    usage = chunk.get("usage") or usage
                    for ch in chunk.get("choices") or []:
                        finish = ch.get("finish_reason") or finish
                        delta = ch.get("delta") or {}
                        if request not in self._first and (delta.get("content") or delta.get("reasoning_content")
                                                           or delta.get("reasoning") or delta.get("tool_calls")):
                            self._first[request] = time.monotonic()
                        content += delta.get("content") or ""
                        reasoning += delta.get("reasoning_content") or delta.get("reasoning") or ""
                        for tc in delta.get("tool_calls") or []:
                            slot = calls.setdefault(tc.get("index", 0), {"name": "", "arguments": ""})
                            f = tc.get("function") or {}
                            slot["name"] += f.get("name") or ""
                            slot["arguments"] += f.get("arguments") or ""
                    self._tell(request, content, calls)
                    if (reasoning or content)[:64].lstrip().startswith(GARBLED):
                        garbled = True
                        break
        except urllib.error.HTTPError as e:
            said = e.read()[:300]
            if e.code == 400 and b"Cache miss" in said and not self.resend:
                self._held.clear()
                return self._post(self._whole(messages), request, think, again, temperature)
            raise RuntimeError(f"model endpoint answered {e.code}: {said!r}") from e
        except (OSError, http.client.HTTPException, ValueError):
            if request not in self._cancelled:      # a stream cut by cancel ends here; anything else is trouble
                raise
        if not finish and not garbled and request not in self._cancelled:
            raise ConnectionError("the reply was cut off before it ended")    # half a call is never a call
        if request not in self._cancelled:          # a cancelled request may have stopped before its pictures
            self._had(messages)
        if garbled and again:
            with self._lock:
                self._salt = "osd-" + os.urandom(8).hex()
                self.resalted.append(request)
            return self._post(messages, request, think, again=False, temperature=temperature)
        reply = in_own_form((opening + content).strip())
        # Put a lifted call back in Qwen's own form, so the history shows the model what it wrote.
        for k in sorted(calls):
            try:
                args = json.loads(calls[k]["arguments"] or "{}")
            except json.JSONDecodeError:
                args = {}
            reply = (reply + "\n" if reply else "") + tool_call_text(calls[k]["name"], args)
        return reply, reasoning.strip(), usage, finish


# A reply with something wrong with it (VLMPlanner._amiss) is asked for once more, the conversation the same, so the
# server reuses its prefix: with or without thinking as here, or else sampled, for greedy decoding would give it again.
THINK_AGAIN = {"overthought": False, "rethought": True}
SAMPLED = 0.8            # the temperature
REPLY_THINKING = 512     # tokens the second look at an ending in words may think (see VLMPlanner.check_done)
ROOM = 0.75              # share of the server's window a request may fill before the oldest turns go (VLMPlanner._trim)


def window_of(refusal: str) -> int:
    """The window a server names when it refuses a request as too long (vLLM: "maximum context length (131072)",
    llama-server: "the available context size (131072 tokens)"); 0 for any other refusal."""
    m = re.search(r"(?:maximum context length|context size)\D{0,4}(\d+)", refusal)
    return int(m.group(1)) if m else 0


def _warm_cut(messages: list[dict], picture: bool) -> list[dict]:
    """The conversation a warm-up computes (see warm): through the newest picture, cut just after it, or with no
    whole picture up to the last reply."""
    if picture:
        last = max(i for i, m in enumerate(messages) if _pictured(m))
        return messages[:last] + [_through_picture(messages[last])]
    return messages[:max(i for i, m in enumerate(messages) if m["role"] == "assistant") + 1]


def _pictured(message: dict) -> bool:
    """Whether a message carries a picture."""
    return isinstance(message.get("content"), list) and any(c.get("type") == "image_url" for c in message["content"])


def _through_picture(message: dict) -> dict:
    """A message cut just after its last picture: a prefill of it ends where the words after the picture begin."""
    content = message["content"]
    last = max(i for i, c in enumerate(content) if c.get("type") == "image_url")
    return {**message, "content": content[:last + 1]}


def part_views(found: list, width: int, height: int) -> tuple:
    """Changed parts (frames.Part) as the planner keeps them: (place on the screen as the model reads it, data URL,
    box as fractions of the screen for on_screen)."""
    return tuple((_place(p.box, width, height), p.url,
                  (p.box[0] / width, p.box[1] / height, p.box[2] / width, p.box[3] / height)) for p in found)


def _place(box: tuple[int, int, int, int], width: int, height: int) -> str:
    """A part's box in pixels as its place on the screen in the scaffold's 1000x1000 coordinates."""
    l, t, r, b = box
    return (f"({round(l * 1000 / width)}, {round(t * 1000 / height)})-"
            f"({round(r * 1000 / width)}, {round(b * 1000 / height)})")


def _shut(stream) -> None:
    """Shut a reply's connection from another thread: its reader wakes at once with the stream ended, and the
    server sees the connection go."""
    try:
        sock = socket.socket(fileno=os.dup(stream.fileno()))
    except (OSError, ValueError):
        return                                      # already closed
    try:
        sock.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass
    finally:
        sock.close()
