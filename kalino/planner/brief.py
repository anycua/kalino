"""What a planner is (ModelPlanner), and what every planner tells its model besides the screen: the user's words as
heard so far and whether they are still coming, the date on the machine being driven, what became of the last actions;
the record of each request a planner makes, for the trace; and what they do alike with a reply: numbers, waits and
points read from calls, and the calls of one reply as one action."""
from __future__ import annotations

import base64
import re
from dataclasses import dataclass, field, replace
from datetime import datetime
from typing import Callable

from ..base import lang
from ..base.frames import data_url, enlarged, picture_size, shrunk
from ..base.lexicon import button_said, step_words
from ..base.protocol import (RAN_IN_PART, CheckDone, CheckYes, Decision, Observation, Plan, Record, Step, TypedWords,
                             period as loop_of, step_parts)
from ..models.chatgpt import APP_NAME
from ..models.reply import CUT_SHORT
from ..models.spend import Uncounted

# An open microphone hears more than what is said to Kalino. Told each utterance as an instruction, and only that some
# may not be for it, a model answers or acts on nearly all of them: the rule says what to do with talk, and each
# utterance comes as heard (OVERHEARD). Told only of things to do and questions, a model took words to itself for talk
# with others: a "hello", and a question about what it was, got stay_quiet.
SPEECH_TEXT = (
    "# Speech\n\n"
    "The microphone is always on, and what it hears is transcribed: my words to you, and also my talk with other people, "
    "on the phone or in the room. Tell them apart by what they ask for:\n"
    "- Something to be done on this computer, however briefly said, or a question about it or for a fact, is for you: it "
    "is what I want now, and where it differs from what I asked before, it is what counts.\n"
    "- Words to you yourself, such as a greeting, your name or a question about you, are for you too: answer them in one "
    "short sentence.\n"
    "- Anything else is not for you, even when you could answer it: call `stay_quiet`, with no words. Never chat."
)
OVERHEARD = "Heard, maybe not for you: "
# CoreConfig.early "probe" or "model": the words still being spoken are planned from, and (model) the step chosen from
# them runs at once. A model not told so takes half a sentence for the whole request.
ALONGSIDE_TEXT = (
    "While I am still speaking, the instruction shows the words heard so far, marked as such; the rest arrives with a "
    "later screenshot and may add to or change the request. Each action you choose is carried out at once, even while I "
    "am still speaking. Work alongside my speech: start a step as soon as the words heard so far make it clear, before I "
    "finish the sentence, and use `wait` only when the next step depends on words not yet heard. While I am still "
    "speaking, `wait` waits for more of my words."
)
STILL_SPEAKING = "(The user is still speaking; this is what has been heard so far.)"
DONE_SPEAKING = "(The user has finished speaking.)"
END_MARKS = lang.marks("sentence end")    # a recognizer's sentence ends, dropped from words still coming (Words.get)
LONGEST_WAIT = 10.0          # seconds one wait may take
# The screen goes on changing while the assistant works: asked to do something once a reply has come, a model not told
# so does it at once, or ends the task before the reply is there.
WATCH_TEXT = ("The screen changes on its own: when my request depends on something that has not happened yet, use "
              "`wait` and look again until it happens, then act on it; end only when nothing I asked for is still to "
              "come.")
# Several calls of one reply run as one action (as_action); a model not told so makes one call a reply and waits a
# round for each: it types, and presses enter in its next reply.
BATCH_TEXT = ("Calls in one reply run one after another, and the next screenshot shows the screen after the last of "
              "them: put several in one reply when the later ones do not need to see what the earlier ones bring up.")
NOT_EXECUTED = "Not executed: an earlier computer action in this turn failed."
# A closer look (zoom) is answered before the reply's actions run: the actions beside it wait for what it shows. A
# model that has none, and cannot read something small, enlarges the page itself, which the user then has to undo.
# ZOOMS bounds the closer looks one request may take.
ZOOMS = 3
LOOK_FIRST = "Not executed: this reply also looked closer; call it again once you have seen that."
NOTHING_THERE = "Nothing to show: that area lies outside the screenshot or is too small."
# What a closer look shows, told in numbers: given only "enlarged", a model misjudges where in the screenshot a point
# of the enlarged picture lies, and clicks beside what it had placed right before the look.
LOOKED = ("This is the area from ({x0}, {y0}) to ({x1}, {y1}) of the screenshot, enlarged {m} times: a point (u, v) "
          "in it is ({x0} + u/{m}, {y0} + v/{m}) in the screenshot. Points you give stay those of the screenshot.")
# What the model hears of a step this release leaves to the user (judge.safety refused it). Told only that the step
# did not run, a model goes on trying it while the user asks for other things.
REFUSED = ("That step waits for the user's yes ({reason}): this assistant sends, deletes, pays or buys only when the "
           "user says yes to that step, and has asked the user. Take it again only if the user says yes; otherwise go "
           "on with what the user asks next.")


# Before a model's word that the task is done goes to the user, a request of its own, with nothing of the conversation,
# reads the user's words and the screen as it is: at the end of its work a model sees what it meant to make, and asked
# afresh about the same screenshot the same model says what is there.
CHECK_QUESTION = (
    "The user asked for this on the computer:\n{words}\n\n"
    "The assistant says it is done. The screenshot shows the screen now. Does anything on the screen plainly go "
    "against what the user asked for, such as the wrong thing made or a visible part of it missing? A setting, file "
    "or result the screen does not show is no reason: count it as fine.\n"
    "Answer yes or no on the first line. After yes, say on the second line, in a few words and in the language the "
    "user spoke, what goes against it.")
# Asked "is it done?", a model calls most of what it did right not done (19 of 24 OSWorld tasks: a setting changed and
# its dialog closed, the screen shows nothing of it); asked as above, without thinking, none of them, and still finds
# the drawing that is not what was asked for.
# What the model hears with the next screenshot when the check found its task not done.
UNFINISHED = "A second look at this screen, against the user's words, finds it not done as asked: {why}"


# The user's words after a step was put to them (engine.machine._left_to_user) are read by a request of their own: a
# "no, don't delete it" stops the step whatever the acting model does next, which may well take it again.
# Asked with the words the user saw: told only what the step means, a model reads a plain yes to it as a no.
YES_QUESTION = (
    "An assistant operating a computer for the user was about to take this step: {step}\n"
    "It stopped and asked the user:\n{asked}\nThe user answered:\n{answer}\n\n"
    "Does the answer say yes to that step? Answer yes or no on the first line.")


# Words heard with nothing going on are read by a request of their own for whether they were said to Kalino at all
# (protocol.CheckTalk). The model that acts is there to help, and answers much of the talk it hears whatever it is told;
# asked only this, the same model tells the two apart (Qwen4-35B: 49 of 50 lines new to it, and no request missed).
TALK_QUESTION = (
    "A user works at a computer with a voice assistant that carries out what they say on it and answers their questions, "
    "about what is on the screen too. The microphone is always on. It heard: “{words}”\n"
    "Who was this said to? 1: the assistant. 2: another person, or nobody. Answer 1 or 2.")


def is_talk(answer: str) -> bool:
    """Whether the answer to TALK_QUESTION is that the words were not for the assistant."""
    said = re.search(r"[12]", answer or "")
    return said is not None and said.group() == "2"


TRIM = " *#-" + lang.marks("colon", "comma", "sentence end")   # around the check's yes or no, and what follows


# Asked of every ending, with thinking where the server bounds it: told to act once something happens, a model may say
# that it has not happened yet and end, or call an order done before it is filled. Thinking, it finds what is left in
# those and sends back few tasks done right (1 of 24 on OSWorld); without thinking it lets them through.
REPLY_QUESTION = (
    "The user asked for this on the computer:\n{words}\n\n"
    "The assistant has stopped and said to the user:\n{reply}\n\n"
    "The screenshot shows the screen now. Is anything the user asked for still left for the assistant to do, or still "
    "to watch for on the screen before acting on it? A question the assistant put to the user that the user's words do "
    "not already answer, or a step only the user can take, is no reason.\n"
    "Answer yes or no on the first line. After yes, say on the second line, in a few words and in the language the "
    "user spoke, what is still to do or watch for.")


def check_question(transcript: tuple[str, ...] | list[str], reply: str = "") -> str:
    words = "\n".join(w for w in transcript if w.strip())
    return REPLY_QUESTION.format(words=words, reply=reply) if reply else CHECK_QUESTION.format(words=words)


def done_question(c, reply: bool = False) -> str:
    """The question on the model's last word (protocol.CheckDone): with its words when it ended in words, or when
    `reply` (what is left, asked of a done too); else only what goes against a done (CHECK_QUESTION)."""
    return check_question(c.transcript, c.reply or "(nothing)") if reply or c.in_words else check_question(c.transcript)


def picture(observation: Observation, width: int) -> str:
    """The screenshot as a data URL, shrunk to `width` when it is wider (0: as it is)."""
    url = data_url(observation)
    return shrunk(url, width) if width and url_size(url)[0] > width else url


def _yes(text: str) -> tuple[bool, list[str]]:
    """Whether a second look's answer is yes (its first line begins with the word), and its lines."""
    lines = [ln.strip(TRIM) for ln in (text or "").strip().splitlines() if ln.strip(TRIM)]
    return bool(lines) and re.match(r"yes\b", lines[0], re.IGNORECASE) is not None, lines


def check_answer(text: str) -> tuple[bool, str]:
    """(done, what goes against it) from the check's answer: only a yes holds the task back, so an answer that says
    neither never does."""
    yes, lines = _yes(text)
    return (False, (lines[0][3:].strip(TRIM) or " ".join(lines[1:2])).strip()) if yes else (True, "")


def yes_question(c) -> str:
    """The question on the user's answer (protocol.CheckYes)."""
    return YES_QUESTION.format(step=c.step or c.act, asked=c.asked, answer=c.answer)


def yes_answer(text: str, stop: str = "") -> bool:
    """Whether the answer to YES_QUESTION is yes: a first line that is the word alone, in a reply not cut short. A
    step runs on it, so anything else is a no ("yes, but only if ...")."""
    yes, lines = _yes(text)
    return yes and stop not in CUT_SHORT and re.fullmatch(r"yes\W*", lines[0], re.IGNORECASE) is not None


def reply_text(content) -> str:
    """The first text in a hosted model's reply (Claude's blocks, the Responses API's items, a chat message)."""
    if isinstance(content, str):
        return content
    if isinstance(content, dict):
        if isinstance(content.get("text"), str) and content["text"].strip():
            return content["text"]
        for key in ("content", "message"):
            found = reply_text(content.get(key))
            if found:
                return found
        return ""
    for part in content or []:
        found = reply_text(part)
        if found:
            return found
    return ""


def not_carried_out(new: tuple[Record, ...] | list[Record], action: str = "The action") -> str:
    """What the model hears about its last action when it did not run ("" when it ran): why, when there is a why."""
    if new and new[-1].status == "done":
        return ""
    if not new:
        return f"{action} was not carried out."
    if new[-1].status == "refused":
        return f"{action} was not carried out. " + REFUSED.format(reason=new[-1].reason)
    if new[-1].reason.startswith(RAN_IN_PART[:RAN_IN_PART.index("{")]):
        return f"{action} ran in part: {new[-1].reason}."
    return f"{action} was not carried out ({new[-1].status}: {new[-1].reason})."


# The clicks a model calls by name (Qwen's computer_use, Claude's computer tool): the button and how many times.
CLICKS = {"left_click": ("left", 1), "right_click": ("right", 1), "middle_click": ("middle", 1),
          "double_click": ("left", 2), "triple_click": ("left", 3)}
COLLAPSED = "This screenshot has been collapsed."   # an earlier screenshot, as a conversation goes on without it
def folded(images: list[int], already: int, keep: int, fold: int, limit: int = 0) -> int:
    """How many of the first screenshots go as COLLAPSED once the newest joins, each screenshot `images` images (the
    newest last): while more than `keep` show, or more than `limit` images do (when a limit is set), `fold` more
    collapse at once, so the cached prefix holds between folds; never fewer than `already`, and the newest shows."""
    n = already
    while n < len(images) - 1 and (len(images) - n > keep or (limit and sum(images[n:]) > limit)):
        n += fold
    return min(n, len(images) - 1)

@dataclass
class Call:
    """One request to the model, for the trace."""
    request: str
    seconds: float
    prompt_tokens: int
    completion_tokens: int
    cached_tokens: int
    reply: str
    finish: str = ""           # why the reply stopped: "stop", or "length" when it ran out of tokens
    think: bool = True         # whether it was asked to think
    first: float = 0.0         # seconds until the first word of the reply came (the server's prefill and queue)
    parts: int = -1            # delta: how many changed parts its newest picture went as; -1 when it went whole
    written: int = 0           # prompt tokens written to the prompt cache (a priced API bills them apart)
    cost: float = 0.0          # US dollars, for a priced API
    model: str = ""            # the model that answered, as the API names it (a name such as deepseek-flash
                               # stands for the newest of a line; this says which)


@dataclass(kw_only=True)
class ModelPlanner:
    """A planner on a model, as the runtime and the command line use one: every method they call and every field they
    read, with what a planner that has no more to say to it does. Several requests may be out at once; the core acts
    on one of them (accept) and gives the others up (cancel)."""
    calls: list[Call] = field(default_factory=list)       # every request to the model, for the trace
    warmups: list = field(default_factory=list)           # (seconds, prompt_tokens, cached_tokens) of each warm-up
    resalted: list = field(default_factory=list)          # requests whose reply came back garbled and were asked again
    capped: bool = False       # the session stopped for good: the approved sum is spent, or the account turned down
    # Told what a reply has written as it comes: the request, the text its calls type so far (or, with none, its
    # words), and whether that is text to type.
    writing: Callable[[str, str, bool], None] | None = None

    @property
    def address(self) -> str:
        """The URL its model is asked at; "" for its maker's own, or with no model."""
        return ""

    def __call__(self, req: Plan) -> Decision:
        raise NotImplementedError

    def connect(self) -> None:
        """The user has begun to speak, so a request is about to come: the way to the model is opened meanwhile, in
        the background. Nothing where opening it takes no time."""

    def accept(self, request: str) -> None:
        """The core acted on this reply: it joins the conversation."""

    def cancel(self, request: str) -> None:
        """The core no longer wants this reply: it stays out of the conversation."""

    def check_yes(self, c: CheckYes) -> bool:
        """Whether the user's words say yes to the step put to them. One that cannot tell raises, and that is a no."""
        raise NotImplementedError("this model cannot read the answer")

    def prefill(self, req: Plan) -> bool:
        """Read the prompt `req` would send into the model's cache, nothing asked of it (live: kalino live --early
        prefill). False for a planner that cannot: its plans read all of their prompt."""
        return False

    def heard_talk(self, words: str) -> bool:
        """Whether words heard with nothing going on were said to somebody else. One that does not tell takes them all
        as said to Kalino."""
        return False

    def check_done(self, c: CheckDone) -> tuple[bool, str]:
        """A second look at the model's last word on a task: (done, what is left). One that cannot take it raises, and
        the word stands."""
        raise NotImplementedError("this model cannot take a second look")

    def spend(self) -> dict:
        """What the session spent on a paid API (spend_of); nothing where none is paid."""
        return {}


def spend_of(model: str, calls: list[Call], ledger, capped: bool) -> dict:
    """A paid session's spending, for the run's result: what its calls cost, what the ledger holds from every run
    (None when it cannot be read), the cap, and whether the session stopped at it."""
    try:
        spent = round(ledger.spent(), 6)
    except Uncounted:
        spent = None
    return {"model": model, "cost": round(sum(c.cost for c in calls), 6), "spent": spent, "cap": ledger.cap,
            "capped": capped}


@dataclass(frozen=True)
class Words:
    """The user's words as one request has them: its utterances, numbered across the session from `first`, each as
    the recognizer last wrote it; the last still being spoken when `partial`."""
    first: int = 0
    said: tuple[str, ...] = ()
    partial: bool = False

    @classmethod
    def of(cls, req: Plan) -> Words:
        return cls(req.first, tuple(type(w)(w.strip()) for w in req.transcript), req.partial)

    @property
    def upto(self) -> int:
        """The number the next utterance will have."""
        return self.first + len(self.said)

    @property
    def ids(self) -> range:
        return range(self.first, self.upto)

    def get(self, n: int) -> tuple[str, bool] | None:
        """Utterance n: its words, and whether they are still coming; None when the request has no such one. A
        recognizer punctuates the words it has so far; while they are still coming, a full stop at their end says
        nothing, so it goes."""
        k = n - self.first
        if not 0 <= k < len(self.said):
            return None
        coming = self.partial and k == len(self.said) - 1
        return (self.said[k].rstrip(END_MARKS) if coming else self.said[k]), coming


def laid_out(heard: list[Words], spoken: bool = False, regroup: str = "") -> list[str]:
    """The user's words with each picture of a conversation, from what had been heard by each: every utterance once, with
    the picture that first heard it, as a chat reads (utterances that went again whole with each new one would read as
    one instruction that keeps growing). Each is an instruction, the first the conversation begins with; with the
    microphone on (`spoken`) one that was not typed comes as OVERHEARD.
    One still being spoken is marked so (STILL_SPEAKING), and more of it comes with each picture that heard more, as the
    instruction it is, until it is marked finished (DONE_SPEAKING). regroup "end": once finished, it reads whole with
    the picture that first heard it, the pieces it came in gone, as a typed one does; "beat": so does one still coming."""
    latest = {n: h.get(n) for h in heard for n in h.ids}
    came = {n for h in heard for n in h.ids if h.get(n)[1]}              # shown as still coming somewhere
    whole = {n for n in came if regroup == "beat" or (regroup and not latest[n][1])}
    out, told = [], None
    for i, h in enumerate(heard):
        lines = []
        for n, w in enumerate(h.said, h.first):
            new = told is None or n >= told
            said, coming = latest[n] if n in whole else h.get(n)
            was = heard[i - 1].get(n) if i else None
            if new:
                head = (OVERHEARD if spoken and not isinstance(w, TypedWords) else
                        "New instruction: " if lines or told is not None else "Instruction: ")
                lines.append(head + said + (f"\n{STILL_SPEAKING}" if coming else ""))
            elif n in came and n not in whole and (said, coming) != was:      # more of one still coming, or its end
                head = OVERHEARD if spoken else "Instruction: "
                lines.append(head + said + ("\n" + (STILL_SPEAKING if coming else DONE_SPEAKING)
                                            if coming or was and was[1] else ""))
        out.append("\n".join(lines))
        told = max(told or 0, h.upto)
    return out


def only_waits(req: Plan, d: Decision) -> bool:
    """Whether a reply given while the user speaks changes nothing on the screen: the next request asks again with the
    words heard by then in place of these, so it joins no conversation."""
    return req.partial and (d.kind != "act" or d.step is None or d.step.kind == "wait")


def round_and_round(calls: list[str]) -> str:
    """What to say when the latest actions go round (protocol.period). The conversation shows the same, but
    in a long one it is easy to miss, and a model that copies its own last steps can go round until the time runs
    out. Empty when they do not."""
    p, n = loop_of(calls)
    if not p:
        return ""
    return (f"The last {n} actions were all the same action." if p == 1 else
            f"The last {n * p} actions were the same {p} actions, {n} times in a row.")


COMPUTERS = {"macOS": "this Mac (macOS)", "Windows": "this PC (Windows)", "Linux": "this Linux computer"}


@dataclass(frozen=True)
class Machine:
    """The computer a planner drives, as its agent says in /health: its platform ("" where none says) and whether the
    agent opens apps by name."""
    platform: str = ""
    apps: bool = False

    @property
    def called(self) -> str:
        """What the system prompt calls it: its keys are the platform's, and a model told only "this computer" presses
        another's."""
        return COMPUTERS.get(self.platform, "this computer")


def identity(runs_on: str) -> str:
    """Who a system prompt tells the model it is: Kalino, based on the model it runs on where the planner knows that (its
    runs_on, such as "deepseek-flash from DeepSeek"), as Codex and Claude Code say who they are. Asked what it was, a
    model told nothing of it said only what it does."""
    return f"{APP_NAME}, based on {runs_on}" if runs_on else APP_NAME


@dataclass(frozen=True)
class Tool:
    """A call of our own, given to the models beside those of the screen: its arguments as JSON schemas, all of them
    needed."""
    name: str
    text: str
    args: dict


# Through the search box an app takes three steps and as many replies, open already or not.
OPEN_APP = Tool("open_app", "Open an app, or bring it to the front when it is open already. Use it whenever an app is to "
                            "be opened or switched to.",
                {"name": {"type": "string", "description": "the app's name"}})
# With the microphone always on, some of what is heard is not for the assistant; with no such call, a model has to act
# on it or answer it.
STAY_QUIET = Tool("stay_quiet", "Do nothing and say nothing, when what was said is not for you.", {})


def own_tools(machine: Machine, spoken: bool) -> list[Tool]:
    return [OPEN_APP] * machine.apps + [STAY_QUIET] * spoken


def open_app(args: dict) -> list[Step]:
    name = str(args.get("name") or "").strip()
    return [Step("activate_app", args={"app": name})] if name else []


def draw(points: list[dict]) -> list[Step]:
    """The left button pressed at the first of these points, moved through the others and let go at the last."""
    if len(points) < 2:
        return []
    return [Step("move", args=points[0]), Step("mouse_down", args=points[0]),
            *(Step("move", args=p) for p in points[1:]), Step("mouse_up", args=points[-1])]


def stays_quiet(names: list[str]) -> bool:
    """Whether a reply's calls (their names) leave the user's words alone: nothing done, nothing said."""
    return bool(names) and all(n == STAY_QUIET.name for n in names)


def closer(observation: Observation, corners, sent: tuple[int, int], side: int) -> tuple[str, str]:
    """A closer look (zoom): the area between `corners` (x0, y0, x1, y1) of the screenshot as sent (`sent`: its
    width and height), cut from the screen's full picture and enlarged to `side` pixels on its longer side
    (frames.enlarged): (the picture as a data URL, LOOKED told of it); ("", NOTHING_THERE) for an area outside the
    screenshot or of a few pixels."""
    full = data_url(observation)
    w, h = url_size(full)
    x0, y0, x1, y1 = (number(v) for v in corners)
    left, top = max(0, round(min(x0, x1))), max(0, round(min(y0, y1)))
    right, bottom = min(sent[0], round(max(x0, x1))), min(sent[1], round(max(y0, y1)))
    sx, sy = w / sent[0], h / sent[1]
    box = (round(left * sx), round(top * sy), min(w, round(right * sx)), min(h, round(bottom * sy)))
    if box[2] - box[0] < 4 or box[3] - box[1] < 4:
        return "", NOTHING_THERE
    url = enlarged(full, box, side)
    m = round(url_size(url)[0] / (right - left), 2)
    return url, LOOKED.format(x0=left, y0=top, x1=right, y1=bottom, m=f"{m:g}")


def screen_date(obs: Observation) -> str:
    """Today on the machine being driven: its clock decides what "yesterday" means, not ours."""
    try:
        day = datetime.fromisoformat(obs.clock)
    except ValueError:
        day = datetime.now()
    return day.strftime("%A, %B %d, %Y")


def number(v, default: float = 0.0) -> float:
    try:
        return float(v)
    except (TypeError, ValueError):
        return default


def wait_seconds(v) -> float:
    """The seconds a call asks to wait: one when it does not say, LONGEST_WAIT at most."""
    return max(0.0, min(number(v, 1.0), LONGEST_WAIT))


def point_at(x, y, sx: float, sy: float, width: float, height: float) -> dict:
    """A point of the screenshot as sent, on the screen. One on the far edge is the screen's last pixel; one beyond it
    stays beyond, for the core to refuse and the model to hear of: pinned to the edge, it would click there."""
    u, v = round(number(x) * sx), round(number(y) * sy)
    return {"x": u - 1 if u == int(width) else u, "y": v - 1 if v == int(height) else v}


def url_size(url: str) -> tuple[int, int]:
    """Width and height of a data URL's picture."""
    return picture_size(base64.b64decode(url.partition(",")[2]))


def miscalled(line: str, step: Step | None) -> bool:
    """The model's words name a mouse button that none of the step's clicks uses ("middle-click the tab", called as
    left_click)."""
    said = button_said(line)
    if not said or step is None:
        return False
    used = {str(a.get("button", "left")) for k, a in step_parts(step.kind, step.args) if k == "click"}
    return bool(used) and said not in used


def named(step: Step, line: str) -> Step:
    """The step with its words for the overlay: the model's line; what the step does (lexicon.step_words) when there
    is no line; and when the line names another mouse button than the step clicks with, what it does, then the line
    (which stays: the core reads it for the acts it refuses)."""
    did = step_words(step.kind, step.args)
    return replace(step, label=(lang.tr(", ").join([did, line]) if miscalled(line, step) else line) if line else did)


def as_action(steps: list[Step], words: str) -> Decision:
    """The steps of one reply's calls as one action (several run in order, "seq"), labelled with the last line of
    the reply's words; a reply whose calls change nothing (a screenshot) waits for the next picture."""
    label = words.splitlines()[-1].strip()[:80] if words else ""
    if not steps:
        wait = Step("wait", args={"seconds": 0.0})
        return Decision("act", replace(wait, label=label or step_words(wait.kind, wait.args)))
    step = steps[0] if len(steps) == 1 else Step("seq", args={"steps": [{"kind": s.kind, "args": s.args}
                                                                       for s in steps]})
    return Decision("act", named(step, label))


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
