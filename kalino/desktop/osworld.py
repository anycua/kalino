"""An Ubuntu desktop reached through OSWorld's in-guest server, the stand-in screen until a Mac is online.

The server (port 5000 in the guest, forwarded to this machine) returns screenshots and runs commands. Window
information comes from wmctrl and xprop, actions from pyautogui, run in the guest exactly as OSWorld's own agents
run them. Text that is not plain ASCII goes through the clipboard, because pyautogui only types keys it can name.
With the resident agent (client/linux/agent.py) the same picture and window list come back in one call, actions run
without starting a Python, and with `settle` an action returns once the screen has changed and come to rest
instead of after a fixed pause.
"""
from __future__ import annotations

import base64
import json
import re
import struct
import time
import urllib.parse
import urllib.request
from dataclasses import replace
from pathlib import Path

from ..base.protocol import (Action, Element, Observation, Rect, Screen, Window, element_path, esc_counts, hand_counts,
                             step_parts)

PRELUDE = "import pyautogui, time\npyautogui.FAILSAFE = False\n"
# pyautogui's names for the keys the model and the protocol use.
KEY_NAMES = {"cmd": "win", "command": "win", "super": "win", "meta": "win", "opt": "alt", "option": "alt",
             "control": "ctrl", "return": "enter", "esc": "escape", "del": "delete", "pgup": "pageup",
             "pgdn": "pagedown", "arrowup": "up", "arrowdown": "down", "arrowleft": "left", "arrowright": "right"}


def picture_size(data: bytes) -> tuple[int, int]:
    """Width and height of a PNG or a JPEG, from its header."""
    if data[:8] == b"\x89PNG\r\n\x1a\n":
        return struct.unpack(">II", data[16:24])
    if data[:2] == b"\xff\xd8":
        i = 2
        while i + 9 < len(data):
            if data[i] != 0xFF:
                raise ValueError("a JPEG without its frame header")
            marker, length = data[i + 1], struct.unpack(">H", data[i + 2:i + 4])[0]
            if 0xC0 <= marker <= 0xCF and marker not in (0xC4, 0xC8, 0xCC):       # a start of frame
                h, w = struct.unpack(">HH", data[i + 5:i + 9])
                return w, h
            i += 2 + length
    raise ValueError("neither a PNG nor a JPEG")


def _window(wid: str, cls: str, title: str, x, y, w, h) -> Window:
    """A window as wmctrl -lxG lists it: the class is "instance.Class", the app is the class."""
    app = cls.split(".")[-1] if "." in cls else cls
    return Window(_hex(wid), app, title, Rect(float(x), float(y), float(w), float(h)))


def _hex(wid: str) -> str:
    """One spelling for a window id: xprop writes 0x2a00003, wmctrl 0x02a00003."""
    try:
        n = int(wid, 16)
    except ValueError:
        return ""
    return f"0x{n:08x}" if n else ""


class OSWorldDesktop:
    def __init__(self, url: str, shots: Path, after: float = 0.5, timeout: float = 60.0, agent: str = "",
                 settle: bool = False, jpeg: bool = False, width: int = 0, agent_token: str = ""):
        self.url = url.rstrip("/")
        self.agent = agent.rstrip("/")   # client/linux/agent.py in the guest: actions without starting a Python each time
        self.agent_token = agent_token   # what the agent was started with --token-file (on someone's own desktop)
        self.shots = shots
        self.after = after               # let the screen redraw before the core looks again
        self.settle = settle and bool(self.agent)   # instead: the agent waits for the screen to change and rest
        self.jpeg = jpeg and bool(self.agent)       # the agent sends the screen as JPEG, not PNG
        self.width = width if self.agent else 0     # the agent shrinks the picture to this width (0: as it is)
        self.waits: list[dict] = []    # with settle: per action, how long it waited, whether the screen changed, how
        #                                many times the agent grabbed the screen meanwhile, and for a look how long it
        #                                took to read the look out (ms)
        self.rests: list[dict] = []    # with look: per look, the agent's answer once the screen had come to rest
        self.lookups: list = []        # per click, how long reading the objects under it took (ms; None without AT-SPI)
        self.timeout = timeout
        shots.mkdir(parents=True, exist_ok=True)

    # ----------------------------------------------------------------- guest

    def _ask_agent(self, path: str, body: dict | None = None, timeout: float | None = None) -> dict:
        """A GET to client/linux/agent.py (a POST when there is a body); its answer."""
        headers = {"Content-Type": "application/json"} if body is not None else {}
        if self.agent_token:
            headers["Authorization"] = f"Bearer {self.agent_token}"
        req = urllib.request.Request(self.agent + path, method="GET" if body is None else "POST", headers=headers,
                                     data=None if body is None else json.dumps(body).encode())
        with urllib.request.urlopen(req, timeout=timeout or self.timeout) as r:
            return json.loads(r.read())

    def elements_at(self, x: float, y: float) -> list[Element]:
        """The accessible objects at a point of the screen, the deepest first, up to its window, as the agent reads
        them from AT-SPI; none without the agent, or on a desktop without AT-SPI."""
        if not self.agent:
            return []
        d = self._ask_agent(f"/element?x={int(x)}&y={int(y)}", timeout=5.0)
        self.lookups.append(d.get("ms"))
        return element_path(d)

    def _post(self, path: str, body: dict) -> dict:
        req = urllib.request.Request(self.url + path, data=json.dumps(body).encode(), method="POST",
                                     headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=self.timeout) as r:
            return json.loads(r.read())

    def shell(self, command: str) -> str:
        d = self._post("/execute", {"command": command, "shell": True})
        return (d.get("output") or "") + (d.get("error") or "")

    def python(self, code: str) -> tuple[int, str]:
        d = self._post("/execute", {"command": ["python3", "-c", PRELUDE + code], "shell": False})
        return int(d.get("returncode", 1)), ((d.get("output") or "") + (d.get("error") or "")).strip()

    def screenshot(self) -> bytes:
        with urllib.request.urlopen(self.url + "/screenshot", timeout=self.timeout) as r:
            return r.read()

    # ------------------------------------------------------------- observing

    def observe(self, obs_id: str, t: float) -> Observation:
        if self.agent:
            how = urllib.parse.urlencode({**({"format": "jpeg"} if self.jpeg else {}),
                                          **({"width": self.width} if self.width else {})})
            return self._reading(obs_id, t, self._ask_agent("/observe" + ("?" + how if how else "")))
        else:
            png = self.screenshot()
            out = self.shell("xprop -root _NET_ACTIVE_WINDOW; echo ---; wmctrl -lxG; echo ---; "
                             "date -Iseconds; cat /etc/timezone")
            active, listing, rest = (out.split("---\n") + ["", ""])[:3]
            m = re.search(r"window id # (0x[0-9a-fA-F]+)", active)
            focused = _hex(m.group(1)) if m else ""
            windows = []
            for row in listing.splitlines():
                f = row.split(None, 8)
                if len(f) < 8 or not f[0].startswith("0x"):
                    continue
                windows.append(_window(f[0], f[6], f[8] if len(f) > 8 else "", f[2], f[3], f[4], f[5]))
            clock, tz = (rest.strip().splitlines() + ["", ""])[:2]
        return self._observation(obs_id, t, png, focused, windows, clock, tz)

    def _reading(self, obs_id: str, t: float, d: dict) -> Observation:
        """An observation from the agent's reading of the screen (/observe, or the look after an action)."""
        windows = [_window(v["id"], v["class"], v["title"], v["x"], v["y"], v["w"], v["h"]) for v in d["windows"]]
        return self._observation(obs_id, t, base64.b64decode(d["image"]), _hex(d["focused"] or "0"), windows,
                                 d["clock"], d["tz"], d.get("screen"))

    def _observation(self, obs_id: str, t: float, picture: bytes, focused: str, windows: list[Window], clock: str,
                     tz: str, screen: list | None = None) -> Observation:
        """The observation, its screen the size the agent reports (the picture may be shrunk), else the picture's."""
        path = self.shots / (obs_id + (".jpg" if picture[:2] == b"\xff\xd8" else ".png"))
        path.write_bytes(picture)
        w, h = screen or picture_size(picture)
        front = next((win for win in windows if win.id == focused), None)
        windows.sort(key=lambda win: win.id != focused)
        return Observation(obs_id, t, clock.strip(), tz.strip(), front.app if front else "", focused,
                           tuple(windows), (), Screen(float(w), float(h), 1.0), str(path))

    def user_hand(self, after: int) -> tuple[int, int] | None:
        """How many times the user has moved the pointer, as the agent counts them between actions, and how many of
        those took over (this agent counts every move): answered once the first is more than `after` (at once for
        -1), or when the agent's 20 s wait is over. None without the agent."""
        if not self.agent:
            return None
        return hand_counts(self._ask_agent(f"/user?after={after}", timeout=60))

    def user_escapes(self, after: int) -> tuple[int, int] | None:
        """How many times the user has pressed Esc, as the agent hears them (its own presses left out), and how many
        of those presses were the second of two in quick succession (Esc twice): answered once the presses are more
        than `after` (at once for -1), or when the agent's 20 s wait is over. None without the agent, or when it
        cannot hear keys."""
        if not self.agent:
            return None
        return esc_counts(self._ask_agent(f"/esc?after={after}", timeout=60))

    def focused_id(self) -> str:
        if self.agent:
            return _hex(self._ask_agent("/focus")["window"] or "0")
        m = re.search(r"window id # (0x[0-9a-fA-F]+)", self.shell("xprop -root _NET_ACTIVE_WINDOW"))
        return _hex(m.group(1)) if m else ""

    # -------------------------------------------------------------- acting

    def execute(self, a: Action) -> tuple[str, str]:
        """Run one action; ("done", "") or ("failed", why)."""
        if a.kind == "wait":
            seconds = float(a.args.get("seconds", 1.0))
            if self.settle:                  # "wait for the change to happen": over as soon as the screen changes
                return self._agent_run("", watch=seconds)
            time.sleep(seconds)
            return "done", ""
        code = self._code(a)
        if code is None:
            return "failed", f"this desktop does not support {a.kind}"
        if self.settle:
            return self._agent_run(code, settle=True)
        if self.agent:
            status, why = self._agent_run(code)
            if status != "done":
                return status, why
        else:
            rc, out = self.python(code)
            if rc != 0:
                return "failed", out[-300:]
        time.sleep(self.after)
        return "done", ""

    def execute_look(self, a: Action, obs_id: str, t: float) -> tuple[str, str, Observation | None]:
        """Run one action and look at the screen as soon as it has taken effect, before it has come to rest
        (settled() then says whether it moved on from that look). A wait, or a desktop without the agent's settle,
        runs as execute() runs it, with no look."""
        if a.kind == "wait" or not self.settle:
            return (*self.execute(a), None)
        code = self._code(a)
        if code is None:
            return "failed", f"this desktop does not support {a.kind}", None
        d = self._ask_agent("/run", {"code": code, "look": True, **({"format": "jpeg"} if self.jpeg else {}),
                                     **({"width": self.width} if self.width else {})})
        if not d.get("ok"):
            return "failed", str(d.get("error", ""))[-300:], None
        self.waits.append({"waited": float(d.get("waited", 0.0)), "changed": bool(d.get("changed")),
                           "grabs": d.get("grabs"), "ms": d["look"].get("ms"), **(d.get("phases") or {})})
        return "done", "", self._reading(obs_id, t, d["look"])

    def settled(self) -> bool:
        """Once the screen has come to rest after the last look: whether it moved on from what the look showed."""
        d = self._ask_agent("/settled")
        self.rests.append({k: d.get(k) for k in ("moved", "waited", "changed", "grabs")})
        return bool(d.get("moved", True))

    def _agent_run(self, code: str, **how) -> tuple[str, str]:
        d = self._ask_agent("/run", {"code": code, **how})
        if not d.get("ok"):
            return "failed", str(d.get("error", ""))[-300:]
        if how:
            self.waits.append({"waited": float(d.get("waited", 0.0)), "changed": bool(d.get("changed")),
                               "grabs": d.get("grabs")})
        return "done", ""

    def _code(self, a: Action) -> str | None:
        g = a.args
        if a.kind == "seq":                  # several steps of one reply, one after another
            parts = []
            for kind, args in step_parts(a.kind, g):
                if kind == "wait":
                    parts.append(f"import time\ntime.sleep({float(args.get('seconds', 0.0))})\n")
                    continue
                code = self._code(replace(a, kind=kind, args=args))
                if code is None:
                    return None
                parts.append(code)
            return "".join(parts) or None
        hold = [_key(k) for k in str(g.get("hold", "")).split("+") if k]
        down = "".join(f"pyautogui.keyDown({k!r})\n" for k in hold)
        up = "".join(f"pyautogui.keyUp({k!r})\n" for k in reversed(hold))
        at = f"{int(g['x'])}, {int(g['y'])}, " if "x" in g and "y" in g else ""     # none: where the pointer is
        if a.kind == "click":
            # pyautogui.click sleeps its interval after every click, the last one too: one call per click, and the
            # pause between clicks only
            one = f"pyautogui.click({at}button={str(g.get('button', 'left'))!r})\n"
            return down + one + ("import time\ntime.sleep(0.08)\n" + one) * (int(g.get("count", 1)) - 1) + up
        if a.kind in ("mouse_down", "mouse_up"):
            move = f"pyautogui.moveTo({at.rstrip(', ')})\n" if at else ""
            return move + f"pyautogui.{'mouseDown' if a.kind == 'mouse_down' else 'mouseUp'}(button='left')\n"
        if a.kind in ("key_down", "key_up"):
            return f"pyautogui.{'keyDown' if a.kind == 'key_down' else 'keyUp'}({_key(str(g['key']))!r})\n"
        if a.kind == "move":
            return f"pyautogui.moveTo({int(g['x'])}, {int(g['y'])}, duration=0.2)\n"
        if a.kind == "drag":
            return f"pyautogui.dragTo({int(g['x'])}, {int(g['y'])}, duration=0.5, button='left')\n"
        if a.kind == "keys":
            keys = [_key(k) for k in str(g["combo"]).split("+") if k]
            return f"pyautogui.hotkey(*{keys!r})\n" if keys else None
        if a.kind == "type":
            text = str(g["text"])
            if self.agent:                   # the agent knows how its input types (its type_text)
                return f"type_text({text!r})\n"
            if text.isascii():
                # pyautogui types '<' as '>' here: it holds shift over the key X names "less", which this keymap
                # shifts to '>'. Every other printable ASCII character comes out as given; '<' goes as shift+comma.
                lines = []
                for k, piece in enumerate(text.split("<")):
                    if k:
                        lines.append("pyautogui.hotkey('shift', ',')\n")
                    if piece:
                        lines.append(f"pyautogui.typewrite({piece!r})\n")
                return "".join(lines) or "pyautogui.typewrite('')\n"
            return f"import pyperclip\npyperclip.copy({text!r})\npyautogui.hotkey('ctrl', 'v')\n"
        if a.kind == "scroll":
            move = f"pyautogui.moveTo({int(g['x'])}, {int(g['y'])})\n" if "x" in g and "y" in g else ""
            fn = "hscroll" if g.get("axis") == "h" else "scroll"
            return down + move + f"pyautogui.{fn}({int(g['amount'])})\n" + up
        return None


def _key(name: str) -> str:
    k = name.strip().lower()
    return KEY_NAMES.get(k, k)
