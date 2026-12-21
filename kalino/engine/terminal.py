"""The run's lines in the terminal. A line that stays (the user's finished words, a step taken, the assistant's words,
what went wrong) goes on a line of its own. A line that passes (words still being heard, a plan asked for and dropped,
a look at the screen) is the bottom line, rewritten in place by the next one, and gone once a line that stays comes:
one sentence of the user's is one line, however many times it was heard and planned from. Written elsewhere than a
terminal (a pipe, a file), only the lines that stay are."""
from __future__ import annotations

import shutil
import sys
import threading
import unicodedata
from typing import TextIO

HEAD = 22                 # characters a line keeps from its start when cut: its time and who it is from


def cells(text: str) -> int:
    """How many terminal cells the text takes: two for a wide character (Chinese, Japanese, Korean), none for a
    combining mark."""
    return sum(0 if unicodedata.combining(c) else 2 if unicodedata.east_asian_width(c) in "WF" else 1 for c in text)


def fitted(line: str, room: int) -> str:
    """The line on one terminal line `room` cells wide: as it is when it fits, else its start (HEAD) and as much of
    its end as fits after an ellipsis, the latest words of a sentence still being heard."""
    line = " ".join(line.split("\n"))
    if cells(line) <= room:
        return line
    head = line[:HEAD] + "…"
    left = room - cells(head)
    tail = ""
    for c in reversed(line[HEAD:]):
        if cells(c + tail) > left:
            break
        tail = c + tail
    return head + tail


class Terminal:
    """Writes a run's lines (see the module): call it with a line that stays, passing() with one that passes."""

    def __init__(self, out: TextIO | None = None):
        self.out = out or sys.stdout
        self.tty = self.out.isatty()
        self.bottom = False               # a passing line is on the bottom line now
        self._lock = threading.Lock()

    def __call__(self, line: str) -> None:
        with self._lock:
            self.out.write(("\r\x1b[2K" if self.bottom else "") + line + "\n")
            self.bottom = False
            self.out.flush()

    def passing(self, line: str) -> None:
        if not self.tty:
            return
        with self._lock:
            self.out.write("\r\x1b[2K" + fitted(line, shutil.get_terminal_size().columns - 1))
            self.bottom = True
            self.out.flush()

    def close(self) -> None:
        """The run is over: the passing line goes, so what is written next starts on a clean line."""
        with self._lock:
            if self.bottom:
                self.out.write("\r\x1b[2K")
                self.bottom = False
                self.out.flush()
