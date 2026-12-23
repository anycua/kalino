"""ChatGPT plans through Sign in with ChatGPT: the sign-in, the stored grant, and the Responses API on the user's plan.

Open-source apps that run on the user's own machine may spend the user's ChatGPT plan (Plus or Pro) with the user's
consent (developers.openai.com/siwc/token-sharing-open-source). The first sign-in registers this app for the account
(client_id dynamic_agent_client, our name in agent_name_hint, a host id kept on this machine) and OpenAI issues a
client id of its own, which every later sign-in and refresh uses. The browser comes back to a loopback listener on
127.0.0.1 (PKCE, state and nonce fresh every time); the code is exchanged for tokens, the ID token is checked against
OpenAI's published keys, and plan use is on only when the grant holds chatgpt.tokens.use.direct.

The grant lives in the system's keychain, under the path STORE (base/vault.py; where no keychain takes it, in that
file, readable by the user alone): access tokens last an hour, refresh tokens rotate, so every process on the machine
reads and refreshes that one grant, one at a time (flock on a lock file beside it).
Requests go to the public Responses API with the access token, never stored, over WebSockets: on this route a
connection is the prompt cache's group, and over HTTP every request is given a group of its own, so none reads
another's cache (no token of any, against all but the new ones from the second request on a WebSocket). A
connection serves one request at a time, so requests under way at once each take one of their own (Sockets). A plan
error is reported as it is: there is no other way to pay to fall back on. compact() has the API summarize a
conversation (a compaction_trigger item after it): one compaction item comes back, encrypted, and goes first in the
requests after it in place of what it summarized.
"""
from __future__ import annotations

import base64
import hashlib
import http.server
import json
import secrets
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
import webbrowser
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, ClassVar

import jwt
from websockets.exceptions import ConnectionClosed, InvalidStatus
from websockets.protocol import State
from websockets.sync.client import connect

from ..base import locks
from ..base.places import CONFIG
from ..base.vault import read_secret as _read, write_secret as _write
from . import api
from .reply import Dropped, Reply, effort_instead

ISSUER = "https://auth.openai.com"
AUTHORIZE = ISSUER + "/api/accounts/authorize"
TOKEN = ISSUER + "/api/accounts/oauth/token"
JWKS = ISSUER + "/.well-known/jwks.json"
API = "https://api.openai.com/v1"
SOCKET = "wss://api.openai.com/v1/responses"
SOCKET_LIFE = 55 * 60.0          # seconds a connection is used for: the API ends one at 60 minutes
SOCKETS = 4                      # connections at most: one for each request under way at once
# Seconds a request given up may go on before its connection is closed. A step's reply is in by about two, so one
# still coming is long (a program typed out takes half a minute) and would hold one of the SOCKETS that long, while
# the requests after it wait; one that ends sooner keeps its connection, and its cache, for the next request.
DROP_AFTER = 4.0
CONNECTION_LIMIT = "websocket_connection_limit_reached"
FINAL = ("response.completed", "response.incomplete", "response.failed")
DELTAS = {"response.output_text.delta": "text", "response.function_call_arguments.delta": "call"}   # what a piece is
NEW_CLIENT = "dynamic_agent_client"
PLAN_SCOPE = "chatgpt.tokens.use.direct"
SCOPES = "openid profile email offline_access resource.invoke " + PLAN_SCOPE
APP_NAME = "Kalino"
CALLBACK = "/auth/callback"
PORT = 1455
STORE = CONFIG / "chatgpt.json"
HOST = CONFIG / "chatgpt-host.json"
NOT_ELIGIBLE = "subscription_sharing_user_not_eligible"
LIMIT = "subscription_sharing_usage_limit_exceeded"
UNSUPPORTED = "subscription_sharing_unsupported_capability"


class SignInError(RuntimeError):
    pass


PORT_HELD = "another sign-in waiting there (Codex's uses it too) has to finish or close first"


class PlanError(RuntimeError):
    """The plan refused the request: code is OpenAI's error code (not eligible, usage limit, ...)."""

    def __init__(self, code: str, message: str):
        super().__init__(f"{code}: {message}")
        self.code = code


def _b64url(b: bytes) -> str:
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()


def host_id(path: Path = HOST) -> str:
    """This machine's opaque id for OpenAI (urn:uuid), made once and kept."""
    known = _read(path).get("ext_agent_host_id")
    if known:
        return known
    made = f"urn:uuid:{uuid.uuid4()}"
    _write(path, {"ext_agent_host_id": made})
    return made


def _post(url: str, form: dict) -> dict:
    req = urllib.request.Request(url, urllib.parse.urlencode(form).encode(),
                                 {"Content-Type": "application/x-www-form-urlencoded", "Accept": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        body = e.read().decode(errors="replace")[:500]
        raise SignInError(f"{url} answered {e.code}: {body}") from None
    except OSError as e:                     # no network, a proxy, a certificate: said in a line
        raise SignInError(f"{urllib.parse.urlsplit(url).netloc} could not be reached "
                          f"({getattr(e, 'reason', e)})") from None


def verify_id_token(id_token: str, client_id: str, nonce: str = "") -> dict:
    """The ID token's claims once its signature (OpenAI's JWKS), issuer, audience, expiry and nonce check out."""
    try:
        key = jwt.PyJWKClient(JWKS).get_signing_key_from_jwt(id_token).key
    except jwt.PyJWKClientConnectionError as e:
        raise SignInError(f"OpenAI's signing keys could not be fetched ({e})") from None
    claims = jwt.decode(id_token, key, algorithms=["RS256"], audience=client_id, issuer=ISSUER,
                        options={"require": ["exp", "iss", "aud", "sub"]})
    if nonce and claims.get("nonce") != nonce:
        raise SignInError("the ID token's nonce is not the one this sign-in sent")
    return claims


def authorize_url(*, client_id: str, redirect: str, state: str, nonce: str, challenge: str, host: str) -> str:
    """The sign-in page. The optional login_hint and id_token_hint are left out: both would put the user's email in
    the URL, and the user picks the account in the browser anyway."""
    q = {"response_type": "code", "client_id": client_id, "redirect_uri": redirect, "scope": SCOPES,
         "resource": API, "state": state, "nonce": nonce, "code_challenge_method": "S256",
         "code_challenge": challenge, "ext_agent_host_id": host}
    if client_id == NEW_CLIENT:
        q["agent_name_hint"] = APP_NAME
    return AUTHORIZE + "?" + urllib.parse.urlencode(q)


class SignIn:
    """One browser sign-in: the page to open (url) and, once the browser has come back to the redirect with the
    answer, the grant (finish). The answer reaches finish from wherever it lands: sign_in's own listener on this
    machine, or the Mac agent's (POST /signin), which hands it on through its inbox, wherever the core runs."""

    def __init__(self, store: Path = STORE, port: int = PORT):
        self.store, self.port, self.path = store, port, CALLBACK
        self.saved = _read(store)
        self.client_id = self.saved.get("client_id") or NEW_CLIENT
        self.verifier = secrets.token_urlsafe(64)
        self.state, self.nonce = secrets.token_urlsafe(24), secrets.token_urlsafe(24)
        self.redirect = f"http://127.0.0.1:{port}{CALLBACK}"
        self.url = authorize_url(client_id=self.client_id, redirect=self.redirect, state=self.state, nonce=self.nonce,
                                 challenge=_b64url(hashlib.sha256(self.verifier.encode()).digest()), host=host_id())

    def finish(self, got: dict) -> dict:
        """The stored grant from the redirect's query. Raises SignInError when it is not this sign-in's answer, or
        says no."""
        if got.get("state") != self.state:
            raise SignInError("the answer's state is not this sign-in's")
        if got.get("error"):
            raise SignInError(f"{got['error']}: {got.get('error_description', '')}".strip(": "))
        client_id, saved = self.client_id, self.saved
        issued = got.get("client_id", "")
        if client_id == NEW_CLIENT:
            if not issued or issued == NEW_CLIENT:
                raise SignInError("registration incomplete: the answer carries no client id")
            client_id = issued
            _write(self.store, {**saved, "client_id": client_id, "ext_agent_host_id": host_id()})
        elif issued and issued != client_id:
            raise SignInError("the answer names another client id than this registration's")
        tok = _post(TOKEN, {"grant_type": "authorization_code", "client_id": client_id, "code": got.get("code", ""),
                            "code_verifier": self.verifier, "redirect_uri": self.redirect, "resource": API})
        claims = verify_id_token(tok["id_token"], client_id, self.nonce)
        if saved.get("sub") and claims["sub"] != saved["sub"]:
            raise SignInError("signed in as another account than the saved one: sign out first (kalino logout)")
        scopes = (tok.get("scope") or got.get("scope") or "").split()
        grant = {"client_id": client_id, "ext_agent_host_id": host_id(), "email": claims.get("email", ""),
                 "iss": claims["iss"], "sub": claims["sub"], "id_token": tok["id_token"],
                 "access_token": tok["access_token"], "refresh_token": tok.get("refresh_token", ""),
                 "token_type": tok.get("token_type", "Bearer"),
                 "expires_at": time.time() + float(tok.get("expires_in", 3600)), "scopes": scopes,
                 "saved_at": time.time()}
        _write(self.store, grant)
        return grant


def sign_in(store: Path = STORE, port: int = PORT, open_browser: bool = True, say=print,
            wait: float = 600.0) -> dict:
    """The browser sign-in on this machine, its answer to a listener here; returns the stored grant. Raises
    SignInError when it does not complete."""
    s = SignIn(store, port)
    got: dict = {}
    done = threading.Event()

    class Back(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            u = urllib.parse.urlsplit(self.path)
            if u.path != CALLBACK:
                self.send_error(404)
                return
            got.update({k: v[0] for k, v in urllib.parse.parse_qs(u.query).items()})
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write("<p>Kalino: sign-in received. You can close this tab.</p>".encode())
            done.set()

        def log_message(self, *a):
            pass

    try:
        server = http.server.HTTPServer(("127.0.0.1", port), Back)  # listening before the browser opens
    except OSError as e:                 # the page comes back to this port alone: another sign-in may hold it
        raise SignInError(f"port {port} on this machine is taken ({e.strerror}); {PORT_HELD}") from None
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        say(f"Open this page to sign in with ChatGPT (it comes back to {s.redirect}):\n{s.url}")
        if open_browser:
            webbrowser.open(s.url)
        if not done.wait(wait):
            raise SignInError("no answer from the browser")
    finally:
        server.shutdown()
    return s.finish(got)


@dataclass
class Session:
    """The stored grant, its access token refreshed when it is about to end."""
    store: Path = STORE
    _lock: threading.Lock = field(default_factory=threading.Lock)

    def grant(self) -> dict:
        g = _read(self.store)
        if not g.get("access_token"):
            raise SignInError(f"not signed in with ChatGPT: run `kalino login` ({self.store} has no grant)")
        if PLAN_SCOPE not in g.get("scopes", []):
            raise PlanError(NOT_ELIGIBLE, "the sign-in did not allow this app to use the ChatGPT plan")
        return g

    def token(self) -> str:
        g = self.grant()
        if g.get("expires_at", 0) - 120 > time.time():
            return g["access_token"]
        return self.refresh(g["refresh_token"])

    def refresh(self, used: str = "") -> str:
        """A new access token; one process at a time, and none when another one has just refreshed."""
        self.store.parent.mkdir(parents=True, exist_ok=True, mode=0o700)    # the grant may be in the keychain alone
        with self._lock, open(self.store.with_name(self.store.name + ".lock"), "w") as lock:
            locks.hold(lock)
            g = self.grant()
            if used and g["refresh_token"] != used and g.get("expires_at", 0) - 120 > time.time():
                return g["access_token"]                     # someone else refreshed it meanwhile
            tok = _post(TOKEN, {"grant_type": "refresh_token", "client_id": g["client_id"],
                                "refresh_token": g["refresh_token"], "resource": API})
            g.update({"access_token": tok["access_token"],
                      "refresh_token": tok.get("refresh_token") or g["refresh_token"],
                      "expires_at": time.time() + float(tok.get("expires_in", 3600)),
                      "scopes": (tok.get("scope") or " ".join(g.get("scopes", []))).split(),
                      **({"id_token": tok["id_token"]} if tok.get("id_token") else {}), "saved_at": time.time()})
            _write(self.store, g)
            return g["access_token"]


# What each kind of output item takes back as input (store is off, so items go back whole): only these, the fields an
# input item takes (the plan turns down the output's others, its status and the id of an item never stored), and a
# message's parts only their kind and words.
TAKES_BACK = {"function_call": ("type", "call_id", "name", "arguments"), "message": ("type", "role", "content"),
              "reasoning": ("type", "id", "summary", "encrypted_content")}
PART_TAKES_BACK = ("type", "text", "refusal")


def _plain(item: dict) -> dict:
    """An output item as an input item for the next request."""
    keep = TAKES_BACK.get(item.get("type", ""))
    if keep is None:
        return item
    out = {k: item[k] for k in keep if k in item}
    if isinstance(out.get("content"), list):
        out["content"] = [{k: part[k] for k in PART_TAKES_BACK if k in part} for part in out["content"]]
    return out


@dataclass
class _Socket:
    ws: Any                      # websockets' ClientConnection
    opened: float


class Sockets:
    """The plan's WebSocket connections. A request takes the one freed last (its cache the warmest), or opens one
    when every one is busy (SOCKETS at most; past that it waits); one older than SOCKET_LIFE is closed instead of
    used. A request `apart` (a summary written beside the conversation) leaves that one to the conversation: it takes
    the one freed first, or a new one, and goes back below the others. A connection goes back to the others only
    when its request ended cleanly (a final event or an error event): one left mid-reply would hand that reply to the
    next request."""

    def __init__(self, url: str = SOCKET, most: int = SOCKETS):
        self.url, self.most = url, most
        self._idle: list[_Socket] = []
        self._busy = 0
        self._waiting = 0
        self._turn = threading.Condition()

    @property
    def wanted(self) -> bool:
        """Whether a request is waiting for a connection: one given up should free its own at once."""
        with self._turn:
            return self._waiting > 0

    def take(self, token: str, timeout: float, apart: bool = False, stop: threading.Event | None = None) -> _Socket:
        """A connection for one request, opened with this access token when none is free. Raises APIError when the
        API refuses to open one (401 for a token it does not take), and Dropped once the request is given up (`stop`)
        before it has one: a request given up while it waited is never sent."""
        with self._turn:
            while True:
                if stop is not None and stop.is_set():
                    raise Dropped()
                if apart and self._busy < self.most and len(self._idle) < 2:
                    self._busy += 1                   # the warm one stays for the conversation
                    break
                while self._idle:
                    s = self._idle.pop(0 if apart else -1)
                    if time.monotonic() - s.opened < SOCKET_LIFE:
                        self._busy += 1
                        return s
                    s.ws.close()
                if self._busy < self.most:
                    self._busy += 1
                    break
                self._waiting += 1
                try:
                    self._turn.wait(0.25)             # and look at `stop` again
                finally:
                    self._waiting -= 1
        try:
            return self._dial(token, timeout)
        except BaseException:
            self.give(None)
            raise

    def ahead(self, token: Callable[[], str], timeout: float) -> None:
        """One opened in the background for a request about to come, when none is open or being opened: the first
        request, or one after a pause the API ended the last in."""
        with self._turn:
            free = [s for s in self._idle if s.ws.state is State.OPEN and time.monotonic() - s.opened < SOCKET_LIFE]
            if self._busy or free:
                return
            self._busy += 1

        def dial() -> None:
            s = None
            try:
                s = self._dial(token(), timeout)
            except Exception:                         # the request itself will find out, and say so
                pass
            self.give(s, keep=True)
        threading.Thread(target=dial, name="connect", daemon=True).start()

    def _dial(self, token: str, timeout: float) -> _Socket:
        """A new connection. APIError when the API refuses it."""
        try:
            return _Socket(connect(self.url, additional_headers={"Authorization": "Bearer " + token},
                                   user_agent_header=api.USER_AGENT, open_timeout=timeout, max_size=None,
                                   close_timeout=1, legacy=True),     # kept open across requests: no with block
                           time.monotonic())
        except InvalidStatus as e:
            raise api.APIError(e.response.status_code, e.response.body.decode("utf-8", "replace"), self.url) from None

    def clear(self) -> None:
        """Closes the free connections: opened with a token since refreshed, or found closed by the API."""
        with self._turn:
            idle, self._idle = self._idle, []
        for s in idle:
            _close(s)

    def give(self, s: _Socket | None, keep: bool = False, apart: bool = False) -> None:
        """A connection back once its request is over: kept for the next one (below the others when `apart`), or
        closed, outside the lock and in the background: closing waits on the API's answer to it, and under the lock
        would hold up every request meanwhile."""
        with self._turn:
            self._busy -= 1
            if s is not None and keep:
                self._idle.insert(0 if apart else len(self._idle), s)
                s = None
            self._turn.notify()
        if s is not None:
            _close(s)


def _close(s: _Socket) -> None:
    threading.Thread(target=s.ws.close, name="close", daemon=True).start()


def developer(instructions: str) -> dict:
    """The instructions as the conversation's first message, a developer message: from GPT-6.2 on, the request's own
    instructions field is put after the input and never cached, so a long one is paid in full every step and the
    cached prefix stops short of it."""
    return {"role": "developer", "content": [{"type": "input_text", "text": instructions}]}


class _Closed(Exception):
    """The connection was closed before the request's first event: the request is sent again on another."""


@dataclass
class ChatGPTClient:
    model: str
    session: Session = field(default_factory=Session)
    timeout: float = 120.0
    keep_reasoning: bool = True    # ask for encrypted reasoning so it can go back in the next request
    without: set = field(default_factory=set)       # request fields the plan turned down once
    efforts: dict = field(default_factory=dict)     # an effort the model turned down -> the one it takes instead
    sockets: Sockets = field(default_factory=Sockets)
    ledger: ClassVar[None] = None  # the subscription pays: nothing to count
    url: ClassVar[str] = ""        # OpenAI's own

    def models(self, url: str = API) -> list[str]:
        """The models the account's plan offers, in the order its catalog gives them, hidden ones left out. The
        catalog is {"models": [{"slug", "visibility", ...}]}, not the API's usual {"data": [...]}, so it is read as
        it comes."""
        for attempt in range(2):
            try:
                got = api.get(url + "/models", {"Authorization": "Bearer " + self.session.token()}, self.timeout)
                break
            except api.APIError as e:
                if e.status == 401 and not attempt:
                    self.session.refresh()
                    continue
                raise PlanError(str(e.status), f"the plan's models were not listed: {e.text[:300]}") from None
        return [m["slug"] for m in got.get("models", []) if m.get("slug") and m.get("visibility", "list") == "list"]

    def connect(self) -> None:
        self.sockets.ahead(self.session.token, self.timeout)

    def _exchange(self, body: dict, began: float, apart: bool = False, stop: threading.Event | None = None,
                  grew: Callable[[str, str], None] | None = None) -> tuple[dict, dict[int, dict], float]:
        """One request on a connection: the response its final event carries, the items each
        response.output_item.done gave, and the seconds until the first item began. An error event, or a final
        response.failed, raises APIError; `stop` set (the request given up) once it has gone on DROP_AFTER, Dropped,
        its connection closed. `grew`: see reply.Client."""
        s = self.sockets.take(self.session.token(), self.timeout, apart, stop)
        done: dict[int, dict] = {}
        first, heard, keep = 0.0, False, False
        try:
            s.ws.send(json.dumps({"type": "response.create", **body}))
            while True:
                e = json.loads(s.ws.recv(timeout=self.timeout))
                heard, kind = True, e.get("type", "")
                if stop is not None and stop.is_set() and (time.monotonic() - began >= DROP_AFTER
                                                           or self.sockets.wanted):
                    raise Dropped()             # given up: it goes on only while no request waits for its connection
                if kind == "error":      # a request's error leaves the connection usable, but for these two
                    keep = (e.get("error") or {}).get("code") != CONNECTION_LIMIT and e.get("status") != 401
                    raise api.APIError(int(e.get("status") or 0), json.dumps(e), SOCKET)
                if kind == "response.output_item.added":
                    first = first or time.monotonic() - began
                elif kind in DELTAS and grew is not None:
                    grew(DELTAS[kind], e.get("delta") or "")
                elif kind == "response.output_item.done" and isinstance(e.get("item"), dict):
                    done[e.get("output_index", len(done))] = e["item"]
                elif kind in FINAL:
                    keep, resp = True, e.get("response") or {}
                    if kind == "response.failed":
                        raise api.APIError(400, json.dumps({"error": resp.get("error") or {}}), SOCKET)
                    return resp, done, first
        except ConnectionClosed:
            if heard:
                raise ConnectionError("the plan's connection closed during the reply") from None
            raise _Closed() from None
        finally:
            self.sockets.give(s, keep, apart)

    def send(self, *, instructions: str, items: list[dict], tools: list[dict], effort: str,
             apart: bool = False, stop: threading.Event | None = None,
             grew: Callable[[str, str], None] | None = None) -> Reply:
        """One request on the user's plan. Raises PlanError for a plan's refusal, never pays another way. The reply
        is the response that response.completed (or response.incomplete) carries; its output, when that comes
        empty, the items each response.output_item.done gave. `stop`, `grew`: see _exchange."""
        refreshed = False
        for _ in range(4):
            kw = {"model": self.model, "input": [developer(instructions)] + items, "tools": tools, "store": False,
                  "parallel_tool_calls": True}
            if effort and "reasoning" not in self.without:
                kw["reasoning"] = {"effort": self.efforts.get(effort, effort)}
            if self.keep_reasoning and "include" not in self.without:
                kw["include"] = ["reasoning.encrypted_content"]
            t0 = time.monotonic()
            try:
                resp, done, first = self._exchange(kw, t0, apart, stop, grew)
            except _Closed:                      # the API closed it while it waited, and likely the others too
                self.sockets.clear()
                continue
            except api.APIError as e:
                if e.status == 401 and not refreshed:
                    refreshed = True
                    self.session.refresh()
                    self.sockets.clear()
                    continue
                code = e.code or e.kind
                if code == CONNECTION_LIMIT:     # its hour is up: the request goes on a new connection
                    continue
                if e.param == "reasoning.effort" and "reasoning" in kw:     # gpt-6.2-sol takes no "minimal"
                    instead = effort_instead(e.text, kw["reasoning"]["effort"])
                    if instead and instead != kw["reasoning"]["effort"]:
                        self.efforts[effort] = instead
                        continue
                if code == UNSUPPORTED:          # a field this plan route does not take: drop it once, say so
                    text = e.text.lower()
                    gone = next((f for f in ("include", "reasoning") if f in text and f not in self.without), "")
                    if gone:
                        self.without.add(gone)
                        continue
                if code in (NOT_ELIGIBLE, LIMIT, UNSUPPORTED):
                    raise PlanError(code, e.message or e.text) from None
                raise
            u = resp.get("usage") or {}
            cached = (u.get("input_tokens_details") or {}).get("cached_tokens") or 0
            stop = (resp.get("incomplete_details") or {}).get("reason") or resp.get("status") or ""
            output = resp.get("output") or [done[i] for i in sorted(done)]
            return Reply([_plain(i) for i in output], stop, (u.get("input_tokens") or 0) - cached, 0, cached,
                         u.get("output_tokens") or 0, 0.0, time.monotonic() - t0, first, resp.get("id") or "",
                         resp.get("model") or "")
        raise RuntimeError("the request did not go through")

    def compact(self, *, instructions: str, items: list[dict], tools: list[dict],
                effort: str) -> tuple[Reply, list[dict]]:
        """A summary of a conversation (`items`, as a request carries them): the reply, and the items that take the
        place of `items` in the requests after it ([] when none came, or the response did not complete: half a
        summary would lose the rest for good)."""
        r = self.send(instructions=instructions, items=items + [{"type": "compaction_trigger"}], tools=tools,
                      effort=effort, apart=True)
        return r, [i for i in r.content if i.get("type") == "compaction"] if r.stop == "completed" else []
