"""A watcher beside the planner: after each action a System One model (a OneJev model on this machine, see
models.systemone) reads what the user asked for, the steps taken so far and the screen before and after the
latest of them, and gives one probability for each question in QUESTIONS. It only watches; what it says goes in
the run's trace, beside what the planner did.
"""
from __future__ import annotations

import time
from dataclasses import dataclass

from ..base.lexicon import caption
from ..base.protocol import Record
from ..models.systemone import SystemOne

QUESTIONS = {
    "round": {"type": "noul",
              "instructions": "The assistant keeps repeating the same steps without getting anywhere."},
    "on": {"type": "noul",
           "instructions": "The assistant's latest step brought it closer to what the user asked for."},
    "done": {"type": "noul", "instructions": "What the user asked for is finished on the screen now."},
}
STEPS_SHOWN = 8                  # the latest steps the watcher reads, oldest first


@dataclass(frozen=True)
class Seen:
    answers: dict[str, float]    # question -> probability
    seconds: float               # how long the question took


def step_line(r: Record) -> str:
    """A step as the watcher reads it: the step in a few words, and what became of it when it did not go through."""
    a = r.action
    words = caption(a.kind, a.target, a.args, "")
    return words if r.status == "done" else f"{words} ({r.status}{': ' + r.reason if r.reason else ''})"


def look(client: SystemOne, request: str, history: tuple[Record, ...], now: str, before: str = "") -> Seen:
    """The answers about the screen `now` (a data URL) after the steps in `history`; `before` is the screen the
    latest step was planned from, when there is one."""
    steps = [step_line(r) for r in history[-STEPS_SHOWN:]]
    state = {"user request": request or "(none yet)",
             "steps so far, oldest first": "\n".join(f"{i}. {s}" for i, s in enumerate(steps, 1)) or "(none yet)"}
    media = []
    if before:
        state["screen before the latest step"] = "<image:1>"
        media.append({"type": "image", "data": before})
    state["screen now"] = f"<image:{len(media) + 1}>"
    media.append({"type": "image", "data": now})
    t = time.perf_counter()
    reply = client.ask(state, QUESTIONS, media)
    return Seen({k: float(v["noul"]) for k, v in reply["answers"].items()}, time.perf_counter() - t)


def seen_line(step: int, seen: Seen) -> str:
    """The trace's line for what the watcher said after step `step`."""
    said = " ".join(f"{k} {seen.answers[k]:.2f}" for k in QUESTIONS if k in seen.answers)
    return f"watch after step {step}: {said} ({seen.seconds:.2f}s)"
