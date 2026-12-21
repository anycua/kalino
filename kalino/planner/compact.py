"""Compaction: a long conversation's older steps summarized in the background, the latest ones kept word for word.

Every request carries the whole conversation, so each step costs more and takes longer than the one before (Claude
Haiku 5.5 five times as much past 100,000 prompt tokens). Once a step's prompt reaches COMPACT_AT tokens, the request
that asked for the step KEEP steps back goes to the model's own summarizer, exactly as it was sent: the summary in
front of it, if any, the steps before it, and its own user part. The summarizer runs in a thread of its own while the
work goes on. When the summary is back it takes the place of all that before the next request, and every step since
stays after it as it was. One at a time; one that gives no summary is tried again KEEP steps later, and after FAILS in
a row not again in the session (the conversation then starts anew at the next request after FRESH_AT tokens, as it
did before there were summaries).
"""
from __future__ import annotations

import threading
from dataclasses import dataclass, field, replace
from typing import Callable

MAX_STEPS = 100          # steps on one request before the planner asks whether to go on
COMPACT_AT = 40_000      # prompt tokens: a step's prompt this long starts a summary of the steps before the latest
KEEP = 6                 # steps kept word for word after the summary
FAILS = 2                # summaries in a row that gave none before the session stops asking for them
FRESH_AT = 80_000        # with no summaries: a new request after a conversation this long starts a new conversation


@dataclass
class _Job:
    cut: int                 # the step whose request was summarized: its reply and the steps after it stay
    gen: int                 # the summary that request was asked on
    head: list = field(default_factory=list)          # the new summary, as the API takes it back; [] for none
    done: threading.Event = field(default_factory=threading.Event)


@dataclass
class Compaction:
    """A planner's summary of its older steps: `head` goes first in every request, the steps after it. Its methods
    are called under the planner's lock; the summarizer runs outside it."""
    head: list = field(default_factory=list)          # the summary in front of the steps ([] for none yet)
    gen: int = 0                                      # summaries put in so far; a step remembers the one it saw
    failed: int = 0                                   # summaries in a row that gave none
    wait: int = 0                                     # steps to go before trying again after one that gave none
    _job: _Job | None = None

    @property
    def off(self) -> bool:
        return self.failed >= FAILS

    def due(self, turns: list) -> int:
        """The step to cut at if a summary should start now, after the last step joined (0 for none): its prompt
        reached COMPACT_AT tokens, none is under way, more than KEEP steps are there, and the step KEEP back was
        asked for on the summary there is now."""
        if self.wait:
            self.wait -= 1
            return 0
        if self._job is not None or self.off or not turns or turns[-1].tokens < COMPACT_AT:
            return 0
        cut = len(turns) - KEEP
        return cut if cut >= 1 and turns[cut].gen == self.gen else 0

    def start(self, cut: int, summarize: Callable[[], list]) -> None:
        """`summarize` (the request as it was sent, to the summarizer: the new head, or [] for none) in a thread."""
        job = self._job = _Job(cut, self.gen)

        def run() -> None:
            try:
                job.head = summarize() or []
            except Exception:                         # no network, a refusal, the spending cap: no summary this time
                job.head = []
            job.done.set()

        threading.Thread(target=run, name="compaction", daemon=True).start()

    def swap(self, turns: list) -> tuple[list, int]:
        """The steps with a finished summary in front of them, and how many steps it took out of the front (0 when
        none is finished): the steps up to the cut go, the cut's own user part goes (the summary has it), its reply
        and every step after it stay."""
        job = self._job
        if job is None or not job.done.is_set():
            return turns, 0
        self._job = None
        if not job.head:
            self.failed += 1
            self.wait = KEEP
            return turns, 0
        self.head, self.gen, self.failed = job.head, self.gen + 1, 0
        return [replace(turns[job.cut], user=[])] + turns[job.cut + 1:], job.cut

    def restart(self) -> None:
        """The conversation starts anew (starts_over): no summary of the old one goes in front of it, and one still
        being written is never put in."""
        self.head, self._job = [], None

    def wait_for(self, seconds: float) -> None:
        """Until the summary under way is back, at most `seconds` (tests)."""
        if self._job is not None:
            self._job.done.wait(seconds)


def starts_over(turns: list, first: int, c: Compaction) -> bool:
    """With no summaries to be had (c.off): whether the conversation starts anew for this request, a new one (its
    first utterance is not the last step's) after a conversation of FRESH_AT tokens."""
    return c.off and bool(turns) and turns[-1].heard.first != first and turns[-1].tokens >= FRESH_AT


@dataclass
class Steps:
    """The steps one request (its first utterance) has taken, however much of the conversation a summary took."""
    first: int = -1
    n: int = 0

    def add(self, first: int) -> None:
        self.n = self.n + 1 if first == self.first else 1
        self.first = first

    def of(self, first: int) -> int:
        return self.n if first == self.first else 0
