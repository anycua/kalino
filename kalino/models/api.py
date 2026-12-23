"""Requests to a hosted model's HTTP API, the same for every provider: JSON goes out, JSON or server-sent events come
back. Python's own http.client carries them, so no provider's SDK is installed: Anthropic's Messages API, OpenAI's
Responses API and every Chat Completions API are plain POSTs. The prompt cache is the server's and rides on the
request alone (Claude's cache_control in the body; OpenAI, DeepSeek and vLLM find a repeated prefix themselves).

Connections stay open between requests, for opening one takes several round trips (TCP, TLS). One serves a request at
a time, so requests under way at once each have their own; connect() opens one ahead of a request about to come. They
go through the proxy the system or the environment names, as urllib's do.

What goes twice. A POST is paid for once the API has it, so one that got no answer (cut off, timed out) is not sent
again: whether to ask anew is the caller's to decide, and to pay for. It is sent again after a short wait when the API
turned it down in a way that may pass (408, 409, 429, a 5xx or 529, as its retry-after and x-should-retry allow), or
was never reached (Unreached); and at once, on a new connection, when one kept from before turns out to be closed
without a byte of an answer: the API had closed it while it idled, and the request crossed the news on its way.

Any other answer raises APIError, which carries the status and the body as the API sent them. A redirect is followed
on the same host only: to any other the key would go along.
"""
from __future__ import annotations

import base64
import http.client
import json
import random
import ssl
import threading
import time
import urllib.request
from contextlib import suppress
from dataclasses import dataclass
from email.message import Message
from typing import Iterator
from urllib.parse import SplitResult, unquote, urljoin, urlsplit

from .. import __version__
from ..base.hosts import here

USER_AGENT = f"kalino/{__version__}"
AGAIN = frozenset({408, 409, 429, 500, 502, 503, 504, 529})     # statuses that may pass when asked again
RETRY_AFTER_MAX = 60.0          # a retry-after longer than this is not waited for (the usual backoff is used instead)
# Seconds a connection may have idled and still be used. Servers close theirs after about a minute; and one from before
# the machine slept or changed networks can be dead without a word, and the request on it would wait out its timeout.
KEEP_FOR = 45.0
KEPT = 4                        # idle connections kept at most for one API
LINGER = 0.5                    # seconds the end of a finished answer is waited for
REDIRECTS = {301, 302, 303, 307, 308}
HOPS = 5                        # redirects followed at most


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


class Unreached(ConnectionError):
    """No connection to the API could be opened, so the request was never sent."""


class Unsendable(ValueError):
    """Not the address of an API (no http or https, no host, a port that is no number): the request was never
    sent."""


# ------------------------------------------------------------------------------------------------- the connections

@dataclass(frozen=True)
class _Way:
    """The way to an API: its scheme, host and port, and the proxy it goes through ("" for none)."""
    scheme: str
    host: str
    port: int
    proxy: str = ""


def _port(u: SplitResult) -> int:
    return u.port or (443 if u.scheme == "https" else 80)


def _way(url: str) -> _Way:
    u = urlsplit(url)
    try:
        if u.scheme not in ("http", "https") or not u.hostname:
            raise ValueError("no http or https, or no host")
        port = _port(u)
    except ValueError as e:
        raise Unsendable(f"not the address of an API: {url!r} ({e})") from None
    past = here(u.hostname) or urllib.request.proxy_bypass(u.netloc)       # no proxy finds a server on this machine
    proxy = "" if past else urllib.request.getproxies().get(u.scheme, "")
    return _Way(u.scheme, u.hostname, port, proxy)


def _proxy(way: _Way) -> tuple[SplitResult, dict]:
    """The proxy's address, and the header that carries its user and password when the address does."""
    at = urlsplit(way.proxy if "://" in way.proxy else "http://" + way.proxy)
    if at.username is None:
        return at, {}
    login = f"{unquote(at.username)}:{unquote(at.password or '')}"
    return at, {"Proxy-Authorization": "Basic " + base64.b64encode(login.encode()).decode()}


def _tls() -> ssl.SSLContext:
    """How HTTPS is checked, set up for each connection: the one truststore puts in its place (cli.main) is locked
    through a whole handshake, so connections that shared it would open one after another, or not at all behind one
    that hangs."""
    context = ssl.create_default_context()
    context.set_alpn_protocols(["http/1.1"])
    return context


class _Answer(http.client.HTTPResponse):
    """An answer; a connection reset before its first byte is one closed without an answer, as an orderly close is."""

    def begin(self) -> None:
        try:
            self.fp.peek(1)
        except ConnectionError as e:
            raise http.client.RemoteDisconnected(f"closed without an answer ({e})") from e
        super().begin()


def _dial(way: _Way, timeout: float) -> http.client.HTTPConnection:
    """A new connection, open. Raises Unreached when none can be had."""
    at, login = _proxy(way) if way.proxy else (None, {})
    host, port = (at.hostname, _port(at)) if at else (way.host, way.port)
    if way.scheme == "https":
        conn = http.client.HTTPSConnection(host, port, timeout=timeout, context=_tls())
        if at:
            conn.set_tunnel(way.host, way.port, login)
    else:
        conn = http.client.HTTPConnection(host, port, timeout=timeout)
    conn.response_class = _Answer
    try:
        conn.connect()
    except (OSError, http.client.HTTPException) as e:
        conn.close()
        raise Unreached(f"{way.host} could not be reached{' through the proxy' if at else ''}: {e}") from e
    return conn


def _open_still(conn: http.client.HTTPConnection) -> bool:
    """Whether an idle connection is still open at the other end: a read finds nothing to read yet. TLS has messages of
    its own that may wait there, so a look at whether there is anything to read would not do."""
    try:
        conn.sock.settimeout(0)
        conn.sock.recv(1)
    except (BlockingIOError, ssl.SSLWantReadError):
        return True
    except OSError:
        pass
    return False


class _Idle:
    """The connections open between requests."""

    def __init__(self) -> None:
        self._kept: dict[_Way, list[tuple[http.client.HTTPConnection, float]]] = {}
        self._coming: set[_Way] = set()                  # being opened ahead
        self._lock = threading.Lock()

    def take(self, way: _Way) -> http.client.HTTPConnection | None:
        """The one freed last that is still open; None when there is none."""
        while True:
            with self._lock:
                if not self._kept.get(way):
                    return None
                conn, since = self._kept[way].pop()
            if _fresh(since) and _open_still(conn):
                return conn
            conn.close()

    def give(self, way: _Way, conn: http.client.HTTPConnection) -> None:
        with self._lock:
            kept = self._kept.setdefault(way, [])
            kept.append((conn, time.time()))
            spare = kept.pop(0)[0] if len(kept) > KEPT else None
        if spare is not None:
            spare.close()

    def ahead(self, way: _Way, timeout: float) -> None:
        """One opened in the background, unless one that will do for a while yet is there, or on its way."""
        with self._lock:
            if way in self._coming or any(_fresh(since, KEEP_FOR / 2) and _open_still(conn)
                                          for conn, since in self._kept.get(way, ())):
                return
            self._coming.add(way)

        def dial() -> None:
            try:
                self.give(way, _dial(way, timeout))
            except Unreached:                            # the request itself will find out, and say so
                pass
            finally:
                with self._lock:
                    self._coming.discard(way)
        threading.Thread(target=dial, name="connect", daemon=True).start()


def _fresh(since: float, most: float = KEEP_FOR) -> bool:
    """By the wall clock: a machine's own clock may stand still while it sleeps."""
    return time.time() - since < most


IDLING = _Idle()


def connect(url: str, timeout: float = 20.0) -> None:
    """Opens a connection to the API at `url` in the background, for a request about to come. Never raises: what is
    wrong with the address or the network, the request itself says."""
    try:
        way = _way(url)
    except ValueError:
        return
    IDLING.ahead(way, timeout)


# ---------------------------------------------------------------------------------------------------- the requests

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


class _Reading:
    """An API's answer being read, in a with block; its connection serves the next request once it is read to its end,
    and is closed when it is not."""

    def __init__(self, way: _Way, conn: http.client.HTTPConnection, answer: http.client.HTTPResponse):
        self._way, self._conn, self.answer = way, conn, answer

    def __enter__(self) -> _Reading:
        return self

    def __exit__(self, *exc) -> None:
        if self.answer.isclosed() and self._conn.sock is not None:
            IDLING.give(self._way, self._conn)
        else:
            self.answer.close()
            self._conn.close()

    def text(self) -> str:
        return self.answer.read().decode("utf-8", "replace")

    def linger(self) -> None:
        """Reads what is left of an answer that has said all it had to, for its connection to serve the next request."""
        if self._conn.sock is not None:                  # else it closes with this answer
            self._conn.sock.settimeout(LINGER)
            self.answer.read()


def _send(url: str, data: bytes | None, headers: dict, timeout: float) -> _Reading:
    """One request, sent; the API's answer, whatever it says."""
    way, u = _way(url), urlsplit(url)
    target = (u.path or "/") + (f"?{u.query}" if u.query else "")
    if way.proxy and way.scheme == "http":           # a proxy takes a plain request whole, HTTPS through a tunnel
        target, headers = url, {**headers, **_proxy(way)[1]}
    conn = IDLING.take(way)
    while True:
        kept = conn is not None
        conn = conn or _dial(way, timeout)
        sent = False
        try:
            conn.sock.settimeout(timeout)
            conn.request("GET" if data is None else "POST", target, data, headers)
            sent = True
            return _Reading(way, conn, conn.getresponse())
        except BaseException as e:
            conn.close()
            shut = isinstance(e, http.client.RemoteDisconnected) if sent else (
                isinstance(e, OSError) and not isinstance(e, TimeoutError))
            if not (kept and shut):
                raise
            conn = None


def _follow(url: str, data: bytes | None, answer: http.client.HTTPResponse) -> str:
    """Where a redirect leads, when it may be followed: on the same host and port, or the same host's HTTPS, and, for a
    POST, only by an answer that asks for the POST itself again. Raises APIError when it may not."""
    to = urljoin(url, answer.headers.get("Location", ""))
    was, now = urlsplit(url), urlsplit(to)
    same = now.hostname == was.hostname and (
        (now.scheme, _port(now)) == (was.scheme, _port(was)) or (was.scheme, now.scheme) == ("http", "https"))
    if not same or (data is not None and answer.status not in (307, 308)):
        raise APIError(answer.status, f"it points to {now.scheme}://{now.netloc}{now.path}, which is not followed: the "
                                      "key goes to the address given and to no other", url)
    return to


def _open(url: str, body: dict | None, headers: dict, timeout: float, retries: int,
          accept: str = "application/json") -> _Reading:
    """The API's answer once its status is a success; raises APIError for any other, after the retries."""
    data = None if body is None else json.dumps(body).encode()
    sent = {"User-Agent": USER_AGENT, "Accept": accept, **({"Content-Type": "application/json"} if data else {}),
            **headers}
    attempt = hops = 0
    while True:
        try:
            reading = _send(url, data, sent, timeout)
        except (OSError, http.client.HTTPException) as e:
            if attempt < retries and (data is None or isinstance(e, Unreached)):       # a GET costs nothing twice
                time.sleep(_wait(attempt, None))
                attempt += 1
                continue
            raise
        status, said = reading.answer.status, reading.answer.headers
        if 200 <= status < 300:
            return reading
        with reading:
            text = reading.text()
        if status in REDIRECTS and said.get("Location") and hops < HOPS:
            url, hops = _follow(url, data, reading.answer), hops + 1
            continue
        if attempt < retries and _again(status, said):
            time.sleep(_wait(attempt, said))
            attempt += 1
            continue
        raise APIError(status, text, url)


def post(url: str, body: dict, headers: dict, timeout: float = 120.0, retries: int = 1) -> dict:
    """POST body as JSON; the answer's JSON."""
    with _open(url, body, headers, timeout, retries) as r:
        return json.loads(r.text() or "{}")


def get(url: str, headers: dict, timeout: float = 60.0, retries: int = 1) -> dict:
    """GET; the answer's JSON."""
    with _open(url, None, headers, timeout, retries) as r:
        return json.loads(r.text() or "{}")


class Stream:
    """A POST answered with server-sent events: iterate it for each event's data as JSON. An error event (its event
    name error, or data of type error, as Anthropic and OpenAI send one) raises APIError. headers are the answer's
    (Anthropic's request-id among them). Use it in a with block: read to its end, its connection serves the next
    request."""

    def __init__(self, url: str, body: dict, headers: dict, timeout: float = 120.0, retries: int = 1):
        self.url = url
        self._reading = _open(url, body, headers, timeout, retries, accept="text/event-stream")
        self.headers = self._reading.answer.headers

    def __enter__(self) -> Stream:
        return self

    def __exit__(self, *exc) -> None:
        self._reading.__exit__(*exc)

    def whole(self) -> dict | None:
        """The answer when it came as one piece of JSON after all; None when it is events."""
        return json.loads(self._reading.text()) if self.headers.get_content_type() == "application/json" else None

    def __iter__(self) -> Iterator[dict]:
        event, data = "", []
        for raw in self._reading.answer:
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
                if text == "[DONE]":                              # what ends the answer itself is right behind it
                    with suppress(OSError, http.client.HTTPException):
                        self._reading.linger()
                    return
                got = json.loads(text)
                if event == "error" or (isinstance(got, dict) and got.get("type") == "error"):
                    raise APIError(self._reading.answer.status, text, self.url)
                yield got
            event, data = "", []
