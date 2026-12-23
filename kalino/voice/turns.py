"""An open microphone cut into turns. An endpointer waits for speech, a fresh one every FORGET seconds of silence; from
the first window of speech a turn is under way, and the recognizer hears it from PREROLL seconds before that; it is
over when the endpointer says the user has finished, or after LONGEST seconds. A lull in it is told as soon as it is one,
well before the turn can be over: the words so far may be all of them, and what they ask for can be thought about
meanwhile. The next turn is listened for from the piece of audio after the one that ended it. kalino-hear cuts the
microphone by the same rule (crates/voice/src/turns.rs; a test feeds both the same audio)."""
from __future__ import annotations

from dataclasses import dataclass
from typing import Callable, NamedTuple

from .endpoint import QUIET, SR, Endpointer

PREROLL = 0.48       # seconds of audio before the first sound that go to the recognizer with it
LONGEST = 30.0       # a turn is over after this much audio whatever the endpointer says
FORGET = 10.0        # silence kept while waiting for speech, at most


@dataclass(frozen=True)
class Began:
    """Someone began to speak. Times are in seconds of the microphone's audio."""
    at: float                # the end of the first window with speech in it
    now: float               # the audio so far
    audio: bytes             # what the recognizer hears first: the last PREROLL seconds


@dataclass(frozen=True)
class Over:
    """The turn is over."""
    at: float                # the end of the window that ended it (the audio so far when no window did)
    now: float
    speech_end: float        # the end of the last window with speech in it
    endpointed: bool         # the endpointer ended it: it was not cut at LONGEST, nor by the microphone's end
    windows: list[dict]      # the endpointer's log


class Brought(NamedTuple):
    """What a piece of audio brought: the turn that began in it, whether the user fell silent (True) or spoke on after
    that (False), the turn that was over with it."""
    began: Began | None = None
    lull: bool | None = None
    over: Over | None = None


def _bytes(seconds: float) -> int:
    return int(seconds * SR) * 2


class Turns:
    """Feed it the microphone's audio as it comes; `fresh` makes the endpointer that listens for the next turn."""

    def __init__(self, fresh: Callable[[], Endpointer]):
        self.fresh = fresh
        self.heard = 0                           # bytes of audio so far
        self._next()

    def feed(self, piece: bytes) -> Brought:
        """The next piece of little-endian 16-bit samples."""
        self.heard += len(piece)
        ended, began = self.e.feed(piece), None
        if self.began is None:
            if not self.e.armed:
                if len(self.e.audio) > _bytes(FORGET):
                    self._next(self._last())
                return Brought()
            self.began = self.heard
            began = Began(self._spoken()[0], self._at(self.heard), self._last())
        if ended or self.heard - self.began >= _bytes(LONGEST):
            return Brought(began, over=self._over(ended))
        return Brought(began, self._lulled())

    def _lulled(self) -> bool | None:
        """Whether the user has just fallen silent or spoken on, as Brought tells it."""
        was, self.lull = self.lull, len(self._spoken()) if self.e.lull else 0
        return None if was == self.lull else self.lull > 0

    def end(self) -> Over | None:
        """The microphone has ended: the turn under way, if there is one, is over."""
        return None if self.began is None else self._over(False)

    @staticmethod
    def _at(n: int) -> float:
        return round(n / 2 / SR, 3)

    def _spoken(self) -> list[float]:
        """The ends of the windows with speech in them, in the microphone's time."""
        return [round(self.start / 2 / SR + w["t"], 3) for w in self.e.log if w["speech"] >= QUIET]

    def _last(self) -> bytes:
        """The last PREROLL seconds since the turn before."""
        return (self.before + bytes(self.e.audio))[-_bytes(PREROLL):]

    def _over(self, endpointed: bool) -> Over:
        now = self._at(self.heard)
        at = round(self.start / 2 / SR + self.e.log[-1]["t"], 3) if endpointed else now
        over = Over(at, now, self._spoken()[-1], endpointed, self.e.log)
        self._next()
        return over

    def _next(self, before: bytes = b"") -> None:
        """Listen for the next turn; `before`, the end of the silence just forgotten."""
        self.e, self.before, self.start, self.began = self.fresh(), before, self.heard, None
        self.lull = 0                            # windows with speech in the turn when the lull under way began; 0: none
