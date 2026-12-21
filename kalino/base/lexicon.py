"""Words: what users say to stop or go on, and the lines the core shows about steps and runs.

Stopping cannot wait for a planner: a stop phrase is heard in the words while they are being said, and the core
pauses at once. The phrases are in the language file (lang), each language's own; users are understood in every
language the file has, and the lines the core shows are in the user's language (lang.tr).
"""
from __future__ import annotations

import re

from . import lang
from .lang import in_language, tr
from .protocol import step_parts

def _phrases(words: tuple[str, ...]) -> str:
    """Alternatives for a regex, the longest first, so a phrase wins over a shorter one inside it; a phrase in letters
    matches whole words only ("wait" stops, "waiting" does not)."""
    return "|".join(rf"\b{re.escape(w)}\b" if w.isascii() else re.escape(w) for w in sorted(words, key=len, reverse=True))


# Heard mid-sentence, these stop whatever is under way; words after them go on
# as a corrected request. A correction ("that's wrong") stops too.
_STOP = re.compile(_phrases(lang.words("stop")))
# A stop said on its own, a clause by itself, once or over and over ("stop stop stop"): inside other words it stops
# nothing ("stop the music" is a request).
_PUNCT = r"\s" + re.escape(lang.marks("comma", "list comma", "semicolon", "colon", "sentence end", "ellipsis"))
_LONE_STOP = re.compile(rf"(?:^|(?<=[{_PUNCT}]))(?:{_phrases(lang.words('lone stop'))})+(?=$|[{_PUNCT}])")
RESUME_PHRASES = lang.words("resume")
FOLDERS = ("~/Downloads", "~/Desktop", "~/Documents")   # the folders users name: the recognizer is told their names
# Words that hold a stop phrase and stop nothing: Chinese questions that ask "right?" or "should it click?", "don't
# stop" (12-21, the Mac: a request that ended on "..., right?" in Chinese, its "wrong" inside, waited for "continue").
_NO_STOP = lang.pattern("no stop")
_FILLER = re.compile(rf"[{_PUNCT}]+")
# Sounds that are no words: interjections a recogniser writes down, and a cough or a breath it hears as a full stop.
_SOUNDS = lang.pattern("sound")


def norm(text: str) -> str:
    return text.lower()


def bare(text: str) -> str:
    """The words alone: lower case, without punctuation and spacing, which a recognizer changes as it goes."""
    return _FILLER.sub("", norm(text))


def _heard_for_stops(text: str) -> str:
    """The text in lower case, the words that hold a stop phrase and stop nothing blanked out."""
    return _NO_STOP.sub(lambda m: " " * len(m.group()), norm(text))


def count_stops(text: str) -> int:
    """How many stop phrases the text contains."""
    t = _heard_for_stops(text)
    return len(_STOP.findall(t)) + len(_LONE_STOP.findall(t))


def strip_stops(text: str) -> str:
    """The text with stop phrases and punctuation removed."""
    return bare(_LONE_STOP.sub("", _STOP.sub("", _heard_for_stops(text))))


def after_last_stop(text: str) -> str:
    """What was said after the last stop phrase, punctuation removed; all of it if there is none."""
    t = _heard_for_stops(text)
    cut = max([m.end() for m in _STOP.finditer(t)] + [m.end() for m in _LONE_STOP.finditer(t)], default=0)
    return bare(t[cut:])


def ends_on_stop(text: str) -> bool:
    """The speaker's last words were a stop phrase, so whatever came before them waits."""
    return count_stops(text) > 0 and not after_last_stop(text)


def says_nothing(text: str) -> bool:
    """No words to act on: nothing, or only sounds (um, a cough) and punctuation."""
    return not _SOUNDS.sub("", _FILLER.sub(" ", norm(text))).split()


def is_resume(text: str) -> bool:
    """The whole utterance is a resume word, such as "continue"."""
    return bare(text) in {bare(p) for p in RESUME_PHRASES}


def switch_label(app: str) -> str:
    """How the overlay names bringing an app forward."""
    return tr("Switch to {app}", app=lang.called(app))


def steps_line(n: int) -> str:
    """What the planner says after one request's max_calls steps: the user's "continue" goes on with it."""
    return tr("That's {n} steps on this; say “continue” to keep going.", n=n)


def writing_line(text: str, typing: bool, done: bool = False) -> str:
    """How far a long reply (protocol.Long) has come: `text` written so far, the text to type when `typing`, else its
    words; `done`, all of it ("" when it wrote nothing to show)."""
    lines, chars = text.count("\n") + 1, len(text)
    if done:
        return (tr("Wrote what to type: {lines} lines.", lines=lines) if typing
                else tr("Wrote the reply: {chars} characters.", chars=chars) if text else "")
    if not text:
        return tr("Working this step out; it takes a while. What you say meanwhile I'll take once it's done.")
    return (tr("Writing what to type: {lines} lines so far. What you say meanwhile I'll take once this step is done.",
               lines=lines) if typing
            else tr("Writing the reply: {chars} characters so far. What you say meanwhile I'll take once it's done.",
                    chars=chars))


def last_lines(text: str, n: int = 3, width: int = 70) -> str:
    """The last `n` lines of `text` with words on them, each cut to `width` characters."""
    return "\n".join(s if len(s) <= width else s[:width - 1] + "…"
                     for s in [s.rstrip() for s in text.splitlines() if s.strip()][-n:])


def round_line(p: int, n: int) -> str:
    """Why the core stopped a run that goes round."""
    return tr("Did the same step {n} times in a row", n=n) if p == 1 else \
        tr("Did the same {p} steps {n} times in a row", p=p, n=n)


# How a planner on a priced API ends a session it may not go on with: the sum approved for paid calls is spent, or
# the model declined the request.
SPEND_LIMIT_LINE = tr("The spending cap for this API is reached; stopping here. To go on, raise the cap (the menu, "
                      "or kalino login <provider> --cap).")
NO_CREDIT_LINE = tr("The API says this account has no credit left: add credit with the provider, or pick another "
                    "model in the menu. Stopping here.")
KEY_REFUSED_LINE = tr("The API turned the key down: check it (kalino login, or the menu). Stopping here.")
REFUSED_LINE = tr("The model refused this request.")
NO_MODEL_LINE = tr("No model yet: click the icon at the top right of the menu bar, then Connect a model, and ask "
                   "again.")
PLAN_LIMIT_LINE = tr("The ChatGPT plan's allowance for now is used up; stopping here.")
PLAN_REFUSED_LINE = tr("The ChatGPT plan doesn't let this app use it (it takes Plus or Pro, and allowing the plan "
                       "when signing in); stopping here.")


def choose_prompt(n: int, what: str = "", names: str = "") -> str:
    """The question that offers candidates."""
    listed = tr(": {names}", names=names) if names else ""
    return tr("Found {n} {what}{listed}. Which one?", n=n, what=what, listed=listed)


class Who:
    """Who a line of a run's timeline comes from, as the trace prints it."""
    USER = "user"
    CORE = "core"
    MODEL = "model"
    EXECUTOR = "executor"
    OVERLAY = "overlay"
    ASSISTANT = "assistant"
    BRIDGE = "bridge"
    NETWORK = "network"
    JUDGE = "judge"
    SCREEN = "screen"
    RUNTIME = "runtime"


def unpriced_line(model: str, like: list[str]) -> str:
    """A paid API's model Kalino has no prices for: it cannot keep its spending under the cap, so it is not used."""
    return tr("Kalino has no prices for the model {model}, so it cannot keep its spending under the cap; pick one it "
              "has prices for{like}", model=model, like=(": " + tr(", ").join(like)) if like else "")


def sign_in_failed_line(why) -> str:
    return tr("Not signed in: {why}", why=why)


def typed_line(text: str) -> str:
    return f"typed: {text!r}"


def cancel_plan_line(request: str) -> str:
    return f"cancel planning {request}"


def drop_line(request: str, reason: str) -> str:
    return f"drop the reply to {request} ({reason})"


def done_check_line(request: str, seconds: float, done: bool, why: str, error: str = "") -> str:
    """The trace's line for a second look at a task the model called done (protocol.CheckDone)."""
    found = (f"no answer ({error}), let through" if error else "nothing against it" if done
             else f"against it: {why}")
    return f"second look {request} in {seconds:.2f}s: {found}"


def yes_check_line(request: str, seconds: float, yes: bool, act: str, answer: str, error: str = "") -> str:
    """The trace's line for a reading of the user's answer to a step put to them (protocol.CheckYes)."""
    return (f"{request} took {seconds:.2f}s: {'yes' if yes else 'no'} to {act} ({answer!r})"
            + (f", {error}" if error else ""))


def _short(text: str) -> str:
    return text if len(text) <= 16 else text[:15] + "…"


def caption(kind: str, target: str, args: dict, label: str) -> str:
    """What the overlay says about a step: the step's own line when it is in the user's language (the user's words,
    or a planner that writes that language), else the step in a few words; the overlay's ring shows where it
    lands."""
    if label and in_language(label):
        return label
    if kind == "activate_app":
        return switch_label(target)
    if kind == "open_with":
        app = str(args.get("app", ""))
        return tr("Open with {app}", app=lang.called(app))
    if kind in ("press", "select", "set_value"):
        return {"press": tr("Press"), "select": tr("Select")}.get(kind) or \
            tr("Fill in “{value}”", value=_short(str(args.get("value", ""))))
    return step_words(kind, args)


def closing(text: str) -> str:
    """What the overlay's status line adds to Done: the planner's last words when they are in the user's language.
    Words in another language stay in the conversation and the trace; the status line keeps to the user's."""
    return text if text and in_language(text) else ""


_BUTTONS = {"middle": lang.pattern("middle-click"), "right": lang.pattern("right-click")}


def button_said(text: str) -> str:
    """The mouse button the words say to click with ("middle" or "right"); "" when they name none, or both."""
    said = [button for button, p in _BUTTONS.items() if p.search(text)]
    return said[0] if len(said) == 1 else ""


def step_words(kind: str, args: dict) -> str:
    """A step in a few words, for the overlay and captions when the model gave none of its own."""
    out = []
    for k, a in step_parts(kind, args):
        if k == "click":
            count, button = int(a.get("count", 1)), str(a.get("button", "left"))
            did = ({2: tr("Double-click"), 3: tr("Triple-click")}.get(count)
                   or {"right": tr("Right-click"), "middle": tr("Middle-click")}.get(button, tr("Click")))
            name = str(a.get("name") or "").strip()
            out.append(tr("{did} “{name}”", did=did, name=_short(name)) if name else did)
        elif k == "type":
            out.append(tr("Type “{text}”", text=_short(str(a.get("text", "")).strip())))
        elif k in ("keys", "key_down", "key_up"):
            key = str(a.get("combo", a.get("key", "")))
            out.append({"keys": tr("Press {key}"), "key_down": tr("Hold {key}"),
                        "key_up": tr("Release {key}")}[k].format(key=key))
        elif k == "scroll":
            out.append(tr("Scroll up") if float(a.get("amount", 0)) > 0 else tr("Scroll down"))
        else:
            out.append({"move": tr("Move the mouse"), "drag": tr("Drag"), "wait": tr("Wait for the screen"),
                        "mouse_down": tr("Press the mouse button"),
                        "mouse_up": tr("Release the mouse button")}.get(k, k))
    return tr(", ").join(out)
