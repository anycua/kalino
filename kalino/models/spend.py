"""What a priced API costs, and a ledger that stops paid calls at the sum approved for them.

A call is priced from the usage its reply reports, at the model's prices below. The ledger keeps the sum spent in a
file that every process naming it shares (a run of many tasks is many processes), and refuses a call once the sum
reaches the cap. The cap is 0 unless one is given: a paid call needs a sum approved for it. A model with no prices
here cannot be counted, so it is refused too.
"""
from __future__ import annotations

import fcntl
import json
import math
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path


@dataclass(frozen=True)
class Prices:
    """US dollars per million tokens."""
    input: float
    output: float
    cache_write: float               # writes to the 5-minute prompt cache
    cache_read: float
    over: int = 0                    # a request whose prompt is over this many tokens pays `long` (0: never)
    long: Prices | None = None


# platform.claude.com/docs/en/about-claude/pricing, read 2026-12-17. A Claude Haiku 5.5 request's prompt counts
# all its input tokens, cache reads and writes included; one over 100,000 pays the higher prices throughout.
PRICES = {
    "claude-haiku-5-5": Prices(0.10, 0.50, 0.125, 0.01, over=100_000, long=Prices(0.50, 2.50, 0.625, 0.05)),
    # The same page, read 2026-12-19: one price across the whole 1M context for these.
    "claude-sonnet-5-5": Prices(2.00, 10.00, 2.50, 0.10),
    "claude-opus-5-5": Prices(4.00, 20.00, 5.00, 0.20),
    "claude-fable-5-2": Prices(8.00, 40.00, 10.00, 0.20),
    # api-docs.deepseek.com/quick_start/pricing, read 2026-12-19: the peak-hour prices (off-peak is half).
    "deepseek-flash": Prices(0.30, 1.20, 0.0, 0.006),
    # aistudio.google.com/docs/pricing, read 2026-12-19, paid tier. Gemini 3.8 and 3.6 Flash at the list prices that
    # take over from the half-price introductory ones on 2027-01-01: counted high rather than low.
    "gemini-3.8-flash": Prices(1.50, 7.50, 0.0, 0.15),
    "gemini-3.6-flash": Prices(1.50, 7.50, 0.0, 0.15),
    "gemini-3-flash-preview": Prices(0.50, 3.00, 0.0, 0.05),
    "gemini-3.5-flash-lite": Prices(0.30, 2.50, 0.0, 0.03),
    "gemini-3.1-flash-lite": Prices(0.25, 1.50, 0.0, 0.025),
    # developers.openai.com/api/docs/pricing, read 2026-12-19, standard tier (gpt-5.4 and gpt-5.5 under 272K tokens
    # of context; a step's prompt stays far under it). Cached input is the cache read; writing costs nothing extra.
    "gpt-5.6-luna": Prices(0.20, 1.20, 0.0, 0.02),
    "gpt-5.6-terra": Prices(2.00, 12.00, 0.0, 0.20),
    "gpt-5.6-sol": Prices(5.00, 30.00, 0.0, 0.50),
    "gpt-5.5": Prices(5.00, 30.00, 0.0, 0.50),
    "gpt-5.4": Prices(2.50, 15.00, 0.0, 0.25),
    "gpt-5.4-mini": Prices(0.75, 4.50, 0.0, 0.075),
    "gpt-5.4-nano": Prices(0.20, 1.25, 0.0, 0.02),
}


def priced(model: str) -> bool:
    return model in PRICES


def cost(model: str, input_tokens: int, output_tokens: int, cache_write: int = 0, cache_read: int = 0,
         prices: Prices | None = None) -> float:
    """US dollars for one request, from the usage its reply reports, at `prices` (the model's here when not given)."""
    p = prices or PRICES[model]
    if p.over and p.long is not None and input_tokens + cache_write + cache_read > p.over:
        p = p.long
    return (input_tokens * p.input + output_tokens * p.output + cache_write * p.cache_write
            + cache_read * p.cache_read) / 1e6


class SpendCapReached(RuntimeError):
    """The sum approved for paid calls is spent: no more calls."""


class Unpriced(SpendCapReached):
    """A paid model with no prices here: its calls could not be counted against the cap, so none is made."""

    def __init__(self, model: str):
        super().__init__(f"no prices for {model}: its calls cannot be counted against the cap")
        self.model = model


def priced_like(model: str) -> list[str]:
    """The models with prices here from the same maker as `model` (the part of its name before the first dash)."""
    return [m for m in PRICES if m.split("-")[0] == model.split("-")[0]]


def cap_of(given: str | float) -> float:
    """A spending cap as the user wrote it ("5", "$2.50"): US dollars, a finite sum of 0 or more; ValueError for
    anything else (a cap of nan or inf would never stop a call)."""
    text = str(given).strip().removeprefix("$").strip()
    try:
        cap = float(text)
    except ValueError:
        raise ValueError(f"not a sum in US dollars: {given!r}") from None
    if not math.isfinite(cap) or cap < 0:
        raise ValueError(f"not a sum in US dollars: {given!r}")
    return cap


HEADROOM = 1.5   # a call may cost this many times the dearest of its model so far (Ledger.check)


@dataclass
class Ledger:
    path: Path                       # the shared file: {"spent": dollars, "calls": n, "models": {model: dollars}}
    cap: float = 0.0                 # US dollars approved; 0 refuses every paid call
    prices: Prices | None = None     # one price for every model (an API whose prices the user wrote down); else PRICES
    _held: float = field(default=0.0, init=False, repr=False)     # what the calls under way here may still cost
    _dearest: dict = field(default_factory=dict, init=False, repr=False)   # model -> its dearest call so far
    _lock: threading.Lock = field(default_factory=threading.Lock, init=False, repr=False)

    def spent(self) -> float:
        return self._locked(lambda d: d["spent"], write=False)

    def cost(self, model: str, input_tokens: int, output_tokens: int, cache_write: int = 0,
             cache_read: int = 0) -> float:
        """What one request cost, at this ledger's prices."""
        return cost(model, input_tokens, output_tokens, cache_write, cache_read, self.prices)

    def check(self, model: str) -> float:
        """Before a call: refuse it when the model cannot be priced, when the cap is reached, or when what is spent,
        what the calls under way may still cost and what this one may cost would pass it (calls made at once, each
        let through on what was spent alone, went past it together). A call may cost half as much again as the
        model's dearest so far (a conversation grows a little each step), a twentieth of the cap before its first.
        Returns what it holds back for the call: give it to add once the call is counted, or to release when it
        fails."""
        if self.prices is None and not priced(model):
            raise Unpriced(model)
        with self._lock:
            spent = self.spent()
            may = HEADROOM * self._dearest[model] if model in self._dearest else self.cap / 20
            if not spent < self.cap:     # a cap that is no number refuses too
                raise SpendCapReached(f"spent ${spent:.4f} of the ${self.cap:.2f} approved")
            if spent + self._held + may > self.cap:
                raise SpendCapReached(f"spent ${spent:.4f} of the ${self.cap:.2f} approved, and the next call may cost "
                                      f"${may:.4f}" + (f" with ${self._held:.4f} more under way" if self._held else ""))
            self._held += may
            return may

    def release(self, held: float) -> None:
        """A call that check let through did not go through: what it held back is free again."""
        with self._lock:
            self._held = max(0.0, self._held - held)

    def add(self, model: str, dollars: float, held: float = 0.0) -> float:
        """After a call: count what it cost (and free what check held back for it); the sum spent so far."""
        with self._lock:
            self._held = max(0.0, self._held - held)
            self._dearest[model] = max(self._dearest.get(model, 0.0), dollars)

        def put(d: dict) -> float:
            d["spent"] += dollars
            d["calls"] += 1
            d["models"][model] = d["models"].get(model, 0.0) + dollars
            d["updated"] = time.strftime("%Y-%m-%d %H:%M:%S")
            return d["spent"]
        return self._locked(put, write=True)

    def _locked(self, fn, write: bool):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with open(self.path.with_name(self.path.name + ".lock"), "a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            data = (json.loads(self.path.read_text()) if self.path.exists()
                    else {"spent": 0.0, "calls": 0, "models": {}})
            out = fn(data)
            if write:
                tmp = self.path.with_name(self.path.name + ".tmp")
                tmp.write_text(json.dumps(data, indent=1))
                tmp.replace(self.path)
            return out
