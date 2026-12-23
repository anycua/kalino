"""What a priced API costs, and a ledger that stops paid calls at the sum approved for them.

A call is priced from the usage its reply reports, at the model's prices below. The ledger keeps the sum spent in a
file that every process naming it shares (a run of many tasks is many processes), and refuses a call once the sum
reaches the cap. The cap is 0 unless one is given: a paid call needs a sum approved for it. A model with no prices
here cannot be counted, so it is refused too, and so is every call while the file cannot be read or written.

What a call may cost is set aside in the file before it is made, and corrected once it is over (counted). So calls
under way at once, in one process or several, cannot pass the cap together, and one whose end is never heard (the
process killed, the reply cut off) has been counted.
"""
from __future__ import annotations

import json
import math
import secrets
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager, suppress
from dataclasses import dataclass
from pathlib import Path

from ..base import locks, places
from ..base.lang import tr
from .api import APIError, Unreached, Unsendable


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


def user_prices() -> tuple[dict[str, Prices], list[str]]:
    """The prices the user wrote in places.PRICES_FILE ({model: {"input": 1.25, "output": 10.0, "cache_read": 0.125,
    "cache_write": 1.25}}, US dollars per million tokens), and a line for each thing wrong in it. The file is read
    each time (it is tiny), so a price added while Kalino runs counts from the next request. `input` and `output` are
    needed; a cache price left out counts at the input price (high rather than low). An entry that is wrong is left
    out, so that model stays unpriced."""
    path = places.PRICES_FILE
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return {}, []
    except (OSError, UnicodeDecodeError) as e:
        return {}, [tr("Cannot read {file}: {error}", file=path, error=e)]
    try:
        data = json.loads(text)
    except ValueError as e:
        return {}, [tr("{file} is not JSON: {error}", file=path, error=e)]
    if not isinstance(data, dict):
        return {}, [tr("{file} should hold an object of model names with their prices", file=path)]
    found, problems = {}, []
    for model, entry in data.items():
        try:
            found[model] = prices_from(entry)
        except ValueError as e:
            problems.append(tr("{file}: the prices of {model}: {why}", file=path, model=model, why=e))
    return found, problems


def prices_from(entry) -> Prices:
    """Prices as the user writes them, in the price file or for an API of their own in the settings file:
    {"input": 1.25, "output": 10.0, "cache_read": 0.125, "cache_write": 1.5}, US dollars per million tokens. `input`
    and `output` are needed; a cache price left out counts at the input price (high rather than low). ValueError, in
    words, for anything else."""
    if not isinstance(entry, dict):
        raise ValueError(tr("it should be an object with input and output"))
    got = {}
    for key in ("input", "output", "cache_read", "cache_write"):
        if key not in entry and key in ("cache_read", "cache_write"):
            continue
        value = entry.get(key)
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            raise ValueError(tr("{key} is missing or not a number", key=key))
        try:
            value = float(value)
        except OverflowError:                # an integer too long for a float, which json reads as it is written
            value = math.inf
        if not math.isfinite(value) or value < 0:
            raise ValueError(tr("{key} should be a number of 0 or more", key=key))
        got[key] = value
    return Prices(got["input"], got["output"], got.get("cache_write", got["input"]),
                  got.get("cache_read", got["input"]))


def price_table() -> dict[str, Prices]:
    """Every model with prices: the built-in PRICES, added to and overridden by the user's file."""
    return {**PRICES, **user_prices()[0]}


def priced(model: str) -> bool:
    return model in price_table()


def cost(model: str, input_tokens: int, output_tokens: int, cache_write: int = 0, cache_read: int = 0,
         prices: Prices | None = None) -> float:
    """US dollars for one request, from the usage its reply reports, at `prices` (the model's in price_table when not
    given)."""
    p = prices or price_table()[model]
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


class Uncounted(SpendCapReached):
    """The ledger's file cannot be read or written: a call could not be counted against the cap, so none is made."""

    def __init__(self, path: Path, why: Exception):
        super().__init__(f"the spending cannot be counted in {path}: {why}")
        self.path, self.why = path, why


def priced_like(model: str) -> list[str]:
    """The models with prices here from the same maker as `model` (the part of its name before the first dash)."""
    return [m for m in price_table() if m.split("-")[0] == model.split("-")[0]]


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


@dataclass(frozen=True)
class Held:
    """What is set aside in the ledger's file for one call, under this id, until the call is over."""
    id: str
    model: str
    dollars: float


@dataclass
class Ledger:
    """The file: {"spent": dollars, "calls": n, "models": {model: dollars}, "dearest": {model: the dearest call's
    dollars}, "held": {id: [model, dollars] of each call whose end has not been heard}}."""
    path: Path
    cap: float = 0.0                 # US dollars approved; 0 refuses every paid call
    prices: Prices | None = None     # one price for every model (an API whose prices the user wrote down); else PRICES

    def spent(self) -> float:
        """The sum spent, each call under way (or never heard of again) at what was set aside for it."""
        return self._file(_total, write=False)

    def cost(self, model: str, input_tokens: int, output_tokens: int, cache_write: int = 0,
             cache_read: int = 0) -> float:
        """What one request cost, at this ledger's prices."""
        return cost(model, input_tokens, output_tokens, cache_write, cache_read, self.prices)

    def check(self, model: str) -> Held:
        """Before a call: refuse it when the model cannot be priced, when the cap is reached, or when what is spent
        and what this one may cost would pass it; else set that aside. A call may cost half as much again as the
        model's dearest so far (a conversation grows a little each step), a twentieth of the cap before its first.
        Give what it returns to add, keep or release once the call is over."""
        if self.prices is None and not priced(model):
            raise Unpriced(model)

        def hold(d: dict) -> Held:
            spent = _total(d)
            may = HEADROOM * d["dearest"][model] if model in d["dearest"] else self.cap / 20
            if not spent < self.cap:     # a cap that is no number refuses too
                raise SpendCapReached(f"spent ${spent:.4f} of the ${self.cap:.2f} approved")
            if spent + may > self.cap:
                raise SpendCapReached(f"spent ${spent:.4f} of the ${self.cap:.2f} approved, and the next call may cost "
                                      f"${may:.4f}")
            held = Held(secrets.token_hex(4), model, may)
            d["held"][held.id] = [model, may]
            return held
        return self._file(hold, write=True)

    def add(self, model: str, dollars: float, held: Held | None = None) -> None:
        """After a call: count what it cost, in place of what check set aside for it."""
        def put(d: dict) -> None:
            _count(d, model, dollars, held)
            d["dearest"][model] = max(d["dearest"].get(model, 0.0), dollars)
        self._file(put, write=True)

    def keep(self, held: Held) -> None:
        """A call that never said what it cost is counted at what was set aside for it."""
        self._file(lambda d: _count(d, held.model, held.dollars, held), write=True)

    def release(self, held: Held) -> None:
        """A call that cost nothing: what was set aside for it is free again."""
        self._file(lambda d: d["held"].pop(held.id, None), write=True)

    def _file(self, fn: Callable[[dict], object], write: bool):
        """`fn` on what the file holds, by one process at a time; with `write`, what it leaves there is kept. Raises
        Uncounted when the file cannot be read (not a ledger at all, too) or written."""
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            with open(self.path.with_name(self.path.name + ".lock"), "a") as lock:
                locks.hold(lock)
                d = {"spent": 0.0, "calls": 0, "models": {}, "dearest": {}, "held": {}}
                if self.path.exists():
                    kept = json.loads(self.path.read_text(encoding="utf-8"))
                    if not isinstance(kept, dict) or not isinstance(kept.get("spent"), (int, float)):
                        raise ValueError("it holds no sum spent")
                    d.update(kept)
                out = fn(d)
                if write:
                    d["updated"] = time.strftime("%Y-%m-%d %H:%M:%S")
                    tmp = self.path.with_name(self.path.name + ".tmp")
                    tmp.write_text(json.dumps(d, indent=1), encoding="utf-8")
                    tmp.replace(self.path)
                return out
        except (OSError, ValueError, TypeError, KeyError, AttributeError) as e:      # the last three: not its shape
            raise Uncounted(self.path, e) from e


def _total(d: dict) -> float:
    return d["spent"] + sum(dollars for _, dollars in d["held"].values())


def _count(d: dict, model: str, dollars: float, held: Held | None) -> None:
    if held is not None:
        d["held"].pop(held.id, None)
    d["spent"] += dollars
    d["calls"] += 1
    d["models"][model] = d["models"].get(model, 0.0) + dollars


@dataclass
class Tally:
    """What one call has told of its cost so far."""
    ledger: Ledger | None
    model: str
    cost: float = 0.0                # US dollars; once the call is over, what it was counted at
    told: bool = False

    def used(self, input_tokens: int, output_tokens: int, cache_write: int = 0, cache_read: int = 0) -> None:
        """The usage the reply reports, in all so far; a usage with no token in it says nothing."""
        if self.ledger is not None and input_tokens + output_tokens + cache_write + cache_read > 0:
            self.cost = self.ledger.cost(self.model, input_tokens, output_tokens, cache_write, cache_read)
            self.told = True


@contextmanager
def counted(ledger: Ledger | None, model: str) -> Iterator[Tally]:
    """One paid call, made in this block, counted however it ends: what it may cost is set aside first (Ledger.check,
    which refuses it at the cap), and once it is over it is counted at
    - what its usage comes to (Tally.used), or what was set aside when the reply told none;
    - nothing when the API turned it down, was never reached or the request had no address to go to, but for usage
      it had told by then;
    - what was set aside when no reply came or it was cut off, for it may be billed all the same; or the usage told by
      then, when that is more.
    With no ledger (a free server) nothing is counted."""
    tally = Tally(ledger, model)
    if ledger is None:
        yield tally
        return
    held = ledger.check(model)
    refused = False
    try:
        yield tally
    except (APIError, Unreached, Unsendable):
        refused = True
        raise
    except BaseException:
        tally.told = tally.told and tally.cost > held.dollars
        raise
    finally:
        with suppress(Uncounted):    # the file cannot be written now: what was set aside stays counted in it
            if tally.told:
                ledger.add(model, tally.cost, held)
            elif refused:
                ledger.release(held)
            else:
                tally.cost = held.dollars
                ledger.keep(held)
