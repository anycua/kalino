"""A hosted model as a planner asks it, the same for every provider: what its client offers (Client), its reply to one
request with its items as they came and what it took, and what its refusals mean."""
from __future__ import annotations

import threading
from dataclasses import dataclass
from typing import Callable, Protocol

from .spend import Ledger


class Client(Protocol):
    """A hosted model's client (models.claude, models.chatgpt, models.chat). What a request holds (`asked`: the
    conversation, the tools, how to think) is each API's own."""
    model: str
    url: str                   # where it is asked; "" for its maker's own
    ledger: Ledger | None      # what its calls are counted against; None where none is paid for

    def send(self, *, stop: threading.Event | None = None, grew: Callable[[str, str], None] | None = None,
             **asked) -> Reply:
        """One request. `stop` is set once it is given up. `grew` hears the reply as it comes: "text" and a piece of
        its words, "call" and a piece of a call's arguments (JSON), after "tool" and the call's name where the API
        says it first."""

    def compact(self, **asked) -> tuple[Reply, list[dict]]:
        """A summary of the conversation a request held: the reply, and what goes first in the requests after it in
        the conversation's place ([] when no whole summary came)."""

    def connect(self) -> None:
        """Opens a connection in the background, for a request about to come."""


class Dropped(Exception):
    """The request was given up (its planner's cancel) while its reply was still coming: it was cut off."""


@dataclass
class Reply:
    content: list[dict]        # the reply's blocks or items as they came (they go back unchanged in the next request)
    stop: str                  # why it ended: end_turn, tool_use, max_tokens, refusal, completed, incomplete ...
    input_tokens: int          # prompt tokens neither read from the cache nor written to it
    cache_write: int
    cache_read: int
    output_tokens: int
    cost: float                # US dollars (0 when a subscription pays)
    seconds: float
    first: float               # seconds until the first block of the reply began
    request_id: str = ""
    model: str = ""            # the model that answered, as the API names it

    @property
    def prompt_tokens(self) -> int:
        return self.input_tokens + self.cache_write + self.cache_read


CUT_SHORT = ("length", "max_tokens", "max_output_tokens")   # a reply's stop when it ran out of tokens
EFFORTS = ("none", "minimal", "low", "medium", "high", "xhigh", "max")      # reasoning effort, least to most
# The effort a planner asks for the least thinking a model takes with (its think "off"); where an API switches thinking
# off (chat.SWITCHED), it is off.
LEAST = "minimal"


def effort_instead(refusal: str, asked: str) -> str:
    """The reasoning effort to ask for once a model has turned `asked` down, from the ones its refusal names
    ("... Supported values are: 'low', 'medium', 'high', 'xhigh', and 'max'."): for "minimal", which asks for as
    little as there is, the least of them; else the nearest one up (the most, when none is up). "" when the refusal
    names none."""
    named = refusal.partition("upported values are:")[2]
    took = [e for e in EFFORTS if f"'{e}'" in named]
    if not took or asked not in EFFORTS:
        return ""
    if asked == "minimal":
        return took[0]
    up = [e for e in took if EFFORTS.index(e) >= EFFORTS.index(asked)]
    return up[0] if up else took[-1]


class AccountError(RuntimeError):
    """The API turned the account down: `why` is "credit" (nothing left to spend) or "key" (a key it does not take).
    Asking again changes nothing, so the session stops."""

    def __init__(self, why: str, message: str):
        super().__init__(f"{why}: {message}")
        self.why = why


CREDIT_CODES = ("insufficient_quota", "credit_balance_exhausted")     # OpenAI's, on a 429
CREDIT_WORDS = ("credit balance", "insufficient balance", "no credits")  # Anthropic's 400, DeepSeek's 402, OpenAI's


def account_error(status: int, code: str, message: str) -> AccountError | None:
    """What an API's error says about the account, when it says something: 401 and 403 the key; 402, a credit code
    or words about credit, the credit. A 429 that is only too many requests at once says nothing about it."""
    if status in (401, 403):
        return AccountError("key", message)
    if status == 402 or code in CREDIT_CODES or any(w in message.lower() for w in CREDIT_WORDS):
        return AccountError("credit", message)
    return None
