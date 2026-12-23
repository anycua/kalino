"""Hosted models behind an OpenAI-style Chat Completions API (DeepSeek, Gemini, OpenAI with an API key), spoken to the
way the Responses API is spoken to: ChatClient.send takes and gives the Responses API's items, so the one planner
written for them (planner.chatgpt) drives these too.

Items go out as chat messages: a user message's words and pictures as text and image_url parts, each call's output as
a tool message, and a reply as the assistant message it came as, kept whole (DeepSeek's reasoning_content, Gemini's
thought signatures in extra_content go back with it, as both ask). A reply comes back as that message and, read from
it, the items the planner reads: its words as a message, its reasoning as a reasoning summary, each tool call as a
function_call. An effort level a model turns down gives way to the nearest one its refusal names; a request field a
provider turns down (reasoning_effort) is left out after the first refusal. An API that switches thinking on and off
with a field of its own (SWITCHED: DeepSeek's thinking) is told which, the least effort (LEAST) being off. These APIs
summarize nothing themselves: compact() asks the model for a summary of the conversation, which then goes first in the
requests after it as a user message.
"""
from __future__ import annotations

import json
import threading
import time
from collections.abc import Iterable
from dataclasses import dataclass, field
from typing import Callable

from . import api
from .reply import CUT_SHORT, LEAST, Dropped, Reply, account_error, effort_instead
from .spend import Ledger, counted

# Each OpenAI-style API: its address and the model to start with ("" when the user picks one from the list it serves).
APIS = {
    "deepseek": ("https://api.deepseek.com", "deepseek-flash"),
    "gemini": ("https://generativelanguage.googleapis.com/v1beta/openai/", "gemini-3.8-flash"),
    "openai": ("https://api.openai.com/v1", ""),
}
# The APIs that switch thinking on and off with a field of their own, as DeepSeek's documents it (api-docs.deepseek.com,
# create-chat-completion): "thinking": {"type": "enabled"} or {"type": "disabled"}, which goes before reasoning_effort.
# Without it, DeepSeek reads the least effort a planner asks for as low, and thinks.
SWITCHED = ("deepseek",)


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


def _join(message: dict, delta: dict, grew: Callable[[str, str], None] | None) -> None:
    """A piece of a streamed reply put onto the message it is a piece of."""
    tell = grew or (lambda kind, piece: None)
    for key, piece in delta.items():
        if key == "tool_calls":
            calls = message.setdefault("tool_calls", [])
            for p in piece or []:
                i = p.get("index")                    # some give each call whole and leave its place out
                if i is None:
                    i = len(calls) if p.get("id") or not calls else len(calls) - 1
                while len(calls) <= i:
                    calls.append({"type": "function", "function": {"name": "", "arguments": ""}})
                call, fn = calls[i], p.get("function") or {}
                call.update({k: v for k, v in p.items() if k not in ("index", "function") and v})
                if fn.get("name") and not call["function"]["name"]:
                    call["function"]["name"] = fn["name"]
                    tell("tool", fn["name"])
                if fn.get("arguments"):
                    call["function"]["arguments"] += fn["arguments"]
                    tell("call", fn["arguments"])
        elif isinstance(piece, str) and key != "role":
            message[key] = message.get(key, "") + piece
            if key == "content" and piece:
                tell("text", piece)
        elif piece is not None:
            message[key] = piece


def whole(chunks: Iterable[dict], began: float, grew: Callable[[str, str], None] | None = None,
          stop: threading.Event | None = None) -> tuple[dict, float]:
    """A streamed reply as it would come in one piece, and the seconds until its first. One that ends without saying
    why raises: what came of a reply cut off is never taken for the reply. `grew`: see reply.Client; once `stop` is set
    the rest is not read (Dropped)."""
    message: dict = {"role": "assistant"}
    choice: dict = {"message": message, "finish_reason": None}
    out: dict = {"choices": [choice]}
    first = 0.0
    for chunk in chunks:
        if stop is not None and stop.is_set():
            raise Dropped("given up while its reply was coming")
        if chunk.get("error"):
            raise api.APIError(200, json.dumps(chunk))
        first = first or time.monotonic() - began
        out.update({k: chunk[k] for k in ("id", "model", "usage") if chunk.get(k)})
        for c in (chunk.get("choices") or [])[:1]:
            choice["finish_reason"] = c.get("finish_reason") or choice["finish_reason"]
            _join(message, c.get("delta") or {}, grew)
    if not choice["finish_reason"]:
        raise ConnectionError("the reply was cut off before it ended")
    return out, first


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
    ledger: Ledger | None = None     # counts each call against the cap (models.spend); None for a server that is free
                                     # or bills the user itself
    timeout: float = 120.0
    streams: bool = False            # the reply comes in pieces, told as they come, and given up it is cut off
    switch: bool = False             # the API switches thinking with a field of its own (an API in SWITCHED)
    without: set = field(default_factory=set)       # request fields the provider turned down once
    efforts: dict = field(default_factory=dict)     # an effort the model turned down -> the one it takes instead

    def _headers(self) -> dict:
        """The key, when there is one: a server that asks for none (one of the user's own, an API defined without
        one) is sent no key at all."""
        return {"Authorization": "Bearer " + self.key} if self.key else {}

    def models(self) -> list[str]:
        got = api.get(self.url.rstrip("/") + "/models", self._headers(), self.timeout)
        return sorted(str(m.get("id", "")).removeprefix("models/") for m in got.get("data") or [] if m.get("id"))

    def connect(self) -> None:
        api.connect(self.url)

    def send(self, *, instructions: str, items: list[dict], tools: list[dict], effort: str,
             stop: threading.Event | None = None, grew: Callable[[str, str], None] | None = None) -> Reply:
        """One request; raises SpendCapReached before it when the cap is spent, or the model has no prices to count it
        by. `stop` and `grew`: see reply.Client. They need a reply that comes in pieces (streams), and one that is paid
        for is read to its end all the same: what it cost comes last."""
        asked = {"model": self.model, "messages": messages(instructions, items), "tools": chat_tools(tools)}
        try:
            with counted(self.ledger, self.model) as call:
                resp, took, first = self._ask(asked, effort, grew, stop if self.ledger is None else None)
                u = resp.get("usage") or {}
                cached = (u.get("prompt_tokens_details") or {}).get("cached_tokens") or 0
                cached = cached or u.get("prompt_cache_hit_tokens") or 0                       # DeepSeek's own
                prompt = u.get("prompt_tokens") or 0
                # Some count what the model thought in the total alone; it is paid for as output all the same.
                out = max(u.get("completion_tokens") or 0, (u.get("total_tokens") or 0) - prompt)
                call.used(prompt - cached, out, 0, cached)
        except api.APIError as e:
            raise account_error(e.status, e.code, str(e)) or e     # 401, 402, 403, 429 ...: the account's, or passing
        choice = (resp.get("choices") or [{}])[0]
        ended = choice.get("finish_reason") or ""
        return Reply(reply_items(_clean(choice.get("message") or {})),
                     "max_output_tokens" if ended == "length" else ended, prompt - cached, 0, cached, out, call.cost,
                     took, first, resp.get("id") or "", resp.get("model") or "")

    def _ask(self, asked: dict, effort: str, grew: Callable[[str, str], None] | None,
             stop: threading.Event | None) -> tuple[dict, float, float]:
        """The API's answer, the seconds it took and those until it began. An effort level the model does not take gives
        way to the nearest one it names, and one it names none for is left out from then on; an API that turns down
        replies in pieces is asked for them whole. An API that switches thinking (`switch`) is told to think but for the
        least effort, and asked for none then."""
        url = self.url.rstrip("/") + "/chat/completions"
        thinks = effort != LEAST
        for left in (3, 2, 1, 0):
            kw = dict(asked)
            if self.switch:
                kw["thinking"] = {"type": "enabled" if thinks else "disabled"}
            if effort and (thinks or not self.switch) and "reasoning_effort" not in self.without:
                kw["reasoning_effort"] = self.efforts.get(effort, effort)
            t0 = time.monotonic()
            try:
                if self.streams:
                    kw.update(stream=True, stream_options={"include_usage": True})
                    with api.Stream(url, kw, self._headers(), self.timeout) as stream:
                        resp, first = stream.whole(), 0.0            # one that takes no notice of `stream`
                        if resp is None:
                            resp, first = whole(stream, t0, grew, stop)
                else:
                    resp, first = api.post(url, kw, self._headers(), self.timeout), 0.0
                took = time.monotonic() - t0
                return resp, took, first or took
            except api.APIError as e:
                if left and e.status == 400 and self.streams and "stream" in e.text.lower():
                    self.streams = False
                    continue
                if not left or e.status != 400 or "reasoning_effort" not in kw:
                    raise
                instead = effort_instead(e.text, kw["reasoning_effort"])
                if instead and instead != kw["reasoning_effort"]:
                    self.efforts[effort] = instead
                elif "reasoning" in e.text.lower():
                    self.without.add("reasoning_effort")
                else:
                    raise
        raise AssertionError("unreachable")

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
