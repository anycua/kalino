"""The run in the terminal. A line that stays (the user's finished words, a step taken, the assistant's words) goes on a
line of its own. A line that passes (words still being heard, how things stand) is the bottom line, rewritten in place by
the next one: one sentence of the user's is one line, however many times it was heard and planned from. What is typed is
drawn at the end of the bottom line. Written elsewhere than a terminal (a pipe, a file), only the lines that stay are,
with no control characters.

Two views show a run there (engine.live's `view`). Timeline prints the trace as it is written, to develop with (kalino
live). Conversation shows what the user needs and no more (kalino): their words, each step done, what Kalino says, and
at the bottom how things stand now.

What a line of kalino's looks like, how wide it is and where it is broken is said here for all of it, the start's
questions and lines too (prompt.py)."""
from __future__ import annotations

import atexit
import codecs
import ctypes
import os
import re
import select
import shutil
import sys
import threading
import unicodedata
from collections.abc import Callable, Iterator
from typing import TextIO

try:                      # keys read one at a time; where there is no termios, a line at a time as the console gives it
    import termios
    import tty
except ImportError:
    termios = tty = None

from ..base.lang import tr

INDENT = " "              # every line of kalino's, one column in, as Claude Code's are
TICK, CROSS = "✓", "✗"    # before a step done, and one that did not work
DIM, ACCENT = "2", "1;36"     # terminal styles: what only explains or passes, and what to look at
HEAD = 22                 # cells a line keeps from its start when cut: its time and who it is from
TYPED = "  › "            # before what is being typed, after the bottom line's own words
CLEAR = "\r\x1b[2K"       # the bottom line gone, the cursor at its start
CONSOLE_IN, CONSOLE_OUT = -10, -11      # the handles of Windows' console
_SEQUENCE = re.compile(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|O.|.)?")    # what an arrow or another key that is no letter sends
_CONTROL = re.compile(r"[\x00-\x09\x0b-\x1f\x7f-\x9f]+")          # control characters, a new line aside


def console_mode(handle: int, on: int, off: int = 0) -> Callable[[], None]:
    """These bits of a console handle's mode turned on and off, and what puts them back; nothing where there is no such
    console (another system, a pipe)."""
    kernel, mode = getattr(getattr(ctypes, "windll", None), "kernel32", None), ctypes.c_uint32()
    if kernel is None or not kernel.GetConsoleMode(kernel.GetStdHandle(handle), ctypes.byref(mode)):
        return lambda: None
    kernel.SetConsoleMode(kernel.GetStdHandle(handle), mode.value & ~off | on)
    return lambda: kernel.SetConsoleMode(kernel.GetStdHandle(handle), mode.value)


def console_escapes() -> None:
    """Windows' console told to act on escape sequences (colours, the cursor moved, a line cleared), as a Mac's and
    Linux's terminals do; Windows Terminal does already, the older console window only when told."""
    console_mode(CONSOLE_OUT, on=0x0004)                    # ENABLE_VIRTUAL_TERMINAL_PROCESSING


def cells(text: str) -> int:
    """How many terminal cells the text takes: two for a wide character (Chinese, Japanese, Korean), none for a
    combining mark."""
    return sum(0 if unicodedata.combining(c) else 2 if unicodedata.east_asian_width(c) in "WF" else 1 for c in text)


def fitted(line: str, room: int) -> str:
    """The line on one terminal line `room` cells wide: as it is when it fits, else its start (HEAD, or half the room
    where that is less) and as much of its end as fits after an ellipsis, the latest words of a sentence still being
    heard."""
    line = " ".join(line.split("\n"))
    if cells(line) <= room:
        return line
    head, tail = "", ""
    for c in line:
        if cells(head + c) > min(HEAD, room // 2):
            break
        head += c
    for c in reversed(line[len(head):]):
        if cells(head + "…" + c + tail) > room:
            break
        tail = c + tail
    return head + "…" + tail


def paint(style: str, text: str, tty: bool) -> str:
    """Text in a terminal style; plain where NO_COLOR is set (no-color.org) or the output is no terminal."""
    return f"\x1b[{style}m{text}\x1b[0m" if text and tty and not os.environ.get("NO_COLOR") else text


def _words(line: str) -> list[str]:
    """What a line may be broken between: its words, each with the spaces after it, and its Chinese characters, each
    with the marks that close on it or open before it."""
    out: list[str] = []
    before = " "
    for c in line:
        kind = unicodedata.category(c)
        kept = (c.isspace() or kind in ("Po", "Pe", "Pf") or kind[0] == "M" or unicodedata.category(before) in ("Ps", "Pi")
                or not before.isspace() and cells(c) < 2 and cells(before) < 2)
        if out and kept:
            out[-1] += c
        else:
            out.append(c)
        before = c
    return out


def wrapped(line: str, room: int) -> list[str]:
    """The line as rows of at most `room` cells, broken between words, which a terminal does not do by itself."""
    rows, row = [], ""
    for piece in _words(line):
        if row and cells((row + piece).rstrip()) > room:
            rows.append(row.rstrip())
            row = ""
        row += piece
    return [*rows, row.rstrip()]


class Terminal:
    """Writes a run's lines and reads what is typed under them (see the module): call it with a line that stays,
    passing() with one that passes, lines() for what is typed."""

    def __init__(self, out: TextIO | None = None, keys: TextIO | None = None):
        self.out, self.keys = out or sys.stdout, keys or sys.stdin
        self.tty = self.out.isatty()
        self.bottom = ""                  # the passing line on the bottom line now
        self.dim = False                  # it is drawn dim
        self.typed = ""                   # what is typed so far, Enter not pressed yet
        self.drawn = False                # something is on the bottom line
        self.closed = False
        self._back: Callable[[], None] | None = None      # puts back the terminal's own way with keys
        self._held = False                # what is written waits (see still)
        self._waits = ""
        self._lock = threading.RLock()

    def __call__(self, line: str) -> None:
        with self._lock:
            self._write((CLEAR if self.drawn else "") + line + "\n")
            self.bottom, self.drawn = "", False
            if self.typed and not self.closed:    # a line that stays goes above what is being typed
                self._draw()

    def still(self, on: bool) -> None:
        """While `on`, what is written waits: the screen is being watched for what a step changes on it, and this
        terminal may be on that screen."""
        with self._lock:
            self._held = on and self.tty and not self.closed
            self._write("")

    def _write(self, text: str) -> None:
        text = self._waits + text
        self._waits = text if self._held else ""
        if self._held or not text:
            return
        try:
            self.out.write(text)
        except UnicodeEncodeError:                # a character this terminal has no code for
            code = self.out.encoding
            self.out.write(text.encode(code, "replace").decode(code))
        self.out.flush()

    def passing(self, line: str, dim: bool = False) -> None:
        if not self.tty or self.closed:
            return
        with self._lock:
            self.bottom, self.dim = line, dim
            self._draw()

    def _draw(self) -> None:
        room = self.columns - 1
        typed = TYPED + self.typed if self.typed else ""
        plain = self.bottom + typed
        styled = self.dim and "\n" not in plain and cells(plain) <= room
        self._write(CLEAR + (paint(DIM, self.bottom, self.tty) + typed if styled else fitted(plain, room)))
        self.drawn = True

    @property
    def columns(self) -> int:
        try:
            return os.get_terminal_size(self.out.fileno()).columns or 80
        except (OSError, ValueError, AttributeError):
            return shutil.get_terminal_size().columns

    def lines(self, own_keys: Callable[[], bool] = lambda: False) -> Iterator[str]:
        """What is typed, a line at a time ("" for Enter alone), until the input or the run ends. On a terminal the keys
        are read as they come and drawn here: the terminal's own echo would be wiped each time the bottom line is
        rewritten. Where keys cannot be read so, it is that echo, and the line it leaves behind at Enter is taken
        away. Not the keys that come while own_keys(): Kalino may type into the very terminal it runs in, and what it
        types there is nobody's words to it."""
        if termios is None or not self.tty or not self.keys.isatty():
            # A click in Windows' older console window selects text, and until a key is pressed there whatever writes
            # to it stands still, the run with it: not while it runs (ENABLE_EXTENDED_FLAGS, ENABLE_QUICK_EDIT_MODE).
            self._until_the_end(console_mode(CONSOLE_IN, on=0x0080, off=0x0040))
            for line in self.keys:
                if self.tty and self.keys.isatty() and not self.closed:
                    with self._lock:
                        self._write("\x1b[A")
                        self._draw()
                if not own_keys():
                    yield line.rstrip("\r\n")
            return
        fd = self.keys.fileno()
        with self._lock:
            if self.closed:
                return
            was = termios.tcgetattr(fd)
            self._until_the_end(lambda: termios.tcsetattr(fd, termios.TCSADRAIN, was))
            tty.setcbreak(fd)
        decoder = codecs.getincrementaldecoder("utf-8")(errors="ignore")
        while not self.closed:
            if not select.select([fd], [], [], 0.2)[0]:
                continue
            data = os.read(fd, 4096)
            if not data:
                return
            keys = _SEQUENCE.sub("", decoder.decode(data)).replace("\r\n", "\n").replace("\t", " ")
            if not own_keys():
                yield from self._take(keys)

    def _take(self, keys: str) -> Iterator[str]:
        """The keys added to what is typed; each line they finish. Whoever types sees it at once."""
        self.still(False)
        for c in keys:
            line = None
            with self._lock:
                if c in "\r\n":
                    line, self.typed = self.typed, ""
                elif c in "\x7f\b":
                    self.typed = self.typed[:-1]
                elif c == "\x15":                                   # Ctrl-U: all of it
                    self.typed = ""
                elif c == "\x17":                                   # Ctrl-W: its last word
                    self.typed = re.sub(r"\S+\s*$", "", self.typed)
                elif c.isprintable():
                    self.typed += c
                if not self.closed:
                    self._draw()
            if line is not None:
                yield line

    def _until_the_end(self, back: Callable[[], None]) -> None:
        self._back = back
        atexit.register(self._restore)

    def _restore(self) -> None:
        back, self._back = self._back, None
        if back is not None:
            try:
                back()
            except (OSError, ValueError, *([termios.error] if termios else [])):    # the terminal is gone
                pass

    def close(self) -> None:
        """The run is over: the bottom line goes, so what is written next starts on a clean line, and the terminal takes
        its keys as before."""
        with self._lock:
            self.still(False)
            self.closed = True
            if self.drawn:
                self._write(CLEAR)
                self.drawn = False
            self._restore()


class View:
    """What a run shows as it goes, and what is typed back to it. Each view shows its own part of this; this one,
    nothing."""

    def traced(self, line: str, passing: bool = False) -> None:
        """A line of the trace."""

    def heard(self, text: str, final: bool = True) -> None:
        """The user's words so far, then as they finished them ("" when there turned out to be none)."""

    def step(self, text: str, done: bool = True) -> None:
        """A step Kalino took, or tried."""

    def said(self, text: str) -> None:
        """Words of Kalino's to the user."""

    def note(self, text: str) -> None:
        """Something the user should know that is nobody's words (the microphone broke)."""

    def state(self, text: str, unsaid: bool = False) -> None:
        """How things stand now; `unsaid`: Kalino has stopped, and none of its words said so."""

    def still(self, on: bool) -> None:
        """Whether the screen is being watched for what a step changes on it: a view that is on the screen keeps as it
        is meanwhile, else each step would look as if the screen had moved on by itself, and be planned from again."""

    def lines(self, own_keys: Callable[[], bool]) -> Iterator[str]:
        """What is typed, a line at a time; not the keys that come while own_keys(): Kalino presses those itself."""
        return iter(())

    def close(self) -> None:
        """The run is over."""


class Timeline(View):
    """The trace as it is written, every line of it, to develop with. `echo` takes a line; a Terminal also those that
    pass, and gives what is typed."""

    def __init__(self, echo: Callable[[str], None] | None = None):
        self.echo = echo or Terminal()

    def traced(self, line: str, passing: bool = False) -> None:
        if not passing:
            self.echo(line)
        elif isinstance(self.echo, Terminal):
            self.echo.passing(line)

    def still(self, on: bool) -> None:
        if isinstance(self.echo, Terminal):
            self.echo.still(on)

    def lines(self, own_keys: Callable[[], bool]) -> Iterator[str]:
        return self.echo.lines(own_keys) if isinstance(self.echo, Terminal) else iter(())

    def close(self) -> None:
        if isinstance(self.echo, Terminal):
            self.echo.close()


class Conversation(View):
    """What the user needs and no more. The bottom line is always there: the words being heard, else how things stand.
    Where there is no bottom line (a pipe, a file), a stop that was not said in words is a line of its own. The words
    of a model that reads other people's pages come through here: a control character in them reaches no terminal."""

    def __init__(self, terminal: Terminal | None = None):
        self.terminal = terminal or Terminal()
        self.words = ""                   # the user's words while they are being heard
        self.now = ""                     # how things stand
        self.unsaid = False               # that is a stop nobody has said in words
        self._lock = threading.RLock()

    def _stays(self, text: str, mark: str = "", style: str = "") -> None:
        """A line that stays, `mark` in this style before it and its further rows under where it begins. How things
        stood is over with it: the bottom line waits for how they stand now."""
        with self._lock:
            if self.terminal.closed:              # a step that ends once the run is over is shown to nobody
                return
            tty, under = self.terminal.tty, INDENT + " " * (len(mark) + 1 if mark else 0)
            lines = _CONTROL.sub(" ", text).split("\n")
            if tty:
                lines = [part for line in lines for part in wrapped(line, self.terminal.columns - len(under) - 1)]
            first = INDENT + (paint(style, mark, tty) if style else mark) + " " if mark else INDENT
            self.terminal("\n".join((under if i else first) + line for i, line in enumerate(lines)))
            self.now = ""
            self._bottom()

    def _bottom(self) -> None:
        shown = tr("You: {text}", text=self.words) if self.words else self.now
        if shown or self.terminal.drawn:
            self.terminal.passing(INDENT + _CONTROL.sub(" ", shown) if shown else "", dim=not self.words)

    def heard(self, text: str, final: bool = True) -> None:
        self.still(False)                 # new words void what is being watched
        with self._lock:
            self.words = "" if final else text
            if final and text:
                self._stays(tr("You: {text}", text=text))
            else:
                self._bottom()

    def step(self, text: str, done: bool = True) -> None:
        if done:
            self._stays(text, TICK, ACCENT)
        else:
            self._stays(tr("{step}: it did not work", step=text), CROSS)

    def said(self, text: str) -> None:
        self._stays(tr("Kalino: {line}", line=text))

    def note(self, text: str) -> None:
        self._stays(text)

    def state(self, text: str, unsaid: bool = False) -> None:
        with self._lock:
            if text == self.now:
                return
            told, self.unsaid, self.now = self.unsaid, unsaid, text
            if not self.terminal.tty:
                if unsaid and not told:
                    self._stays(text)
                    self.now = text
            elif not self.words:
                self._bottom()

    def still(self, on: bool) -> None:
        self.terminal.still(on)

    def lines(self, own_keys: Callable[[], bool]) -> Iterator[str]:
        return self.terminal.lines(own_keys)

    def close(self) -> None:
        self.terminal.close()
