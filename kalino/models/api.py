"""Requests to a hosted model's HTTP API, the same for every provider: JSON goes out, JSON or server-sent events come
back. Python's own urllib carries them, so no provider's SDK is installed: Anthropic's Messages API, OpenAI's
Responses API and every Chat Completions API are plain POSTs. The prompt cache is the server's and rides on the
request alone (Claude's cache_control in the body; OpenAI, DeepSeek and vLLM find a repeated prefix themselves).

A request turned down in a way that may pass (408, 409, 429, a 5xx or 529, a dropped connection) is sent again after
a short wait, as long as the API's retry-after or x-should-retry allows; any other answer raises APIError, which
carries the status and the body as the API sent them. A stream is not sent again once its events have begun.
"""
from __future__ import annotations

import http.client
import json
import random
import time
import urllib.error
import urllib.request
from email.message import Message
from typing import Iterator

from .. import __version__

USER_AGENT = f"kalino/{__version__}"
AGAIN = frozenset({408, 409, 429, 500, 502, 503, 504, 529})     # statuses that may pass when asked again
RETRY_AFTER_MAX = 60.0          # a retry-after longer than this is not waited for (the usual backoff is used instead)


class APIError(RuntimeError):
    """An API's error answer: its status (the HTTP status; for an error inside a stream, the stream's own), the body
    as JSON (empty when it was not JSON), and read from its error object: code, kind (its type), param and message.
    str() gives the status and the body as it came, which is what a caller searches for words in."""

    def __init__(self, status: int, text: str, url: str = ""):
        try:
            body = json.loads(text) if text else {}
        except ValueError:
            body = {}
        self.status, self.text = status, text
        self.body = body if isinstance(body, dict) else {}
        err = self.body.get("error", self.body)
        self.error = err if isinstance(err, dict) else {"message": str(err)}
        self.code = str(self.error.get("code") or "")
        self.kind = str(self.error.get("type") or "")
        self.param = str(self.error.get("param") or "")
        self.message = str(self.error.get("message") or "")
        super().__init__(f"{url + ' answered ' if url else ''}{status}: {text[:2000]}")


def _wait(attempt: int, headers: Message | None) -> float:
    """Seconds before asking again: what the API's retry-after-ms or retry-after says, else 0.5 s doubling to 8 s,
    shortened by up to a quarter so that clients turned down together do not come back together."""
    if headers is not None:
        for name, scale in (("retry-after-ms", 0.001), ("retry-after", 1.0)):
            try:
                said = float(headers.get(name, "")) * scale
            except ValueError:
                continue
            if 0 <= said <= RETRY_AFTER_MAX:
                return said
    return min(0.5 * 2 ** attempt, 8.0) * (1 - 0.25 * random.random())


def _again(status: int, headers: Message) -> bool:
    said = str(headers.get("x-should-retry", "")).lower()
    return said == "true" or (said != "false" and status in AGAIN)


def _open(url: str, body: dict | None, headers: dict, timeout: float, retries: int,
          accept: str = "application/json") -> http.client.HTTPResponse:
    """The API's answer once its status is a success; raises APIError for any other, after the retries."""
    data = None if body is None else json.dumps(body).encode()
    sent = {"User-Agent": USER_AGENT, "Accept": accept, **({"Content-Type": "application/json"} if data else {}), **headers}
    for attempt in range(retries + 1):
        req = urllib.request.Request(url, data=data, headers=sent, method="GET" if data is None else "POST")
        try:
            return urllib.request.urlopen(req, timeout=timeout)
        except urllib.error.HTTPError as e:
            text = e.read().decode("utf-8", "replace")
            if attempt < retries and _again(e.code, e.headers):
                time.sleep(_wait(attempt, e.headers))
                continue
            raise APIError(e.code, text, url) from None
        except (OSError, http.client.HTTPException):          # no answer: refused, cut, timed out
            if attempt < retries:
                time.sleep(_wait(attempt, None))
                continue
            raise
    raise AssertionError("unreachable")


def post(url: str, body: dict, headers: dict, timeout: float = 120.0, retries: int = 1) -> dict:
    """POST body as JSON; the answer's JSON."""
    with _open(url, body, headers, timeout, retries) as r:
        return json.loads(r.read().decode("utf-8", "replace") or "{}")


def get(url: str, headers: dict, timeout: float = 60.0, retries: int = 1) -> dict:
    """GET; the answer's JSON."""
    with _open(url, None, headers, timeout, retries) as r:
        return json.loads(r.read().decode("utf-8", "replace") or "{}")


class Stream:
    """A POST answered with server-sent events: iterate it for each event's data as JSON. An error event (its event
    name error, or data of type error, as Anthropic and OpenAI send one) raises APIError. headers are the answer's
    (Anthropic's request-id among them). Use it in a with block, which closes the connection."""

    def __init__(self, url: str, body: dict, headers: dict, timeout: float = 120.0, retries: int = 1):
        self.url = url
        self.response = _open(url, body, headers, timeout, retries, accept="text/event-stream")
        self.headers = self.response.headers

    def __enter__(self) -> Stream:
        return self

    def __exit__(self, *exc) -> None:
        self.response.close()

    def __iter__(self) -> Iterator[dict]:
        event, data = "", []
        for raw in self.response:
            line = raw.decode("utf-8", "replace").rstrip("\r\n")
            if line:
                field, _, value = line.partition(":")
                value = value[1:] if value.startswith(" ") else value
                if field == "event":
                    event = value
                elif field == "data":
                    data.append(value)
                continue
            if data:                                              # a blank line ends an event
                text = "\n".join(data)
                if text == "[DONE]":
                    return
                got = json.loads(text)
                if event == "error" or (isinstance(got, dict) and got.get("type") == "error"):
                    raise APIError(self.response.status, text, self.url)
                yield got
            event, data = "", []
