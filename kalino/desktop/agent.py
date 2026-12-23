"""A computer reached through its kalino-agent (client/mac, client/win, client/linux/src), whichever system it runs:
what the agent serves (/health's routes) and what it says of its platform are all the core knows of that.

The agent answers the questions client/linux/agent.py answers in the Ubuntu VM, in the same shapes: /observe gives the
picture, the windows, the focused window and the clock in one call; an action goes as itself (kind, target, args)
and with settle comes back once the screen has changed and come to rest, with look as soon as it has taken effect
(settled() then says whether the screen moved on from that look). The overlay goes up in the same call as the
action. Each thread keeps its own connection open between calls: over an SSH tunnel a new connection costs a
round trip. Every request carries the agent's token.

A picture comes as the squares that changed since the one before (tiles): the agent sends them losslessly (WebP
where it can write it, else PNG), the
core puts them back into the whole picture it keeps (frames.Canvas) and writes that as the model gets it, JPEG at
quality 95 with no chroma subsampling, the same as the Linux agent writes its pictures. The squares are a
fraction of a whole picture's bytes, which is what a picture costs over a slow link.

With push the core keeps the agent's /watch stream open: the agent pushes the squares each time the screen comes to
rest, so they travel while the model thinks, and when the core asks for the screen the agent puts that picture's
squares (usually none by then) on the stream and answers with its number alone. The stream is the one ordered way
the squares come, so each goes onto the picture before it.
"""
from __future__ import annotations

import base64
import http.client
import json
import queue
import threading
import time
import urllib.parse
import zlib
from pathlib import Path

import numpy as np

from ..base.frames import Canvas, jpeg_bytes, png_bytes
from ..base.lang import tr
from ..base.lexicon import caption
from ..base.places import AGENT_PORT
from ..base.protocol import (Action, Element, Observation, Overlay, Rect, Screen, Show, Window, element_path,
                             esc_counts, hand_counts)

IDLE = 10.0          # a connection unused this long is opened anew before an action goes out on it
SQUARES = "application/x-kalino-squares"   # an answer as its JSON, a newline, then the picture's squares (a PNG)
FIRST_PICTURE = 5.0  # seconds to wait for the /watch stream's first picture before asking without it
SUBTITLE_CHARS = 40  # the subtitle shows at most the last this many characters of what was heard
# The route each method asks the agent on, for the methods not every agent serves (the Windows agent reads no
# controls): one the agent's /health does not list is not offered (serves).
ROUTES = {"elements_at": "GET /element", "near": "GET /near", "user_hand": "GET /user", "user_escapes": "GET /esc",
          "listen": "POST /listen", "hears": "GET /listen", "inbox": "GET /inbox", "sign_in": "POST /signin", "providers": "POST /show",
          "show": "POST /show", "chat": "POST /show", "subtitle": "POST /show", "voice": "POST /show"}


def _wire(a: Action) -> dict:
    return {"kind": a.kind, "target": a.target, "args": a.args}


def _element(e: dict) -> Element:
    f = e.get("frame")
    return Element(str(e["ref"]), str(e.get("role", "")), str(e.get("label", "")), str(e.get("value", "")),
                   Rect(float(f["x"]), float(f["y"]), float(f["w"]), float(f["h"])) if f else None,
                   tuple(e.get("actions") or ()), bool(e.get("selected")))


class AgentDesktop:
    def __init__(self, url: str, shots: Path, token: str = "", timeout: float = 60.0, jpeg: bool = True,
                 width: int = 0, elements: bool = False, overlay: bool = True, tiles: bool = True,
                 check: bool = False, push: bool = True, codec: str = "webp", here: bool = False):
        """`here`: the agent is on this computer, not at the end of a link. Its pictures are then asked for as they are
        needed, written the quick way; the stream and the smaller squares are for a link that is slow, and would have
        the agent write pictures all along, whatever the user watches meanwhile."""
        u = urllib.parse.urlsplit(url if "//" in url else "http://" + url)
        self.host, self.port = u.hostname or "127.0.0.1", u.port or AGENT_PORT
        self.token = token
        self.shots = shots
        self.timeout = timeout
        self.jpeg = jpeg                 # the picture as JPEG, not PNG
        self.width = width               # the picture shrunk to this width (0: as it is, one pixel a point)
        self.elements = elements         # also read the focused window's controls (slower: the Accessibility tree)
        self.overlay = overlay           # a ring where each action lands, and the core's status line
        self.tiles = tiles               # pictures as the squares that changed (else whole, written by the agent)
        self.check = check               # the agent sends a sum of each picture, checked against the one put back
        self.push = push and tiles and not here       # keep the /watch stream open and take the squares from it
        self.codec = "png" if here else codec         # how the squares are written: webp is smaller, png ten times quicker
        self._subtitle: str | None = None  # the subtitle waiting to go out while one is on its way
        self._chats: queue.Queue[dict] = queue.Queue()   # the conversation panel's lines, sent in order
        self._chatting = False                           # the thread sending them is started (under the lock)
        self._subtitle_lock = threading.Lock()
        self.canvas = Canvas()
        self._canvas = threading.Condition()   # guards the canvas: the stream's reader puts squares in as they come
        self._watcher: threading.Thread | None = None
        self.squares: list[dict] = []    # per picture in squares: how many came ("all": every one), their bytes
        self.received = 0                # bytes in the last answer's body, as they came over the link
        self._pictures = threading.Lock()  # one picture asked for and put back at a time: each is told against the last
        self.waits: list[dict] = []      # per action: how long it waited, whether the screen changed, grabs
        self.lookups: list = []          # per click, how long reading the controls under it took (ms)
        self.rests: list[dict] = []      # per look: the agent's answer once the screen had come to rest
        self.routes: set[str] | None = None   # the routes the agent serves, once its /health has listed them
        self.closed = threading.Event()  # close(): the stream's reader and the panel's sender stop
        self._local = threading.local()
        shots.mkdir(parents=True, exist_ok=True)

    # ------------------------------------------------------------------ the agent

    def _connection(self, fresh: bool) -> http.client.HTTPConnection:
        c = getattr(self._local, "conn", None)
        if c is not None and (fresh or time.monotonic() - self._local.used > IDLE):
            c.close()
            c = None
        if c is None:
            c = http.client.HTTPConnection(self.host, self.port, timeout=self.timeout)
            self._local.conn = c
        self._local.used = time.monotonic()
        return c

    def _call(self, method: str, path: str, body: dict | None = None) -> dict:
        """One request on this thread's connection. A question is asked once more on a new connection when the
        kept one turns out to be closed; an action never is, since it may have run."""
        data = json.dumps(body).encode() if body is not None else None
        headers = {"Content-Type": "application/json"} if data is not None else {}
        if self.token:
            headers["Authorization"] = f"Bearer {self.token}"
        for attempt in (0, 1):
            c = self._connection(fresh=attempt > 0)
            try:
                c.request(method, path, body=data, headers=headers)
                r = c.getresponse()
                payload = r.read()
                kind = r.getheader("Content-Type", "")
                self.received = len(payload)
            except (http.client.HTTPException, ConnectionError):
                c.close()
                self._local.conn = None
                if attempt or method != "GET":
                    raise
                continue
            if r.status == 401:
                raise PermissionError("the agent refused the token")
            if kind == SQUARES:
                head, _, strip = payload.partition(b"\n")
                d = json.loads(head)
                (d["look"] if "look" in d else d)["strip"] = strip
                return d
            return json.loads(payload or b"{}")
        raise AssertionError("unreachable")

    def close(self) -> None:
        """Done with the agent: the /watch stream's reader stops reopening it (within a second, or when the stream
        next speaks), and lines for the conversation panel stop going out."""
        self.closed.set()
        self._chats.put({})

    def health(self) -> dict:
        """What the agent can and may do: its permissions ("missing" names the ones not granted), whether it is
        capturing the screen, the routes it serves (serves reads them)."""
        d = self._call("GET", "/health")
        if isinstance(d.get("routes"), list):
            self.routes = {str(r) for r in d["routes"]}
        return d

    def serves(self, name: str) -> bool:
        """Whether the agent serves what method `name` asks it (ROUTES): yes until its /health has listed its routes,
        and for a method every agent serves."""
        return self.routes is None or name not in ROUTES or ROUTES[name] in self.routes

    # ------------------------------------------------------------- the user's menu

    def inbox(self, after: int) -> tuple[int, list[dict]] | None:
        """What the user did in the agent's menu since event `after` (-1: none yet, from now on), waiting a while for
        some: (the last event's number, the events). None from an agent without a menu to read (an older one)."""
        try:
            d = self._call("GET", f"/inbox?after={after}")
        except json.JSONDecodeError:
            return None
        if "events" not in d:
            return None
        return int(d["seq"]), list(d["events"])

    def providers(self, status: dict) -> None:
        """The providers the user can pick and the model in use, for the agent's menu."""
        self._call("POST", "/show", {"providers": status})

    def sign_in(self, url: str, port: int, path: str) -> None:
        """Open a sign-in page in the browser on the agent's machine, its answer caught there on 127.0.0.1:port at
        `path` and handed on through the inbox ({"kind": "signin", "query"})."""
        d = self._call("POST", "/signin", {"url": url, "port": port, "path": path})
        if not d.get("ok"):
            raise RuntimeError(d.get("error") or "the agent could not open the sign-in page")

    # --------------------------------------------------------------- observing

    def _ask(self) -> dict:
        """How the picture is wanted, for /observe's query and a look's body."""
        if self.push:
            self._watch()
        return {**({"format": "jpeg"} if self.jpeg else {}), **({"width": self.width} if self.width else {}),
                **({"tiles": 1, "base": self.canvas.frame, "codec": self.codec} if self.tiles else {}),
                **({"push": 1} if self.push else {}), **({"check": 1} if self.check else {})}

    def observe(self, obs_id: str, t: float) -> Observation:
        with self._pictures:
            for attempt in (0, 1):
                q = {**self._ask(), **({"elements": 1} if self.elements else {})}
                path = "/observe" + ("?" + urllib.parse.urlencode(q) if q else "")
                d = self._call("GET", path)
                try:
                    return self._reading(obs_id, t, d)
                except ValueError:               # squares for a picture the canvas no longer holds: all of them
                    if attempt:
                        raise
            raise AssertionError("unreachable")

    # ------------------------------------------------------------- the stream

    def _watch(self) -> None:
        """The /watch stream's reader, started once; the first time, wait for its first picture."""
        if self._watcher is not None:
            return
        self._watcher = threading.Thread(target=self._read_stream, name="mac-watch", daemon=True)
        self._watcher.start()
        with self._canvas:
            self._canvas.wait_for(lambda: self.canvas.frame != 0 or not self.push, timeout=FIRST_PICTURE)

    def _read_stream(self) -> None:
        """Read the stream for as long as the process runs, opening it again a second after it breaks (the agent
        then starts again from every square). An agent without the stream: pictures come in the answers."""
        q = {**({"width": self.width} if self.width else {}), "codec": self.codec, **({"check": 1} if self.check else {})}
        path = "/watch?" + urllib.parse.urlencode(q)
        while not self.closed.is_set():
            c = http.client.HTTPConnection(self.host, self.port, timeout=30)   # heartbeats come every 5 s
            try:
                c.request("GET", path, headers={"Authorization": f"Bearer {self.token}"} if self.token else {})
                r = c.getresponse()
                if r.status == 404:
                    with self._canvas:
                        self.push = False
                        self._canvas.notify_all()
                    return
                if r.status != 200:
                    raise ConnectionError(f"/watch answered {r.status}")
                while not self.closed.is_set():
                    n = int.from_bytes(_exactly(r, 4), "big")
                    if n:
                        head, _, strip = _exactly(r, n).partition(b"\n")
                        self._put(json.loads(head), strip, "push")
            except (OSError, http.client.HTTPException, ValueError, RuntimeError):
                pass
            finally:
                c.close()
            self.closed.wait(1.0)

    def _put(self, d: dict, strip: bytes, via: str) -> None:
        """Squares onto the canvas, checked by their sum when they carry one."""
        with self._canvas:
            pixels = self.canvas.put(d, strip)
            self.squares.append({"tiles": d["tiles"] if d["tiles"] == "all" else len(d["tiles"]),
                                 "bytes": len(strip), "via": via})
            if "sum" in d and zlib.crc32(np.ascontiguousarray(pixels)) != d["sum"]:
                self.canvas.frame = 0
                raise RuntimeError("the squares put back do not make the agent's picture")
            self._canvas.notify_all()

    def _picture(self, d: dict) -> bytes:
        """The picture an answer carries: whole as the agent wrote it, its squares put back here, or (pushed) the
        canvas once the stream has brought that picture; written as the model gets it."""
        if "tiles" not in d and not d.get("pushed"):
            return base64.b64decode(d["image"])
        if "tiles" in d:
            self._put(d, d.get("strip", b""), "answer")
        with self._canvas:
            if not self._canvas.wait_for(lambda: self.canvas.frame >= int(d["frame"]), timeout=10.0):
                raise ValueError(f"picture {d['frame']} did not come on the stream")
            pixels = self.canvas.pixels()
            return jpeg_bytes(pixels) if self.jpeg else png_bytes(pixels)

    def _reading(self, obs_id: str, t: float, d: dict) -> Observation:
        picture = self._picture(d)
        path = self.shots / (obs_id + (".jpg" if picture[:2] == b"\xff\xd8" else ".png"))
        path.write_bytes(picture)
        windows = tuple(Window(str(v["id"]), str(v.get("app", "")), str(v.get("title", "")),
                               Rect(float(v["x"]), float(v["y"]), float(v["w"]), float(v["h"])))
                        for v in d.get("windows") or ())
        w, h = d["screen"]
        return Observation(obs_id, t, str(d.get("clock", "")), str(d.get("tz", "")), str(d.get("frontmost", "")),
                           str(d.get("focused", "")), windows,
                           tuple(_element(e) for e in d.get("elements") or ()),
                           Screen(float(w), float(h), float(d.get("scale", 1.0))), str(path))

    def focused_id(self) -> str:
        return str(self._call("GET", "/focus").get("window", ""))

    def elements_at(self, x: float, y: float) -> list[Element]:
        """The controls at a point of the screen, the deepest first, up to their window, as the agent reads them
        from Accessibility; none when it may not."""
        d = self._call("GET", f"/element?x={int(x)}&y={int(y)}")
        self.lookups.append(d.get("ms"))
        return element_path(d)

    def near(self, x: float, y: float, reach: float) -> list[Element]:
        """What says something (a text, a title, a description) within `reach` points of a point of the screen, with
        its frame, as the agent reads it from Accessibility; none when it may not."""
        d = self._call("GET", f"/near?x={int(x)}&y={int(y)}&reach={int(reach)}")
        self.lookups.append(d.get("ms"))
        return [_element({"ref": "", **e}) for e in d.get("near") or []]

    def user_hand(self, after: int) -> tuple[int, int] | None:
        """How many times the user has moved the pointer, clicked, scrolled or typed while the agent was not acting,
        and how many of those were clicks, scrolls or keys: answered once the first is more than `after` (at once for
        -1), or when the agent's 20 s wait is over."""
        return hand_counts(self._call("GET", f"/user?after={after}"))

    def user_escapes(self, after: int) -> tuple[int, int] | None:
        """How many times the user has pressed Esc (the agent's own presses left out) and how many of those presses
        were the second of two within half a second (Esc twice): answered once the presses are more than `after`
        (at once for -1), or when the agent's 20 s wait is over. None when the agent cannot hear keys (Input
        Monitoring not allowed)."""
        return esc_counts(self._call("GET", f"/esc?after={after}"))

    # ------------------------------------------------------------------ acting

    def _show(self, a: Action) -> dict:
        """The overlay for an action: its label, and a ring where it lands when it lands on a point."""
        if not self.overlay:
            return {}
        show: dict = {"state": Overlay.ACTING, "status": tr(Overlay.ACTING),
                      "label": caption(a.kind, a.target, a.args, a.label)}
        if "x" in a.args and "y" in a.args:
            show["ring"] = [float(a.args["x"]), float(a.args["y"])]
        elif a.frame is not None:
            show["box"] = [a.frame.x, a.frame.y, a.frame.w, a.frame.h]
        return {"show": show}

    def _run(self, body: dict) -> dict:
        d = self._call("POST", "/run", body)
        if d.get("ok"):
            self.waits.append({"waited": float(d.get("waited", 0.0)), "changed": bool(d.get("changed")),
                               "grabs": d.get("grabs"), **({"ms": d["look"].get("ms")} if "look" in d else {}),
                               **(d.get("phases") or {})})
        return d

    def execute(self, a: Action, rest: bool = True) -> tuple[str, str]:
        """Run one action and, with `rest`, wait for the screen to come to rest; ("done", "") or ("failed", why). A
        wait ends as soon as the screen changes."""
        if a.kind == "wait":
            d = self._run({"watch": float(a.args.get("seconds", 1.0))})
        else:
            d = self._run({"action": _wire(a), "settle": rest, **self._show(a)})
        return ("done", "") if d.get("ok") else ("failed", str(d.get("error", ""))[-300:])

    def execute_look(self, a: Action, obs_id: str, t: float) -> tuple[str, str, Observation | None]:
        """Run one action and look at the screen as soon as it has taken effect, before it has come to rest
        (settled() then says whether it moved on from that look). A wait runs as execute() runs it, with no look."""
        if a.kind == "wait":
            return (*self.execute(a), None)
        with self._pictures:
            d = self._run({"action": _wire(a), "look": True, **self._ask(), **self._show(a)})
            if not d.get("ok"):
                return "failed", str(d.get("error", ""))[-300:], None
            try:
                return "done", "", self._reading(obs_id, t, d["look"])
            except ValueError:                   # the look's squares no longer fit: the screen as it is now
                self.canvas.frame = 0
        return "done", "", self.observe(obs_id, t)

    def settled(self) -> bool:
        """Once the screen has come to rest after the last look: whether it moved on from what the look showed."""
        d = self._call("GET", "/settled")
        self.rests.append({k: d.get(k) for k in ("moved", "waited", "changed", "grabs")})
        return bool(d.get("moved", True))

    def chat(self, who: str, text: str, key: str = "", detail: str = "", tone: str = "") -> None:
        """A line in the conversation panel on the screen: the user's words ("user", each piece of talk with a
        `key` of its own, sent again as more words come; the panel shows the pieces said one after another in one
        line until another line comes between), what the assistant does or says ("assistant", with `detail` under
        it; the same `key` again rewrites that line where it is), or how things stand ("note", its `tone` one of TONES or none). Lines go out in order, on a thread of
        their own."""
        line = {"who": who, "text": text, "key": key, "detail": detail, "tone": tone}
        self._shown_in_order({"chat": {k: v for k, v in line.items() if v}})

    def voice(self, speaking: bool) -> None:
        """Whether the user is speaking, as the recognizer hears them apart from what the computer plays: the agent's icon
        moves with their voice alone."""
        self._shown_in_order({"voice": speaking})

    def _shown_in_order(self, what: dict) -> None:
        if not self.overlay:
            return
        self._chats.put(what)
        with self._subtitle_lock:                       # one sender, or two could swap lines
            start, self._chatting = not self._chatting, True
        if start:
            threading.Thread(target=self._send_chats, daemon=True).start()

    def _send_chats(self) -> None:
        while True:
            what = self._chats.get()
            if self.closed.is_set():
                return
            try:
                self._call("POST", "/show", what)
            except Exception:
                pass

    def listen(self, on: bool, unless_within: float | None = None) -> None:
        """Start or stop hearing the user (the agent's icon shows it): not heard, the microphone carries silence.
        A stop with `unless_within` leaves the user heard if they asked to be in the last that many seconds."""
        self._call("POST", "/listen", {"on": on} if unless_within is None else {"on": on, "unless_within": unless_within})

    def hears(self) -> bool:
        """Whether the user is heard as it stands."""
        return self._call("GET", "/listen").get("hears") is not False

    def subtitle(self, text: str) -> None:
        """The subtitle at the bottom of the screen: the words heard so far. Only the latest goes out: words that
        come while one is on its way replace each other."""
        if not self.overlay:
            return
        with self._subtitle_lock:
            sending, self._subtitle = self._subtitle is not None, text
        if sending:
            return
        while True:
            with self._subtitle_lock:
                text = self._subtitle
            try:
                self._call("POST", "/show", {"caption": text[-SUBTITLE_CHARS:]})
            except Exception:
                pass
            with self._subtitle_lock:
                if self._subtitle == text:
                    self._subtitle = None
                    return

    def show(self, e: Show) -> None:
        """The core's overlay content: its status line (its id, which the agent's state reads, and the line in the
        user's language), and the target it is about to act on."""
        if not self.overlay:
            return
        body: dict = {"state": e.status, "status": tr(e.status), "label": e.label}
        if e.frame is not None:
            body["box"] = [e.frame.x, e.frame.y, e.frame.w, e.frame.h]
        try:
            self._call("POST", "/show", body)
        except (ConnectionError, TimeoutError):
            # The agent is gone (quit from the menu bar): the run learns of it on its own and ends; an overlay line
            # that finds no agent is nothing to report.
            pass


def _exactly(r: http.client.HTTPResponse, n: int) -> bytes:
    """n bytes from a response, however its chunks fall; ConnectionError when it ends first."""
    out = b""
    while len(out) < n:
        got = r.read(n - len(out))
        if not got:
            raise ConnectionError("the stream ended")
        out += got
    return out
