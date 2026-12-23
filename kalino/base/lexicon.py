"""Words: what users say to stop or go on, and the lines the core shows about steps and runs.

Stopping cannot wait for a planner: a stop phrase is heard in the words while they are being said, and the core
pauses at once. The phrases are in the language file (lang), each language's own; users are understood in every
language the file has, and the lines the core shows are in the user's language (lang.tr).
"""
from __future__ import annotations

import re

from . import lang, places
from .lang import in_language, tr
from .protocol import step_parts

def _phrases(words: tuple[str, ...]) -> str:
    """Alternatives for a regex, the longest first, so a phrase wins over a shorter one inside it; a phrase in letters
    matches whole words only ("wait" stops, "waiting" does not)."""
    return "|".join(rf"\b{re.escape(w)}\b" if w.isascii() else re.escape(w) for w in sorted(words, key=len, reverse=True))


_PUNCT = r"\s" + re.escape(lang.marks("comma", "list comma", "semicolon", "colon", "sentence end", "ellipsis"))
# What a stop phrase takes along: the words that only close it and ask nothing (a particle that ends a Chinese
# sentence, "wait a sec", "stop it"), and sounds ("stop, um"). Left after it, they read as words said after the stop,
# a request.
_CLOSING = rf"(?:[{_PUNCT}]*(?:{lang.pattern('after stop').pattern}|{lang.pattern('sound').pattern}))*"
# Heard mid-sentence, these stop whatever is under way; words after them go on
# as a corrected request. A correction ("that's wrong") stops too.
_STOP = re.compile(rf"(?:{_phrases(lang.words('stop'))}){_CLOSING}")
# A stop said on its own, a clause by itself, once or over and over ("stop stop stop"): inside other words it stops
# nothing ("stop the music" is a request).
_LONE_STOP = re.compile(rf"(?:^|(?<=[{_PUNCT}]))(?:{_phrases(lang.words('lone stop'))})+{_CLOSING}(?=$|[{_PUNCT}])")
RESUME_PHRASES = lang.words("resume")
FOLDERS = ("~/Downloads", "~/Desktop", "~/Documents")   # the folders users name: the recognizer is told their names
# Words that hold a stop phrase and stop nothing: "don't stop", and Chinese questions that ask "right?" (which has
# "wrong" in it) or "should it click?". Taken for a stop, a request that ends on one would wait for "continue".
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
    """How many stop phrases the text contains: a phrase that is also a stop said on its own counts once."""
    t = _heard_for_stops(text)
    return len({m.end() for m in _STOP.finditer(t)} | {m.end() for m in _LONE_STOP.finditer(t)})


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


def writing_line(text: str, typing: bool, done: bool = False, cut: bool = False) -> str:
    """How far a long reply (protocol.Long) has come: `text` written so far, the text to type when `typing`, else its
    words; `done`, all of it ("" when it wrote nothing to show); `cut`, stopped before it was done."""
    lines, chars = text.count("\n") + 1, len(text)
    if done:
        return (tr("Wrote what to type: {lines} lines.", lines=lines) if typing
                else tr("Wrote the reply: {chars} characters.", chars=chars) if text else "")
    if cut:
        return tr("Stopped partway.") if not text else (
            tr("Stopped partway: {lines} lines written.", lines=lines) if typing
            else tr("Stopped partway: {chars} characters written.", chars=chars))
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
KEY_REFUSED_LINE = tr("The API does not take this key. Run kalino login in another terminal to give another, then ask "
                      "again.")
REFUSED_LINE = tr("The model refused this request.")
PLAN_LIMIT_LINE = tr("The ChatGPT plan's allowance for now is used up; stopping here.")
PLAN_REFUSED_LINE = tr("The ChatGPT plan doesn't let this app use it (it takes Plus or Pro, and allowing the plan "
                       "when signing in); stopping here.")


class Trouble:
    """What kept a model from answering, as protocol.Planned.error names it to the core. Any other error there is one
    that says no more to the user than that no usable answer came; as it came, it is in the trace."""
    NETWORK = "network"      # no way to a hosted model
    DOWN = "down"            # nothing answers where the user's own model server should be
    TIMEOUT = "timeout"      # the request went out, and nothing came back
    BUSY = "busy"            # turned away for now: too many requests, or overloaded
    BROKE = "broke"          # it failed on the model's side
    KEY = "key"              # the key is not taken
    BLIND = "blind"          # the model takes no pictures, and every request carries the screen


def trouble_line(trouble: str, server: str = "") -> str:
    """What went wrong with the model, in a few words. `server`: the address of the user's own model server, "" for a
    hosted model."""
    return {Trouble.NETWORK: tr("The network did not come back"),
            Trouble.DOWN: tr("Nothing answers at {server}", server=server),
            Trouble.TIMEOUT: tr("The model did not answer"),
            Trouble.BUSY: tr("The model's side is too busy"),
            Trouble.BROKE: tr("The model's side failed"),
            Trouble.KEY: tr("The key was not taken"),
            Trouble.BLIND: tr("This model cannot see screenshots")}.get(trouble, tr("The model gave no usable answer"))


def again_line(trouble: str, seconds: float, server: str = "") -> str:
    """Before the model is asked again: what happened, and what comes next. `seconds`: until then, or for a model that
    did not answer how long it was waited for."""
    n = round(seconds)
    return {Trouble.NETWORK: tr("The network is down; I will go on once it is back."),
            Trouble.DOWN: tr("Nothing answers at {server}. I will go on once your model server is up.", server=server),
            Trouble.TIMEOUT: tr("The model has not answered in {seconds} seconds; asking it once more.", seconds=n),
            Trouble.BUSY: tr("The model's side is too busy; trying again in {seconds} seconds.", seconds=n),
            Trouble.BROKE: tr("The model's side failed; trying again in {seconds} seconds.", seconds=n)}[trouble]


def gave_up_line(trouble: str, server: str = "") -> str:
    """Once the model is asked no more: what happened, and what the user can do about it."""
    if trouble == Trouble.KEY:
        return KEY_REFUSED_LINE
    if trouble == Trouble.BLIND:
        return tr("This model cannot see screenshots, so it cannot work here. Run kalino login in another terminal to "
                  "pick one that can, then ask again.")
    how = (tr("Say “continue” once it is back.") if trouble == Trouble.NETWORK else
           tr("Start your model server, then say “continue”.") if trouble == Trouble.DOWN else
           tr("See whether {server} still runs, then say “continue”.", server=server)
           if trouble == Trouble.TIMEOUT and server else
           tr("Say “continue” to try again, or run kalino login in another terminal to pick another model."))
    return tr("{what}, so I stopped. {how}", what=trouble_line(trouble, server), how=how)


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
    return (tr("Kalino has no prices for the model {model}, so it cannot keep its spending under the cap; pick one it "
               "has prices for{like}", model=model, like=(": " + tr(", ").join(like)) if like else "")
            + tr("; or give the prices of {model} in {file}, input and output in US dollars per million tokens",
                 model=model, file=places.PRICES_FILE))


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


_CLICKED = lang.pattern("click on")


def thing_clicked(text: str) -> str:
    """What the words say is clicked, by its name in quotes (click on "Save"); "" when they give none."""
    m = _CLICKED.search(text)
    return next(filter(None, m.groups()), "").strip() if m else ""


def did_line(kind: str, target: str, args: dict, label: str) -> str:
    """A step as the terminal names it: what was done, in a few words; by the model's own line where a click does not
    say what it is on, when that line is in the user's language."""
    unnamed = any(k == "click" and not str(a.get("name") or "").strip() for k, a in step_parts(kind, args))
    return label if unnamed and label and in_language(label) else caption(kind, target, args, "")


def step_words(kind: str, args: dict) -> str:
    """A step in a few words, for the overlay and captions when the model gave none of its own."""
    out = []
    parts = step_parts(kind, args)
    kinds = [k for k, _ in parts]
    if "mouse_down" in kinds and "mouse_up" in kinds[kinds.index("mouse_down"):]:       # held and moved: a drag
        down = kinds.index("mouse_down")
        parts[down:kinds.index("mouse_up", down) + 1] = [("drag", {})]
    for k, a in parts:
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
        elif k == "activate_app":
            out.append(switch_label(str(a.get("app", ""))))
        elif k == "scroll":
            out.append(tr("Scroll up") if float(a.get("amount", 0)) > 0 else tr("Scroll down"))
        else:
            out.append({"move": tr("Move the mouse"), "drag": tr("Drag"), "wait": tr("Wait for the screen"),
                        "mouse_down": tr("Press the mouse button"),
                        "mouse_up": tr("Release the mouse button")}.get(k, k))
    return tr(", ").join(out)
