"""The hands and eyes in OSWorld's Ubuntu guest: a small resident server on its X11 desktop. On a desktop of the user's own
the work is kalino-agent's (src/, in Rust).

The host sends each action as a few lines of pyautogui code (written by crates/desktop/src/osworld.rs, the
one place that maps actions to input events); this process runs them in its own namespace, where pyautogui is
already loaded, so an action costs the event itself instead of starting a Python and importing pyautogui every
time. After an action it can watch the screen and answer once the screen has changed and come to rest, instead of
after a fixed pause; a wait ends as soon as the screen changes. It learns when the screen is being redrawn from X's
DAMAGE extension, and grabs the screen to compare only once the redrawing has stopped. With look it answers sooner, with the screen as it
stands once the action has taken effect, and goes on watching: /settled then says whether the screen moved on from
that look before it came to rest (the host plans on the look meanwhile). A change inside a box smaller than SMALL (a
blinking caret, the clock's digits) does not count. It also reads the screen for the host in one call: the picture
(with the pointer drawn in, as OSWorld's own server draws it), the windows, the focused window and the clock, all
read from X directly. Between actions it watches the pointer: when it moves away from where the last action left
it, the user has taken the mouse, and /user answers. The executor asks for the focused window right before every
action. A test VM uploads and starts it at boot.

    python3 agent.py [port] [--host 127.0.0.1] [--token-file F]    # Pillow, python-xlib and pyautogui, as the guest has

It listens on 127.0.0.1 unless told otherwise (in a VM, --host 0.0.0.0 so the host's port forward reaches it); with
--token-file every request must carry "Authorization: Bearer <the file's text>". Esc is heard through the X server's
RECORD extension, which reports every key the server takes without grabbing the keyboard; an Esc that an action of
ours presses (up to OWN_GRACE seconds after the action) is not the user's.

POST /run      {"code": "...", "settle": true}  ->  {"ok": true, "waited": s, "changed": bool} or {"ok": false, ...}
               {"code": "", "watch": 2.0}        a wait that ends as soon as the screen changes and comes to rest
               {"code": "...", "look": true}     answers once the action has taken effect, before the screen has
                                                 come to rest, with "look": the screen as /observe gives it
                                                 ("format": "jpeg" for it as JPEG, "width": N for it shrunk to
                                                 N pixels wide)
GET  /settled                                   ->  {"moved": bool, ...} once the screen has come to rest after the
                                                    last look: whether it moved on from what the look showed
GET  /observe[?format=jpeg][&width=N]            ->  {"image": base64, "format": "png" | "jpeg", "screen": [w, h],
                                                     "focused", "windows": [...], "clock", "tz"}  (the picture
                                                     shrunk to N pixels wide; "screen" is the screen's own size)
GET  /focus                                     ->  {"window": "0x04400008"} ("" when no window has the focus)
GET  /element?x=X&y=Y                           ->  {"path": [[role, name], ...], "ms": ...}: the accessible objects
                                                    at that point, the deepest first, up to the window, read from
                                                    AT-SPI ("missing": "atspi" when this desktop has none)
GET  /user?after=N                              ->  {"moves": n, "at": wall clock} once the user has moved the
                                                    pointer more than N times (waits up to 20 s)
GET  /esc?after=N                               ->  {"escapes": n, "twice": m, "at": wall clock} once the user has
                                                    pressed Esc more than N times; m of the presses came within TWICE
                                                    seconds of the one before (Esc twice). Waits up to 20 s; "escapes"
                                                    is null when the X server has no RECORD extension to hear keys with
GET  /health                                    ->  {"ok": true, "redraws": bool, "native": bool}  (whether settle waits
                                                    on DAMAGE; whether the C helper grabs and writes JPEG)
"""
from __future__ import annotations

import argparse
import base64
import ctypes
import datetime
import io
import json
import os
import platform
import re
import select
import signal
import subprocess
import sys
import threading
import time
import traceback
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pyautogui
import pyperclip
from PIL import Image, ImageChops, ImageGrab
from Xlib import XK, X, Xatom, display
from Xlib.ext import record
from Xlib.protocol import rq

DISPLAY = os.environ.get("DISPLAY", ":0")
sys.path.insert(0, "/home/user/server")          # OSWorld's server: its pointer reader, as its screenshots use
try:
    from pyxcursor import Xcursor
    _POINTER = Xcursor()
except Exception:                                # no such server here, or no XFIXES: pictures without the pointer
    _POINTER = None


class Native:
    """native/osdshot.c, built for this machine (libosdshot-<machine>.so, beside this file as a test VM
    gets it, or in native/): grabs the screen through X's shared memory, compares two grabs and writes the JPEG,
    coding again only the rows of blocks that changed since the last one. Its frames are numpy arrays, height x
    width x 4 (blue, green, red and a pad byte), never changed once grabbed. OSD_NATIVE=0 leaves it out."""
    def __init__(self, path: str) -> None:
        import numpy                              # only with the helper: frames are its arrays
        lib = ctypes.CDLL(path)
        lib.osd_open.restype = ctypes.c_void_p
        lib.osd_open.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int]
        for f in (lib.osd_width, lib.osd_height):
            f.argtypes = [ctypes.c_void_p]
        lib.osd_grab.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
        lib.osd_changed.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_long]
        lib.osd_jpeg.restype = ctypes.c_long
        lib.osd_jpeg.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int,
                                 ctypes.POINTER(ctypes.c_void_p), ctypes.POINTER(ctypes.c_int)]
        lib.osd_free.argtypes = [ctypes.c_void_p]
        lib.osd_error.restype = ctypes.c_char_p
        lib.osd_error.argtypes = [ctypes.c_void_p]
        err = ctypes.create_string_buffer(256)
        self._h = lib.osd_open(DISPLAY.encode(), err, 256)
        if not self._h:
            raise RuntimeError(err.value.decode())
        self._lib, self._np = lib, numpy
        self.size = (lib.osd_width(self._h), lib.osd_height(self._h))
        self.coded = 0                            # rows of blocks the last JPEG coded again

    def _fail(self, what: str) -> RuntimeError:
        return RuntimeError(f"{what}: {self._lib.osd_error(self._h).decode()}")

    def grab(self):
        w, h = self.size
        a = self._np.empty((h, w, 4), self._np.uint8)
        if self._lib.osd_grab(self._h, a.ctypes.data):
            raise self._fail("grab")
        return a

    def changed(self, a, b, small: int) -> bool:
        return bool(self._lib.osd_changed(self._h, a.ctypes.data, b.ctypes.data, small))

    def jpeg(self, shot, x: int, y: int, pointer: bool) -> bytes:
        out, coded = ctypes.c_void_p(), ctypes.c_int()
        n = self._lib.osd_jpeg(self._h, shot.ctypes.data, x, y, int(pointer), ctypes.byref(out), ctypes.byref(coded))
        if n < 0:
            raise self._fail("jpeg")
        try:
            return ctypes.string_at(out, n)
        finally:
            self._lib.osd_free(out)
            self.coded = coded.value

    @staticmethod
    def image(shot) -> Image.Image:
        """A frame as Pillow's RGB picture."""
        h, w = shot.shape[:2]
        return Image.frombuffer("RGB", (w, h), shot.tobytes(), "raw", "BGRX", 0, 1)


def _native() -> Native | None:
    if os.environ.get("OSD_NATIVE", "1") == "0":
        return None
    here = os.path.dirname(os.path.abspath(__file__))
    name = f"libosdshot-{platform.machine()}.so"
    for path in (os.path.join(here, name), os.path.join(here, "native", name)):
        if os.path.exists(path):
            try:
                return Native(path)
            except Exception as e:                # no X shared memory, say: Pillow then, as before
                print(f"native helper left out: {e}", file=sys.stderr)
                return None
    return None


_NATIVE = _native()


def type_text(text: str) -> None:
    """Type `text` (the host's "type" action). ASCII is typed but for '<', which pyautogui shifts to the key X names
    "less" and this keymap shifts that to '>', so it goes as shift+comma; anything beyond ASCII is pasted from the
    clipboard."""
    if text.isascii():
        for k, piece in enumerate(text.split("<")):
            if k:
                pyautogui.hotkey("shift", ",")
            if piece:
                pyautogui.typewrite(piece)
    else:
        pyperclip.copy(text)
        pyautogui.hotkey("ctrl", "v")


pyautogui.FAILSAFE = False
pyautogui.PAUSE = 0.0
NAMESPACE = {"pyautogui": pyautogui, "type_text": type_text}
LOCK = threading.Lock()          # one action or reading at a time, in the order they come
_X = display.Display()
_ROOT = _X.screen().root
_ATOM = {name: _X.intern_atom(name) for name in ("_NET_ACTIVE_WINDOW", "_NET_CLIENT_LIST", "_NET_WM_NAME",
                                                  "_NET_WM_DESKTOP", "UTF8_STRING", "_NET_CLIENT_LIST_STACKING",
                                                  "_NET_CURRENT_DESKTOP")}
POLL = 0.02          # settle without DAMAGE: how often the screen is looked at (a look costs about 11 ms)
REST = 0.15          # settle: unchanged this long after a change counts as at rest
NO_CHANGE = 0.4      # settle: give up waiting for a change after this long
LONGEST = 1.5        # settle: answer by then whatever the screen does
LOOK_REST = 0.05     # look: unchanged this long after a change, the screen is shown before it has come to rest
LOOK_NO_CHANGE = 0.1 # look: no change this long, the screen is shown as it is
AFTER_LOOK_NO_CHANGE = 0.8   # after a look: no change this long counts as at rest. The host's plan from the look
                             # takes about as long, so waiting this long costs nothing, and a menu or a dialog that
                             # opens slowly is still seen (with a fixed pause the screen is looked at after 0.6 s)
SMALL = 32 * 32      # settle: a change inside a smaller box is not a change (a blinking caret, the clock's digits)
JPEG_QUALITY = 95    # the picture as JPEG, when the host asks for it
SHRINK = Image.BICUBIC   # the picture shrunk to the width the host asks for, resampled as Qwen's processor does
WATCH = 0.03         # how often the pointer is looked at between actions
MOVED = 3            # pixels the pointer may be away from where the last action left it
_USER = {"moves": 0, "at": None}
_USER_CHANGED = threading.Condition()
_ESC = {"escapes": None, "twice": None, "at": None}   # None until the key watcher is listening
_ESC_CHANGED = threading.Condition()
TWICE = 0.5          # seconds within which a second press of Esc makes it Esc twice (as on the Mac)
_LAST_ESC = [float("-inf")]                      # when (monotonic) the press that may start a pair came
_OWN_ESC = [0.0]                                  # until when (monotonic) an Esc the server takes is ours
OWN_GRACE = 0.5      # seconds after an action that presses Esc during which an Esc still counts as the action's
TOKEN = [""]
_PLACED = [pyautogui.position()]                 # where the last action left the pointer


class Redraws:
    """The screen's redraws as X's DAMAGE extension reports them, read by a thread of its own on an X connection of
    its own: how many so far and when the latest came. Waiting on them costs nothing, where looking at the screen
    costs a grab and a comparison, so with them settle looks only once the screen has stopped being redrawn."""
    def __init__(self) -> None:
        x11, xd = ctypes.CDLL("libX11.so.6"), ctypes.CDLL("libXdamage.so.1")
        x11.XOpenDisplay.restype = ctypes.c_void_p
        x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
        for f in (x11.XDefaultRootWindow, x11.XConnectionNumber, x11.XPending):
            f.argtypes = [ctypes.c_void_p]
        x11.XDefaultRootWindow.restype = ctypes.c_ulong
        x11.XNextEvent.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
        x11.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
        xd.XDamageQueryExtension.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_int),
                                             ctypes.POINTER(ctypes.c_int)]
        xd.XDamageCreate.restype = ctypes.c_ulong
        xd.XDamageCreate.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int]
        self._x11, self._dpy = x11, x11.XOpenDisplay(None)
        if not self._dpy:
            raise RuntimeError("no display")
        event, error = ctypes.c_int(), ctypes.c_int()
        if not xd.XDamageQueryExtension(self._dpy, ctypes.byref(event), ctypes.byref(error)):
            raise RuntimeError("no DAMAGE extension")
        self._event = event.value                                              # XDamageNotify
        xd.XDamageCreate(self._dpy, x11.XDefaultRootWindow(self._dpy), 0)      # XDamageReportRawRectangles
        x11.XSync(self._dpy, 0)
        self.count, self.at = 0, time.monotonic()
        self._new = threading.Condition()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self) -> None:
        fd, buf = self._x11.XConnectionNumber(self._dpy), (ctypes.c_long * 24)()     # an XEvent
        kind = ctypes.cast(buf, ctypes.POINTER(ctypes.c_int))
        while True:
            select.select([fd], [], [], 1.0)
            n = 0
            while self._x11.XPending(self._dpy):
                self._x11.XNextEvent(self._dpy, buf)
                n += kind[0] == self._event
            if n:
                with self._new:
                    self.count += n
                    self.at = time.monotonic()
                    self._new.notify_all()

    def wait(self, count: int, timeout: float) -> None:
        """Until a redraw beyond the first `count`, or `timeout` seconds."""
        with self._new:
            self._new.wait_for(lambda: self.count != count, timeout=max(timeout, 0.0))


try:
    _REDRAWS: Redraws | None = Redraws()
except Exception:                                # no libXdamage or no extension: settle looks every POLL instead
    _REDRAWS = None


def _redraws() -> int:
    """How many redraws so far: read before a grab, the grab shows at least these."""
    return _REDRAWS.count if _REDRAWS is not None else 0


def focused() -> str:
    prop = _ROOT.get_full_property(_ATOM["_NET_ACTIVE_WINDOW"], X.AnyPropertyType)
    wid = int(prop.value[0]) if prop is not None and len(prop.value) else 0
    return f"0x{wid:08x}" if wid else ""


def windows() -> list[dict]:
    """What `wmctrl -lxG` lists: every managed window, its class, title and place on the screen."""
    prop = _ROOT.get_full_property(_ATOM["_NET_CLIENT_LIST"], X.AnyPropertyType)
    out = []
    for wid in (prop.value if prop is not None else []):
        w = _X.create_resource_object("window", wid)
        try:
            cls = w.get_wm_class() or ("", "")
            name = w.get_full_property(_ATOM["_NET_WM_NAME"], _ATOM["UTF8_STRING"])
            title = name.value if name is not None else (w.get_wm_name() or "")
            title = title.decode("utf-8", "replace") if isinstance(title, bytes) else str(title)
            g = w.get_geometry()
            at = w.translate_coords(_ROOT, 0, 0)
            desk = w.get_full_property(_ATOM["_NET_WM_DESKTOP"], Xatom.CARDINAL)
        except Exception:                        # closed while being read
            continue
        out.append({"id": f"0x{wid:08x}", "class": f"{cls[0]}.{cls[1]}", "title": title,
                    "x": -at.x, "y": -at.y, "w": g.width, "h": g.height,
                    "desktop": _signed(int(desk.value[0])) if desk is not None and len(desk.value) else 0})
    return out


def window_at(x: int, y: int) -> str:
    """The title of the topmost window on this desktop that holds the point ("" for none): the window a click there
    lands in."""
    prop = _ROOT.get_full_property(_ATOM["_NET_CLIENT_LIST_STACKING"], X.AnyPropertyType)
    cur = _ROOT.get_full_property(_ATOM["_NET_CURRENT_DESKTOP"], Xatom.CARDINAL)
    here = int(cur.value[0]) if cur is not None and len(cur.value) else 0
    by_id = {w["id"]: w for w in windows()}
    for wid in reversed(prop.value if prop is not None else []):       # top of the stack first
        w = by_id.get(f"0x{wid:08x}")
        if w and w["desktop"] in (here, -1) and w["x"] <= x < w["x"] + w["w"] and w["y"] <= y < w["y"] + w["h"]:
            return w["title"]
    return ""


# The accessible objects at a point, read from AT-SPI by a resident helper in the system's own Python, which has the
# GObject bindings (python3-gi, gir1.2-atspi-2.0) that a project's environment usually lacks. It answers a line
# "x y title" with the objects at the point in the window of that title (the active one, or any, when no title
# matches): the deepest first, up to the window.
A11Y_HELPER = r"""
import json, sys
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi

SCREEN = Atspi.CoordType.SCREEN


def holds(acc, x, y):
    try:
        c = acc.get_component_iface()
        return c is not None and c.contains(x, y, SCREEN)
    except Exception:
        return False


def window(x, y, title):
    found = []
    desk = Atspi.get_desktop(0)
    for i in range(desk.get_child_count()):
        app = desk.get_child_at_index(i)
        for j in range(app.get_child_count() if app is not None else 0):
            w = app.get_child_at_index(j)
            if w is None or not holds(w, x, y):
                continue
            try:
                states = w.get_state_set()
                if states.contains(Atspi.StateType.SHOWING):
                    found.append((w.get_name() != title, not states.contains(Atspi.StateType.ACTIVE), len(found), w))
            except Exception:
                continue
    return min(found)[3] if found else None


def path(x, y, title):
    w = window(x, y, title)
    chain = [w] if w is not None else []
    while chain:
        try:
            c = chain[-1].get_component_iface()
            child = c.get_accessible_at_point(x, y, SCREEN) if c is not None else None
        except Exception:
            child = None
        if child is None or len(chain) > 64:
            break
        chain.append(child)
    return [[a.get_role_name() or "", a.get_name() or ""] for a in reversed(chain)]


print(json.dumps({"ready": True}), flush=True)
for line in sys.stdin:
    try:
        x, y, title = line.rstrip("\n").split(" ", 2)
        out = {"path": path(int(x), int(y), json.loads(title))}
    except Exception as e:
        out = {"path": [], "error": str(e)[:200]}
    print(json.dumps(out, ensure_ascii=False), flush=True)
"""
A11Y_PYTHONS = ("/usr/bin/python3", sys.executable)
A11Y_RETRY = 60.0    # a helper that would not start is tried again after this long
A11Y_WAIT = 1.0      # the longest an answer may take; a helper that takes longer is ended and started again
_A11Y: dict = {"proc": None, "tried": -A11Y_RETRY}


def _a11y_line(proc: subprocess.Popen, timeout: float) -> dict:
    ready, _, _ = select.select([proc.stdout], [], [], timeout)
    line = proc.stdout.readline() if ready else ""
    try:
        return json.loads(line) if line else {}
    except ValueError:
        return {}


def _a11y() -> subprocess.Popen | None:
    proc = _A11Y["proc"]
    if proc is not None and proc.poll() is None:
        return proc
    _A11Y["proc"] = None
    if time.monotonic() - _A11Y["tried"] < A11Y_RETRY:
        return None
    _A11Y["tried"] = time.monotonic()
    for py in dict.fromkeys(A11Y_PYTHONS):
        if not os.path.exists(py):
            continue
        proc = subprocess.Popen([py, "-c", A11Y_HELPER], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, text=True, bufsize=1)
        if _a11y_line(proc, 5.0).get("ready"):
            _A11Y["proc"] = proc
            return proc
        proc.kill()
    return None


def element_at(x: int, y: int) -> dict:
    """The accessible objects at a point, the deepest first (see A11Y_HELPER), and how long reading them took."""
    t0 = time.monotonic()
    proc = _a11y()
    if proc is None:
        return {"path": [], "missing": "atspi"}
    proc.stdin.write(f"{x} {y} {json.dumps(window_at(x, y))}\n")
    proc.stdin.flush()
    out = _a11y_line(proc, A11Y_WAIT)
    if not out:
        proc.kill()
        _A11Y["proc"], out = None, {"path": [], "error": "no answer"}
    return {**out, "ms": round((time.monotonic() - t0) * 1000, 1)}


def _signed(n: int) -> int:
    return n - (1 << 32) if n >= 1 << 31 else n          # "all desktops" is 0xFFFFFFFF, wmctrl's -1


def grab():
    """The screen now: the helper's frame when it is in use, else Pillow's picture."""
    if _NATIVE is not None:
        return _NATIVE.grab()
    try:
        return ImageGrab.grab(xdisplay=DISPLAY)
    except Exception:                            # a Pillow built without XCB
        return pyautogui.screenshot()


_SEEN: list = [None, 0]  # the screen as the last /observe saw it, pointer left out: what the model last decided
                         # on; and the redraws that frame shows


def picture(shot=None, seen: int = 0, fmt: str = "png", width: int = 0) -> bytes:
    """The screen (a frame already grabbed, showing `seen` redraws, or a new one) as OSWorld's server shows it: the
    pointer image pasted at the pointer, as PNG, or as JPEG when `fmt` says so (about 6 ms against about 70 for
    the PNG, a sixth of the bytes); shrunk to `width` pixels wide when that is narrower than the screen. With the
    helper a whole-size JPEG is written by it (the same pixels, the rows that stayed copied from the last one)."""
    if shot is None:
        seen = _redraws()
        shot = grab()
    if _NATIVE is not None:
        _SEEN[0], _SEEN[1] = shot, seen           # the helper's frames are never changed in place
        if fmt == "jpeg" and not 0 < width < shot.shape[1]:
            x, y = pyautogui.position()
            return _NATIVE.jpeg(shot, x, y, _POINTER is not None)
        shot = Native.image(shot)
    else:
        shot = shot.copy()
        _SEEN[0], _SEEN[1] = shot.copy(), seen
    if _POINTER is not None:
        try:
            img = Image.fromarray(_POINTER.getCursorImageArrayFast())
            x, y = pyautogui.position()
            shot.paste(img, (x, y), img)
        except Exception:
            pass
    if 0 < width < shot.width:
        shot = shot.resize((width, round(shot.height * width / shot.width)), SHRINK)
    buf = io.BytesIO()
    if fmt == "jpeg":
        shot.save(buf, format="JPEG", quality=JPEG_QUALITY, subsampling=0)     # 4:4:4, colour kept at every pixel
    else:
        shot.save(buf, format="PNG", compress_level=1)
    return buf.getvalue()


def _changed(a, b) -> bool:
    if _NATIVE is not None:
        return _NATIVE.changed(a, b, SMALL)
    box = ImageChops.difference(a, b).getbbox()
    return box is not None and (box[2] - box[0]) * (box[3] - box[1]) >= SMALL


class Rest:
    """The screen after an action, watched from `before` (a frame showing `seen` redraws) until it comes to rest.
    until() can be asked twice: first with short bounds (a look before the screen has come to rest), then with the
    usual ones, going on from there. With DAMAGE the screen is looked at only once it has gone `rest` without a
    redraw (and when the time is up while it is still being redrawn); without, every POLL."""
    def __init__(self, before, seen: int = 0):
        self.t0 = time.monotonic()
        self.last, self.since, self.changed, self.seen, self.grabs = before, self.t0, False, seen, 0
        self.latest = before     # the last frame grabbed: what a look shows, small changes and all (`last` is the
        #                          last frame that changed from the one before it)

    def _look(self, count: int, at: float) -> None:
        now = grab()
        self.seen, self.grabs, self.latest = count, self.grabs + 1, now
        if _changed(now, self.last):
            self.last, self.since, self.changed = now, at, True

    def until(self, rest: float, no_change: float, longest: float) -> float:
        if _REDRAWS is None:
            return self._polled(rest, no_change, longest)
        while True:
            t = time.monotonic()
            waited = t - self.t0
            count, at = _REDRAWS.count, _REDRAWS.at
            if waited >= longest:
                if count != self.seen:
                    self._look(count, at)
                return round(waited, 3)
            if count != self.seen:                       # redrawn since the last look at it
                if t - at >= rest:
                    self._look(count, at)
                else:
                    _REDRAWS.wait(count, min(at + rest, self.t0 + longest) - t)
                continue
            if (self.changed and t - self.since >= rest) or (not self.changed and waited >= no_change):
                return round(waited, 3)
            _REDRAWS.wait(count, min(self.since + rest if self.changed else self.t0 + no_change,
                                     self.t0 + longest) - t)

    def _polled(self, rest: float, no_change: float, longest: float) -> float:
        while True:
            time.sleep(POLL)
            now = grab()
            t = time.monotonic()
            self.grabs, self.latest = self.grabs + 1, now
            if _changed(now, self.last):
                self.last, self.since, self.changed = now, t, True
            waited = t - self.t0
            if ((self.changed and t - self.since >= rest) or (not self.changed and waited >= no_change)
                    or waited >= longest):
                return round(waited, 3)


def settle(before, no_change: float = NO_CHANGE, longest: float = LONGEST,
           seen: int = 0) -> Rest:
    """Wait for the screen to change from `before` and come to rest; the Rest says how long and whether it changed."""
    r = Rest(before, seen)
    r.waited = r.until(REST, no_change, longest)
    return r


_RESTING: dict = {}      # the action whose screen is still coming to rest after a look: its thread and its answer


def _rest_after_look(r: Rest, look, done: threading.Event) -> None:
    """Go on watching after the look until the screen comes to rest; then whether it moved on from the look."""
    try:
        waited = r.until(REST, AFTER_LOOK_NO_CHANGE, LONGEST)
        _RESTING["answer"] = {"moved": _changed(r.latest, look), "waited": waited, "changed": r.changed,
                              "grabs": r.grabs}
    except Exception:
        _RESTING["answer"] = {"moved": True, "waited": 0.0, "changed": True}
    done.set()


def _rested() -> dict:
    """The answer for the last look, once its screen has come to rest (at once when there is none)."""
    done = _RESTING.get("done")
    if done is not None:
        done.wait(10.0)
    return _RESTING.get("answer") or {"moved": False, "waited": 0.0, "changed": False}


def _reading(shot=None, seen: int = 0, fmt: str = "png", width: int = 0) -> dict:
    """The screen for the host: the picture, the screen's own size, the windows, the focused window and the
    clock."""
    t0 = time.monotonic()
    image = picture(shot, seen, fmt, width)
    t1 = time.monotonic()
    return {"image": base64.b64encode(image).decode("ascii"), "format": "jpeg" if fmt == "jpeg" else "png",
            "screen": [_SEEN[0].shape[1], _SEEN[0].shape[0]] if _NATIVE is not None else list(_SEEN[0].size),
            "focused": focused(), "windows": windows(),
            "picture_ms": round((t1 - t0) * 1000, 1),
            "clock": datetime.datetime.now().astimezone().isoformat(timespec="seconds"),
            "tz": _timezone(), "ms": round((time.monotonic() - t0) * 1000, 1)}


def _run(code: str) -> None:
    """Run an action's code; an Esc it presses is not the user's, nor is where it leaves the pointer."""
    ours = re.search(r"escape", code) is not None
    if ours:
        _OWN_ESC[0] = float("inf")
    try:
        exec(code, NAMESPACE)
    finally:
        if ours:
            _OWN_ESC[0] = time.monotonic() + OWN_GRACE
        _PLACED[0] = pyautogui.position()


def _act_and_look(code: str, fmt: str = "png", width: int = 0) -> dict:
    """Run an action and look at the screen as soon as it has taken effect: once it has changed and held still for
    LOOK_REST, or not changed for LOOK_NO_CHANGE. A thread goes on watching until the screen comes to rest as
    settle() has it, and /settled says whether it moved on from the look. The look is read out before that thread
    starts, so the two do not take turns. Called holding LOCK."""
    t0 = time.monotonic()
    seen = _redraws()
    before = grab()
    t1 = time.monotonic()
    _run(code)
    t2 = time.monotonic()
    r = Rest(before, seen)
    waited = r.until(LOOK_REST, LOOK_NO_CHANGE, LONGEST)
    look, grabs, changed = r.latest, r.grabs, r.changed   # small changes too: a ticked box, a digit typed
    reading = _reading(look, r.seen, fmt, width)
    done = threading.Event()
    _RESTING.clear()
    _RESTING["done"] = done
    threading.Thread(target=_rest_after_look, args=(r, look, done), daemon=True).start()
    return {"ok": True, "waited": waited, "changed": changed, "grabs": grabs, "look": reading,
            "phases": {"before": round((t1 - t0) * 1000, 1), "act": round((t2 - t1) * 1000, 1)}}


class Handler(BaseHTTPRequestHandler):
    def _send(self, body: dict, status: int = 200) -> None:
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def _allowed(self) -> bool:
        if not TOKEN[0] or self.headers.get("Authorization", "") == f"Bearer {TOKEN[0]}":
            return True
        self._send({"error": "unauthorized"}, 401)
        return False

    def do_GET(self) -> None:
        if not self._allowed():
            return
        if self.path == "/focus":
            with LOCK:
                self._send({"window": focused()})
        elif self.path.split("?")[0] == "/observe":
            q = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            with LOCK:
                body = _reading(fmt=q.get("format", ["png"])[0], width=int(q.get("width", ["0"])[0]))
            self._send(body)
        elif self.path.split("?")[0] == "/element":
            q = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            with LOCK:
                body = element_at(int(float(q["x"][0])), int(float(q["y"][0])))
            self._send(body)
        elif self.path == "/settled":
            self._send(_rested())
        elif self.path.startswith("/user"):
            after = int(urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query).get("after", ["0"])[0])
            with _USER_CHANGED:
                _USER_CHANGED.wait_for(lambda: _USER["moves"] > after, timeout=20.0)
                body = dict(_USER)
            self._send(body)
        elif self.path.startswith("/esc"):
            after = int(urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query).get("after", ["0"])[0])
            with _ESC_CHANGED:
                _ESC_CHANGED.wait_for(lambda: (_ESC["escapes"] or 0) > after, timeout=20.0)
                body = dict(_ESC)
            self._send(body)
        elif self.path == "/health":
            self._send({"ok": True, "redraws": _REDRAWS is not None, "native": _NATIVE is not None})
        else:
            self._send({"error": "not found"}, 404)

    def do_POST(self) -> None:
        if not self._allowed():
            return
        if self.path != "/run":
            self._send({"error": "not found"}, 404)
            return
        req = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or b"{}")
        watch = float(req.get("watch", 0.0))
        try:
            with LOCK:
                _rested()                        # a screen still coming to rest after a look: that ends first
                if req.get("look") and not watch:
                    self._send(_act_and_look(req.get("code", ""), req.get("format", "png"),
                                             int(req.get("width", 0))))
                    return
                # A wait runs from the picture the model decided on: what changed meanwhile ends it at once.
                if watch and _SEEN[0] is not None:
                    before, seen = _SEEN
                elif req.get("settle") or watch:
                    seen = _redraws()
                    before = grab()
                _run(req.get("code", ""))
                body = {"ok": True, "waited": 0.0, "changed": False}
                if watch or req.get("settle"):   # a wait: until the screen changes, at most `watch` seconds
                    r = settle(before, watch, watch + LONGEST, seen) if watch else settle(before, seen=seen)
                    body.update(waited=r.waited, changed=r.changed, grabs=r.grabs)
            self._send(body)
        except Exception:
            self._send({"ok": False, "error": traceback.format_exc(limit=2)[-600:]})

    def log_message(self, *args) -> None:
        pass


def watch_pointer() -> None:
    """Between actions, a pointer that moves away from where the last action left it is the user's hand."""
    while True:
        time.sleep(WATCH)
        if not LOCK.acquire(blocking=False):     # an action or a reading is under way
            continue
        try:
            x, y = pyautogui.position()
            px, py = _PLACED[0]
            if abs(x - px) > MOVED or abs(y - py) > MOVED:
                _PLACED[0] = (x, y)
                with _USER_CHANGED:
                    _USER["moves"] += 1
                    _USER["at"] = time.time()
                    _USER_CHANGED.notify_all()
        except Exception:
            pass
        finally:
            LOCK.release()


def watch_esc() -> None:
    """The user's Esc, from the X server's RECORD extension: every key press the server takes, the keyboard left
    ungrabbed. Ends at once when the server has no RECORD (then /esc answers "escapes": null)."""
    try:
        control, data = display.Display(), display.Display()
        if not data.has_extension("RECORD"):
            return
        esc = control.keysym_to_keycode(XK.string_to_keysym("Escape"))
        ctx = data.record_create_context(0, [record.AllClients], [{
            "core_requests": (0, 0), "core_replies": (0, 0), "ext_requests": (0, 0, 0, 0),
            "ext_replies": (0, 0, 0, 0), "delivered_events": (0, 0), "device_events": (X.KeyPress, X.KeyPress),
            "errors": (0, 0), "client_started": False, "client_died": False}])
    except Exception:
        return

    def heard(reply) -> None:
        if reply.category != record.FromServer or reply.client_swapped or not reply.data:
            return
        rest = reply.data
        while rest:
            ev, rest = rq.EventField(None).parse_binary_value(rest, data.display, None, None)
            now = time.monotonic()
            if ev.type == X.KeyPress and ev.detail == esc and now > _OWN_ESC[0]:
                with _ESC_CHANGED:
                    _ESC["escapes"] += 1
                    if now - _LAST_ESC[0] < TWICE:
                        _ESC["twice"] += 1
                        _LAST_ESC[0] = float("-inf")         # a third press starts a pair of its own
                    else:
                        _LAST_ESC[0] = now
                    _ESC["at"] = time.time()
                    _ESC_CHANGED.notify_all()

    with _ESC_CHANGED:
        _ESC["escapes"] = _ESC["twice"] = 0
    try:
        data.record_enable_context(ctx, heard)
    except Exception:
        pass


def _timezone() -> str:
    try:
        with open("/etc/timezone") as f:
            return f.read().strip()
    except OSError:
        return ""


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("port", nargs="?", type=int, default=5055)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--token-file", default="")
    a = ap.parse_args()
    if a.token_file:
        with open(a.token_file) as f:
            TOKEN[0] = f.read().strip()
    threading.Thread(target=watch_pointer, daemon=True).start()
    threading.Thread(target=watch_esc, daemon=True).start()
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    ThreadingHTTPServer((a.host, a.port), Handler).serve_forever()
