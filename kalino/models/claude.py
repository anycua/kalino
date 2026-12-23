"""Claude through Anthropic's Messages API (POST /v1/messages, streamed), every call priced and counted against a
ledger.

A request is streamed and read to its end, also when the caller no longer wants the reply: it is paid for either way,
and the usage at its end is what it cost. The reply is put together from the stream's events as the
Messages API defines them: each content block as it started, its deltas added (text, thinking, signature, a tool's
input as JSON in pieces), then the stop reason and the usage from message_delta. The prompt cache is on for the whole
request (top-level cache_control): each request writes its end to the cache, and the next one, which repeats it and
adds a turn, reads it back.

compact() asks for a summary of a conversation in place of a reply (compaction on demand): the summary comes back as a
compaction block, which then goes first in every request in place of what it summarized. Its requests, and every one
that carries the block, name the beta that has it.
"""
from __future__ import annotations

import json
import os
import threading
import time
from dataclasses import dataclass
from typing import Callable

from . import api
from .reply import Reply, account_error
from .spend import Ledger, counted

URL = "https://api.anthropic.com"
VERSION = "2026-10-21"        # the Messages API version this client speaks (the anthropic-version header)
TEXT_DELTAS = {"text_delta": "text", "thinking_delta": "thinking"}       # a delta's kind -> the block field it extends
BETA = "compact-2026-09-04"   # compaction on demand: a summary request, and a request that carries its block
SUMMARY_ROOM = 16_000         # max_tokens of a summary request: the summary, and any thinking before it


def _blocks(stream: api.Stream, began: float, grew: Callable[[str, str], None] | None = None,
            used: Callable[[dict], None] | None = None) -> tuple[dict, list[dict], float]:
    """The message (its id, model, stop_reason, usage) and its content blocks, read from the stream to its end; and
    the seconds until the first block began. A stream that ends before message_stop raises: what came of a reply cut
    off (half a click's coordinates, a yes with the rest missing) is never taken for the reply. `grew` hears the reply
    as it comes (reply.Client.send), `used` the usage each time the stream tells it: the prompt's at its start."""
    message: dict = {}
    ended = False
    blocks: dict[int, dict] = {}
    pieces: dict[int, str] = {}              # a tool's input as it comes, JSON in pieces
    first = 0.0
    for e in stream:
        kind = e.get("type")
        if kind == "message_start":
            message = e.get("message") or {}
            if used is not None:
                used(message.get("usage") or {})
        elif kind == "content_block_start":
            first = first or time.monotonic() - began
            block = blocks[e.get("index", len(blocks))] = dict(e.get("content_block") or {})
            if grew is not None and block.get("type") == "tool_use":
                grew("tool", str(block.get("name", "")))
        elif kind == "content_block_delta":
            block, delta = blocks.get(e.get("index", -1)), e.get("delta") or {}
            if block is None:
                continue
            what = delta.get("type")
            if what in TEXT_DELTAS:
                key = TEXT_DELTAS[what]
                block[key] = block.get(key, "") + delta.get(key, "")
                if grew is not None and key == "text":
                    grew("text", delta.get(key, ""))
            elif what == "signature_delta":
                block["signature"] = delta.get("signature", "")
            elif what == "input_json_delta":
                pieces[e["index"]] = pieces.get(e["index"], "") + delta.get("partial_json", "")
                if grew is not None:
                    grew("call", delta.get("partial_json", ""))
            elif what == "citations_delta":
                block["citations"] = (block.get("citations") or []) + [delta.get("citation")]
        elif kind == "content_block_stop":
            i = e.get("index", -1)
            whole = pieces.pop(i, "")              # a tool with no input sends none: its block's {} is its input
            if whole and i in blocks:
                blocks[i]["input"] = json.loads(whole)
        elif kind == "message_delta":
            for k, v in (e.get("delta") or {}).items():
                if v is not None:
                    message[k] = v
            usage = message.setdefault("usage", {})
            usage.update({k: v for k, v in (e.get("usage") or {}).items() if v is not None})
            if used is not None:
                used(usage)
        elif kind == "message_stop":
            ended = True
    if not message:
        raise RuntimeError("the Messages API's stream ended without a message")
    if not ended or pieces:
        raise ConnectionError("the Messages API's stream was cut off before the reply ended")
    return message, [blocks[i] for i in sorted(blocks)], first


def _tokens(usage: dict) -> tuple[int, int, int, int]:
    """Input, output, cache write and cache read tokens. A summary's are in iterations, the top level at zero."""
    parts = usage.get("iterations") or [usage]
    return tuple(sum(p.get(k) or 0 for p in parts) for k in (
        "input_tokens", "output_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"))


@dataclass
class ClaudeClient:
    model: str
    ledger: Ledger
    key: str = ""              # the user's Anthropic API key
    url: str = ""              # a gateway that serves the Messages API (its /v1/messages); "" for ANTHROPIC_BASE_URL or
    timeout: float = 120.0     # Anthropic's own

    def _base(self) -> str:
        return (self.url or os.environ.get("ANTHROPIC_BASE_URL", "").strip() or URL).rstrip("/")

    def connect(self) -> None:
        api.connect(self._base())

    def send(self, *, system: str, messages: list[dict], tools: list[dict], thinking: dict, effort: str,
             max_tokens: int = 8192, compaction: dict | None = None, stop: threading.Event | None = None,
             grew: Callable[[str, str], None] | None = None) -> Reply:
        """One request (with `compaction`, a summary in place of a reply). Raises SpendCapReached before it when the
        approved sum is spent. `stop` changes nothing: a request given up is read to its end all the same, for what it
        cost. `grew`: see reply.Client."""
        body = {"model": self.model, "max_tokens": max_tokens, "system": system, "messages": messages, "tools": tools,
                "thinking": thinking, "output_config": {"effort": effort}, "cache_control": {"type": "ephemeral"},
                "stream": True, **({"compaction": compaction} if compaction else {})}
        headers = {"anthropic-version": VERSION, **({"x-api-key": self.key} if self.key else {}),
                   **({"anthropic-beta": BETA} if compaction or summarized(messages) else {})}
        try:
            with counted(self.ledger, self.model) as call:
                t0 = time.monotonic()
                with api.Stream(self._base() + "/v1/messages", body, headers, self.timeout, retries=2) as stream:
                    msg, content, first = _blocks(stream, t0, grew, lambda u: call.used(*_tokens(u)))
                    rid = stream.headers.get("request-id", "")
                took = time.monotonic() - t0
        except api.APIError as e:                     # a low credit balance comes as a 400
            raise account_error(e.status, e.code, str(e)) or e
        fresh, out, written, read = _tokens(msg.get("usage") or {})
        return Reply(content, msg.get("stop_reason") or "", fresh, written, read, out, call.cost, took, first, rid,
                     msg.get("model") or "")

    def compact(self, *, system: str, messages: list[dict], tools: list[dict], thinking: dict,
                effort: str) -> tuple[Reply, list[dict]]:
        """A summary of `messages`, a request exactly as it was sent (the same system prompt, tools and thinking): the
        reply, and the message that takes the place of `messages` in the requests after it ([] when no summary
        came: refused, or cut short)."""
        r = self.send(system=system, messages=messages, tools=tools, thinking=thinking, effort=effort,
                      max_tokens=SUMMARY_ROOM, compaction={"type": "summarize"})
        made = r.stop == "compaction" and any(b.get("type") == "compaction" for b in r.content)
        return r, [{"role": "assistant", "content": r.content}] if made else []


def summarized(messages: list[dict]) -> bool:
    """Whether a conversation begins with a summary (a compaction block first in its first message)."""
    first = messages[0].get("content") if messages else None
    return isinstance(first, list) and bool(first) and first[0].get("type") == "compaction"
