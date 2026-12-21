"""Hosted models behind an OpenAI-style Chat Completions API (DeepSeek, Gemini, OpenAI with an API key), spoken to the
way the Responses API is spoken to: ChatClient.send takes and gives the Responses API's items, so the one planner
written for them (planner.chatgpt) drives these too.

Items go out as chat messages: a user message's words and pictures as text and image_url parts, each call's output as
a tool message, and a reply as the assistant message it came as, kept whole (DeepSeek's reasoning_content, Gemini's
thought signatures in extra_content go back with it, as both ask). A reply comes back as that message and, read from
it, the items the planner reads: its words as a message, its reasoning as a reasoning summary, each tool call as a
function_call. An effort level a model turns down gives way to the nearest one its refusal names; a request field a
provider turns down (reasoning_effort) is left out after the first refusal. These APIs summarize nothing themselves:
compact() asks the model for a summary of the conversation, which then goes first in the requests after it as a user
message.
"""
from __future__ import annotations

import threading
import time
from dataclasses import dataclass, field
from typing import Callable

from . import api
from .reply import CUT_SHORT, Reply, account_error, effort_instead
from .spend import Ledger

# Each OpenAI-style API: its address and the model to start with ("" when the user picks one from the list it serves).
APIS = {
    "deepseek": ("https://api.deepseek.com", "deepseek-flash"),
    "gemini": ("https://generativelanguage.googleapis.com/v1beta/openai/", "gemini-3.8-flash"),
    "openai": ("https://api.openai.com/v1", ""),
}


def _part(c: dict) -> dict:
    if c.get("type") == "input_image":
        return {"type": "image_url", "image_url": {"url": c.get("image_url", "")}}
    return {"type": "text", "text": c.get("text", "")}


def messages(instructions: str, items: list[dict]) -> list[dict]:
    """The chat messages for a request: the instructions, then the items in order."""
    out = [{"role": "system", "content": instructions}]
    for i in items:
        kind = i.get("type")
        if kind == "chat":
            out.append(i["message"])
        elif i.get("derived"):
            continue                                  # read from a chat item: it went back whole
        elif kind == "function_call_output":
            out.append({"role": "tool", "tool_call_id": i.get("call_id", ""), "content": i.get("output", "")})
        elif i.get("role") == "user":
            content = i.get("content")
            out.append({"role": "user", "content": content if isinstance(content, str) else
                        [_part(c) for c in content or []]})
    return out


SUMMARIZE = ("Summarize the conversation so far for whoever carries on with it: every request the user made, in their "
             "words; what has been done and what is left to do; what the screen showed last; anything the user asked "
             "to keep in mind. Write only the summary, without calling a function.")
SUMMARY_LEAD = "Summary of the conversation before the steps that follow:\n"


def chat_tools(tools: list[dict]) -> list[dict]:
    """The Responses API's function tools as chat tools."""
    return [{"type": "function", "function": {"name": t["name"], "description": t.get("description", ""),
                                              "parameters": t.get("parameters", {})}}
            for t in tools if t.get("type") == "function"]


def reply_items(message: dict) -> list[dict]:
    """A reply's assistant message as items: itself, to go back whole, then what the planner reads from it."""
    items: list[dict] = [{"type": "chat", "message": message}]
    thought = message.get("reasoning_content") or message.get("reasoning") or ""
    if isinstance(thought, str) and thought:
        items.append({"type": "reasoning", "summary": [{"type": "summary_text", "text": thought}], "derived": True})
    words = message.get("content") or ""
    if isinstance(words, list):
        words = "".join(c.get("text", "") for c in words if isinstance(c, dict))
    if words:
        items.append({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": words}],
                      "derived": True})
    for tc in message.get("tool_calls") or []:
        fn = tc.get("function") or {}
        items.append({"type": "function_call", "call_id": tc.get("id", ""), "name": fn.get("name", ""),
                      "arguments": fn.get("arguments") or "{}", "derived": True})
    return items


def _clean(v):
    """A reply's JSON without its null fields, as it goes back in the next request."""
    if isinstance(v, dict):
        return {k: _clean(x) for k, x in v.items() if x is not None}
    if isinstance(v, list):
        return [_clean(x) for x in v]
    return v


@dataclass
class ChatClient:
    model: str
    key: str
    url: str
    ledger: Ledger | None = None     # counts each call against the cap (models.spend); None for a free server
    timeout: float = 120.0
    without: set = field(default_factory=set)       # request fields the provider turned down once
    efforts: dict = field(default_factory=dict)     # an effort the model turned down -> the one it takes instead

    def _headers(self) -> dict:
        """The key, when there is one: a server that asks for none (one of the user's own, an API defined without
        one) is sent no key at all."""
        return {"Authorization": "Bearer " + self.key} if self.key else {}

    def models(self) -> list[str]:
        got = api.get(self.url.rstrip("/") + "/models", self._headers(), self.timeout)
        return sorted(str(m.get("id", "")).removeprefix("models/") for m in got.get("data") or [] if m.get("id"))

    def send(self, *, instructions: str, items: list[dict], tools: list[dict], effort: str,
             stop: threading.Event | None = None, grew: Callable[[str, str], None] | None = None) -> Reply:
        """One request; raises SpendCapReached before it when the cap is spent. `stop` (the request given up) and
        `grew` (told the reply as it comes) are not used: the reply comes in one piece, and is paid for whole once
        asked for."""
        counted = self.ledger is not None    # a paid API: refused before the call when the cap is spent, or when
        held = self.ledger.check(self.model) if counted else 0.0   # the model has no prices to count it by
        try:
            for _ in range(3):
                kw = {"model": self.model, "messages": messages(instructions, items), "tools": chat_tools(tools)}
                if effort and "reasoning_effort" not in self.without:
                    kw["reasoning_effort"] = self.efforts.get(effort, effort)
                t0 = time.monotonic()
                try:
                    resp = api.post(self.url.rstrip("/") + "/chat/completions", kw, self._headers(), self.timeout)
                except api.APIError as e:
                    if e.status == 400 and "reasoning_effort" in kw:
                        instead = effort_instead(e.text, kw["reasoning_effort"])
                        if instead and instead != kw["reasoning_effort"]:  # a level the model does not take: nearest
                            self.efforts[effort] = instead
                            continue
                        if "reasoning" in e.text.lower():
                            self.without.add("reasoning_effort")
                            continue
                    raise account_error(e.status, e.code, str(e)) or e     # 401, 402, 403, 429 ...: the account's,
                took = time.monotonic() - t0                                # or passing
                choice = (resp.get("choices") or [{}])[0]
                message = _clean(choice.get("message") or {})
                u = resp.get("usage") or {}
                cached = (u.get("prompt_tokens_details") or {}).get("cached_tokens") or 0
                cached = cached or u.get("prompt_cache_hit_tokens") or 0                       # DeepSeek's own
                fresh = (u.get("prompt_tokens") or 0) - cached
                out = u.get("completion_tokens") or 0
                dollars = self.ledger.cost(self.model, fresh, out, 0, cached) if counted else 0.0
                if counted:
                    self.ledger.add(self.model, dollars, held)
                stop = choice.get("finish_reason") or ""
                return Reply(reply_items(message), "max_output_tokens" if stop == "length" else stop, fresh, 0, cached,
                             out, dollars, took, took, resp.get("id") or "", resp.get("model") or "")
            raise RuntimeError("the request did not go through")
        except BaseException:
            if counted:
                self.ledger.release(held)
            raise

    def compact(self, *, instructions: str, items: list[dict], tools: list[dict],
                effort: str) -> tuple[Reply, list[dict]]:
        """A summary of a conversation (`items`, as a request carries them), written by the model: the reply, and the
        user message that takes the place of `items` in the requests after it ([] when the model wrote none, called a
        function instead, or was cut off: half a summary would lose the rest for good)."""
        ask = {"role": "user", "content": [{"type": "input_text", "text": SUMMARIZE}]}
        r = self.send(instructions=instructions, items=items + [ask], tools=tools, effort=effort)
        words = "".join(c.get("text", "") for i in r.content if i.get("type") == "message"
                        for c in i.get("content") or []).strip()
        if not words or r.stop in CUT_SHORT or any(i.get("type") == "function_call" for i in r.content):
            return r, []
        return r, [{"role": "user", "content": [{"type": "input_text", "text": SUMMARY_LEAD + words}]}]
