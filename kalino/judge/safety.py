"""Checks on a proposed step before anything is shown or sent.

The first release sends, deletes or pays only as a step the user was asked
about and answered, the model then taking that very step (see same_act,
same_step). For presses and clicks the check reads the control's own label and
value; the model's label for the step counts only where nothing reads the
control it acts on. Selecting or opening a file is never blocked for what the
file is called.
"""
from __future__ import annotations

import math
import re

from ..base import keys, lang
from ..base.lang import tr
from ..base.protocol import Element, Step, step_parts

CONTROL_ROLES = frozenset({"AXButton", "AXMenuItem", "AXMenuButton", "AXPopUpButton", "AXLink", "AXMenuBarItem",
                           # the same controls as AT-SPI names them on Linux
                           "push button", "toggle button", "menu item", "check menu item", "radio menu item",
                           "link", "menu"})


# The kinds of act a step is asked about before it runs (kalino start --dangerously-skip-approvals leaves some or all
# out, CoreConfig.asks): the words of each in every language, as each finds them, and its name. English counts whole,
# in its forms and with "re" in front (Resend, repay; "Eraser tool", "payload", "sender" and "Deleted Items" name no
# such act); Chinese wherever it is.
_KINDS = {"send": (lang.pattern("send"), tr("sending")),
          "delete": (lang.pattern("delete"), tr("deleting")),
          "pay": (lang.pattern("pay"), tr("paying"))}
ACT_KINDS = tuple(_KINDS)


def kind_name(kind: str) -> str:
    return _KINDS[kind][1]


# A command that takes files or a disk away for good, typed where a shell would run it: at the start of a line, or after
# sudo, a pipe or another command ("npm run build && rm -rf dist"; "a farm" and "--rm" name none).
_ERASES = re.compile(r"""(?:^|[;&|(`]|\bsudo\b)[ \t$>#%]*(
    (?:rm|rmdir|shred|unlink) [ \t]+ [^\s;&|]+ (?:[ \t]+[^\s;&|]+)*
    | git [ \t]+ (?:clean [ \t]+ -\w*f | reset [ \t]+ --hard) [^\n;&|]*
    | find [ \t] [^\n;|]* -delete
    | dd [ \t] [^\n;|]* \bof=\S+ | mkfs\S* [^\n;&|]* | diskutil [ \t]+ erase\w* [^\n;&|]*
    | (?:del|erase|rd) [ \t]+ [^\n;&|]* | format [ \t]+ [a-z]: | (?:Remove-Item|ri) [ \t] [^\n;|]*
)""", re.X | re.M | re.I)


NEAR = 24.0      # screen units: a click this close to the one asked about clicks the same thing


def act_of(combo: str) -> str:
    """The kind of act a shortcut does ("" for none): cmd, which models call super as well, with a delete key deletes in
    Finder and many apps, and with shift and D sends in Mail; cmd or ctrl with Enter sends in mail and chat apps."""
    *held, key = combo.split("+")
    cmd = bool({"cmd", "super"} & set(held))
    if key == "enter" and (cmd or "ctrl" in held) or key == "d" and cmd and "shift" in held:
        return "send"
    return "delete" if key in ("backspace", "delete") and cmd else ""


def same_act(why: str, yes: str) -> bool:
    """Whether a refusal is for the act the user answered about: the answer lets that act through, once."""
    return bool(why) and why.casefold() == yes.casefold()


def same_step(a: Step, b: Step) -> bool:
    """Whether two steps do the same: the same kinds on the same target with the same keys and text, each click
    within NEAR of the other's (a model asked again aims at the same control a few points off)."""
    pa, pb = step_parts(a.kind, a.args), step_parts(b.kind, b.args)
    if a.kind != b.kind or a.target != b.target or len(pa) != len(pb):
        return False
    for (ka, xa), (kb, xb) in zip(pa, pb):
        rest_a = {k: v for k, v in xa.items() if k not in ("x", "y")}
        rest_b = {k: v for k, v in xb.items() if k not in ("x", "y")}
        if ka != kb or rest_a != rest_b or ("x" in xa) != ("x" in xb):
            return False
        if "x" in xa and math.dist((xa["x"], xa.get("y", 0)), (xb["x"], xb.get("y", 0))) > NEAR:
            return False
    return True


def refuse(step: Step, element: Element | None, words: bool = True,
           asks: tuple[str, ...] = ACT_KINDS) -> str:
    """Why this step may not run in this release, or "" if it may. Steps run together are refused if any is.
    `words`: whether the model's own words for the step count (its label, the name it gives what it clicks), as they
    must where nothing reads the control under a click. Where the desktop reads it, the control decides: a click that
    selects a chart to delete it next ("Let me first delete the old chart by clicking on it") deletes nothing, and the
    button or menu item that deletes is checked when it is clicked. `asks`: the kinds of act asked about (ACT_KINDS)."""
    if step.kind == "seq":                # each act in it is named: a yes to the batch is a yes to them all
        whys = [refuse(Step(kind, args=args, label=step.label), element, words, asks)
                for kind, args in step_parts(step.kind, step.args)]
        return tr(", ").join(w for w in whys if w)
    if step.kind == "keys":
        combo = keys.combo(str(step.args.get("combo", "")))
        return tr("the keys {combo}", combo=combo) if act_of(combo) in asks else ""
    if step.kind == "type":
        m = _ERASES.search(str(step.args.get("text", ""))) if "delete" in asks else None
        return tr("“{text}”", text=m.group(1).strip()) if m else ""
    if step.kind not in ("press", "click"):
        return ""
    texts = [step.label, str(step.args.get("name") or "")] if words else []
    if element is not None and element.role in CONTROL_ROLES:
        texts += [element.label, element.value]
    for text in texts:
        for kind in asks:
            m = _KINDS[kind][0].search(text or "")
            if m:
                return tr("“{text}”", text=m.group(0))
    return ""
