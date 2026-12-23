"""kalino in a terminal, before a session begins: the lines it says, one column in as Claude Code's are; a step under
way, with its turning mark, and one done, with its ✓; a question and its typed answer; one picked from a list with the
arrow keys; and a list of things to come, each ticked as it does. Keys are read one at a time, from termios on a Mac
and Linux and from Windows' console elsewhere: which of the two there is, is all this asks about the system."""
from __future__ import annotations

import getpass
import os
import re
import select
import shutil
import sys
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager

try:                                    # keys read one at a time: termios on a Mac and Linux,
    import termios
    import tty
except ImportError:
    termios = tty = None
try:                                    # msvcrt in Windows' console
    import msvcrt
except ImportError:
    msvcrt = None

from .base.lang import tr
from .engine.terminal import ACCENT, DIM, INDENT, TICK, cells, paint, wrapped

BOLD = "1"                               # a question's style; an option's explanation is DIM, the one at hand ACCENT
Option = str | tuple[str, str]           # an option's name, or its name and what it is (drawn dim after it)
TURNING = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏"                  # the mark of a step under way, one a tenth of a second
TURN = 0.1                               # seconds between two of its shapes
PASTED = 0.05                            # seconds within which the next line of one paste comes
ARROWS = {b"[A": "up", b"[B": "down", b"OA": "up", b"OB": "down"}
KEYS = {b"\r": "enter", b"\n": "enter", b"k": "up", b"j": "down", b"q": "esc"}
CONSOLE_ARROWS = {"H": "up", "P": "down"}       # Windows' console: an arrow is a prefix ("\x00" or "\xe0"), then this


# ---------------------------------------------------------------------------------------------- lines

def _paint(style: str, text: str) -> str:
    return paint(style, text, sys.stdout.isatty())


def _cut(text: str, room: int) -> str:
    """Text cut to fit in `room` columns, … where it was cut: one row of the terminal each, so a drawing can be drawn
    over."""
    if cells(text) <= room:
        return text
    out, used = "", 0
    for c in text:
        if used + cells(c) > room - 1:
            break
        out, used = out + c, used + cells(c)
    return out + "…"


def _room(taken: int = 0) -> int:
    """The columns a row has left after its indent and `taken` more."""
    return shutil.get_terminal_size().columns - len(INDENT) - 1 - taken


def _rows_of(text: str, indent: str) -> str:
    """Text as rows that begin at `indent`, a long line of it broken. Off a terminal a line stays whole."""
    room = _room(len(indent) - len(INDENT))
    rows = [row for line in text.split("\n")
            for row in (wrapped(line, room) if sys.stdout.isatty() else [line.rstrip()])]
    return "\n".join(indent + row if row else "" for row in rows)


def say(text: str = "", style: str = "") -> None:
    """Lines of the start, indented as its questions are."""
    print("\n".join(INDENT + _paint(style, row[len(INDENT):]) if style and row else row
                    for row in _rows_of(text, INDENT).split("\n")), flush=True)


def note(text: str) -> None:
    """Lines under the one before them, further in: what goes with it."""
    print(_rows_of(text, INDENT * 3), flush=True)


def done(text: str, seconds: float | None = None) -> None:
    """A step done: ✓, what it gave, and the seconds it took, dim."""
    took = "" if seconds is None else f"{seconds:.1f} s" if seconds < 60 else f"{seconds // 60:.0f} min {seconds % 60:02.0f} s"
    rows = _rows_of(text, INDENT * 3).lstrip()       # under the ✓, further rows begin where the first does
    print(INDENT + _paint(ACCENT, TICK) + " " + rows + (_paint(DIM, f" · {took}") if took else ""), flush=True)


def under_way(label: str | Callable[[], str], finished: Callable[[], bool], began: float,
              far: Callable[[], str] = str) -> None:
    """Waits until finished(), saying meanwhile what is under way: a turning mark, `label` (as it is by then, when it is
    asked for), then how `far` it is, or `…` and the seconds since `began` when that cannot be told; redrawn in place on
    a terminal, elsewhere each label once. Nothing when it is finished already."""
    turn, said = 0, ""
    while not finished():
        now = label if isinstance(label, str) else label()
        if sys.stdout.isatty():
            how = far()
            line = _cut(f"{now} {how}", _room(taken=2)) if how else _cut(f"{now}…", _room(taken=9))
            sys.stdout.write(f"\r\x1b[K{INDENT}{_paint(ACCENT, TURNING[turn % len(TURNING)])} {line}"
                             + ("" if how else _paint(DIM, f" {time.monotonic() - began:.0f} s")))
            sys.stdout.flush()
        elif now != said:
            print(INDENT + now + "…", flush=True)
        turn, said = turn + 1, now
        time.sleep(TURN)
    if turn and sys.stdout.isatty():
        sys.stdout.write("\r\x1b[K")
        sys.stdout.flush()


def ticking(things: Callable[[], dict[str, bool]], hint: Callable[[], str] = str, every: float = 1.0) -> None:
    """Things that come one by one, each on a row with a turning mark until it is there, then a ✓: `things` says which
    there are and whether each is, asked again `every` second until all of them are, with a `hint` dim under them
    meanwhile. On a terminal the rows are drawn over; elsewhere each one is said once, when it is there."""
    turn, drawn, told = 0, 0, set()
    while True:
        now = things()
        if not sys.stdout.isatty():
            for name in [n for n, here in now.items() if here and n not in told]:
                told.add(name)
                done(name)
        looked, over = time.monotonic(), all(now.values())
        while True:
            if sys.stdout.isatty():
                marks = {name: _paint(ACCENT, TICK if here else TURNING[turn % len(TURNING)]) for name, here in now.items()}
                rows = [f"{INDENT * 3}{marks[name]} {_cut(name, _room(taken=4))}" for name in now]
                below = "" if over else hint()
                drawn = _draw(rows + (["", INDENT * 3 + _paint(DIM, _cut(below, _room(taken=2)))] if below else []), drawn)
            if over:
                return
            turn += 1
            time.sleep(TURN)
            if time.monotonic() - looked >= every:
                break


def shell_lines(command: str, room: int) -> list[str]:
    """A long shell command as lines to copy and run: broken before its options (a quoted part kept whole), each line
    but the last ending in a backslash."""
    words = re.findall(r"""(?:[^\s'"]+|'[^']*'|"[^"]*")+""", command)
    groups: list[list[str]] = []          # the program and its words, each option with its value, the words after
    for w in words:
        last = groups[-1] if groups else None
        if last and not w.startswith("-") and (not last[0].startswith("-") or len(last) == 1):
            last.append(w)
        else:
            groups.append([w])
    lines = [""]
    for g in map(" ".join, groups):
        if lines[-1] and len(lines[-1]) + 1 + len(g) > room - 2:
            lines.append(g)
        else:
            lines[-1] = f"{lines[-1]} {g}".strip()
    return [line + " \\" for line in lines[:-1]] + lines[-1:]


# ---------------------------------------------------------------------------------------------- a typed answer

def _about(about: str) -> None:
    """A blank line, then what a typed answer is, dim, above its prompt."""
    print()
    if about:
        say(about, DIM)


def ask(prompt: str, about: str = "") -> str:
    """What the user types after this short prompt, with what it is above it."""
    _about(about)
    return input(INDENT + _paint(BOLD, prompt)).strip()


def _hidden(prompt: str) -> str:
    """What is typed after the prompt, shown nowhere: all of it when several lines are pasted at once. getpass gives the
    first and lets the rest go, so a key copied with a line break in it would only look like a wrong one."""
    try:
        fd = sys.stdin.fileno() if termios is not None and sys.stdin.isatty() else -1
    except (OSError, ValueError):             # stood in for: no file behind it
        fd = -1
    if fd < 0:
        typed = getpass.getpass(prompt)
        while msvcrt is not None and msvcrt.kbhit():
            typed += msvcrt.getwch()
        return typed
    was, typed = termios.tcgetattr(fd), bytearray()
    print(prompt, end="", flush=True)
    try:
        tty.setcbreak(fd)                     # not shown, given as it comes, Ctrl-C still an interruption
        while got := os.read(fd, 4096).replace(b"\r", b"\n"):
            for c in got:
                if c in b"\x7f\x08":
                    del typed[-1:]
                else:
                    typed.append(c)
            if typed.endswith(b"\x04") or typed.endswith(b"\n") and not select.select([fd], [], [], PASTED)[0]:
                break
    finally:
        termios.tcsetattr(fd, termios.TCSADRAIN, was)
        print()
    return typed.decode(errors="replace").removesuffix("\x04")


def ask_hidden(prompt: str, about: str = "") -> str:
    """A secret the user types after this short prompt, not shown, with what it is above it."""
    _about(about)
    return _hidden(INDENT + _paint(BOLD, prompt)).strip()


# ---------------------------------------------------------------------------------------------- picking from a list

def _console_key() -> str:
    """The next key pressed in Windows' console, by name as _terminal_keys gives it. Ctrl-C reads as a character
    there, so it is raised as it would be elsewhere."""
    c = msvcrt.getwch()
    if c in ("\x00", "\xe0"):
        return CONSOLE_ARROWS.get(msvcrt.getwch(), "")
    if c == "\x03":
        raise KeyboardInterrupt
    return "esc" if c == "\x1b" else KEYS.get(c.encode(), c)


@contextmanager
def _terminal_keys() -> Iterator[Callable[[], str]]:
    """The keys pressed on this terminal, read one at a time by name (up, down, enter, esc, or the character), with
    the terminal in cbreak mode meanwhile (no echo, no waiting for Enter), the cursor hidden, and as it was
    afterwards. Windows' console gives keys one at a time as it is."""
    if termios is None:
        sys.stdout.write("\x1b[?25l")
        try:
            yield _console_key
        finally:
            sys.stdout.write("\x1b[?25h")
            sys.stdout.flush()
        return
    fd = sys.stdin.fileno()
    was = termios.tcgetattr(fd)

    def read() -> str:
        c = os.read(fd, 1)
        if c == b"\x1b":
            return ARROWS.get(os.read(fd, 2), "") if select.select([fd], [], [], 0.05)[0] else "esc"
        return KEYS.get(c, c.decode(errors="ignore"))

    try:
        tty.setcbreak(fd)
        sys.stdout.write("\x1b[?25l")
        yield read
    finally:
        sys.stdout.write("\x1b[?25h")
        sys.stdout.flush()
        termios.tcsetattr(fd, termios.TCSADRAIN, was)


def _rows(title: str, options: list[Option], at: int | None, hint: str) -> list[str]:
    """A question as drawn, as Claude Code draws its own: a blank row, the question, a blank row, each option
    numbered on its row (the one `at` marked ❯ and in the accent colour, what it is after a dim ·), then a blank row
    and the keys, dim. Each fits in one row."""
    room = _room()
    digits = len(str(len(options)))
    rows = ["", INDENT + _paint(BOLD, _cut(title, room)), ""]
    for i, o in enumerate(options):
        name, about = (o, "") if isinstance(o, str) else o
        line = _cut(f"{'❯' if i == at else ' '} {i + 1:>{digits}}. {name}" + (f" · {about}" if about else ""), room)
        head, _, rest = line.partition(" · ")
        rows.append(INDENT + (_paint(ACCENT, head) if i == at else head) + (_paint(DIM, " · " + rest) if rest else ""))
    return rows + (["", INDENT + _paint(DIM, _cut(hint, room))] if hint else [])


def _draw(rows: list[str], over: int) -> int:
    """These rows, drawn over the `over` rows drawn last, each cleared only once it is written, so nothing blinks; how
    many were drawn."""
    sys.stdout.write((f"\x1b[{over}A" if over else "") + "\r" + "".join(r + "\x1b[K\n" for r in rows) + "\x1b[J")
    sys.stdout.flush()
    return len(rows)


def pick(title: str, options: list[Option], at: int = 0, keys: Callable[[], str] | None = None) -> int | None:
    """The option the user picks: ↑ ↓ (or j k) move, Enter picks, a digit picks that one, Esc (or q) leaves (None).
    Once picked, the question folds into one line with the answer. `keys` reads the next key by name, this
    terminal's when not given; input that is no terminal (a pipe, a file) takes the option's number and Enter."""
    if keys is None and ((termios is None and msvcrt is None) or not sys.stdin.isatty()):
        return _typed(title, options)
    if keys is None:
        with _terminal_keys() as read:
            return pick(title, options, at, read)
    hint = tr("↑↓ to select · Enter to confirm · Esc to exit")
    drawn = _draw(_rows(title, options, at, hint), 0)
    while True:
        k = keys()
        if k in ("up", "down"):
            at = (at + (1 if k == "down" else -1)) % len(options)
            drawn = _draw(_rows(title, options, at, hint), drawn)
            continue
        chosen = (None if k == "esc" else at if k == "enter" else
                  int(k) - 1 if k.isdigit() and 1 <= int(k) <= len(options) else -1)
        if chosen == -1:
            continue
        name = "" if chosen is None else options[chosen] if isinstance(options[chosen], str) else options[chosen][0]
        gap = "" if title and cells(title[-1]) == 2 else " "        # a wide colon has its own space after it
        _draw(["", INDENT + _paint(BOLD, title) + gap + _paint(ACCENT, name)] if name else [], drawn)
        return chosen


def _typed(title: str, options: list[Option]) -> int | None:
    for row in _rows(title, options, None, ""):
        print(row)
    got = ask(tr("Enter a number: "))
    return int(got) - 1 if got.isdigit() and 1 <= int(got) <= len(options) else None
