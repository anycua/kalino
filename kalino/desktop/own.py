"""This machine's own desktop, for kalino start. SYSTEMS is the one table of what differs from one system to the next:
where the agent is, what it needs first, how it is started, where its menu is and what the user is told on the way.
Nothing else asks which system this is; the rest takes this system's row (HERE).

The agent comes with the package: kalino-agent, built from client/mac/ on a Mac, client/win/ on Windows and client/linux/
on Linux (X11). It runs as a process of its own and listens on 127.0.0.1 only; every request carries the token in
places.AGENT_TOKEN, made once and readable by the user alone. On a Mac it works under the permissions the user grants
the terminal (its /health names the missing ones). Processes started here live as long as this one: they stop at the end
of the with block, or when this process dies (on Linux the kernel tells them, PR_SET_PDEATHSIG; elsewhere each watches
for it, told which process by PARENT in its environment).
"""
from __future__ import annotations

import ctypes
import json
import os
import platform as host
import posixpath
import secrets
import signal
import socket
import subprocess
import sys
import threading
import time
import urllib.request
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field, replace
from pathlib import Path

from ..base import lang
from ..base.lang import tr
from ..base.lexicon import FOLDERS
from ..base.places import AGENT_TOKEN
from . import DIRECT

PACKAGE = Path(__file__).resolve().parents[1]
CLIENTS = PACKAGE.parent / "client"      # the clients' sources, when the package runs from a checkout
WINDOWS_APPS = Path(os.environ.get("LOCALAPPDATA") or Path.home() / "AppData" / "Local")   # a user's own programs there
MAC_SINCE = 15           # the oldest macOS the Mac agent runs on (client/mac/Package.swift)
PARENT = "KALINO_PARENT"   # in a child's environment: the process it lives as long as
UP_WITHIN = 30.0         # seconds the agent may take to answer /health once started
STARTS = 3               # times it is started, each on another free port, when it ends before it answers


# ---------------------------------------------------------------------------------------------- the systems

def _a_mac_new_enough(env: Mapping[str, str]) -> list[str]:
    version = host.mac_ver()[0].strip()
    major = version.split(".")[0]
    return [] if major.isdigit() and int(major) >= MAC_SINCE else \
        [tr("Kalino needs macOS {since} or later; this Mac has {version}", since=MAC_SINCE, version=version or "?")]


def _an_x11_session(env: Mapping[str, str]) -> list[str]:
    if env.get("XDG_SESSION_TYPE") == "wayland":
        return [tr("This is a Wayland session, and Kalino works only in an X11 one for now. Log out, and on the login "
                   "screen pick a session with Xorg or X11 in its name. The newest GNOME has none to pick.")]
    return [] if env.get("DISPLAY") else \
        [tr("No graphical desktop (no DISPLAY): run this in a terminal opened in the desktop session")]


def _none_of_these(env: Mapping[str, str]) -> list[str]:
    return [tr("Kalino drives a Mac, Windows or a Linux (X11) desktop; this is {platform}", platform=sys.platform)]


@dataclass(frozen=True)
class System:
    """One system Kalino runs on: all that differs from the others. Its lines are English, put into the user's
    language (tr) where they are shown; one that is empty is not said there."""
    platform: str                    # what its agent calls it in /health
    program: str                     # a program's file, around its own name
    library: str                     # a shared library's
    agents: tuple[Path, ...]         # where the agent may be: the one the package carries, then one built here
    source: str                      # where in the sources it is built from
    needs: Callable[[Mapping[str, str]], list[str]] = lambda env: []    # why it cannot run here, by the environment
    flags: Mapping[str, object] = field(default_factory=lambda: {"start_new_session": True})   # Popen's, for a child
    #                                  out of reach of the terminal's Ctrl-C (this process stops it)
    ends_children: bool = False      # the kernel ends a child with the process that started it
    menu: str = ""                   # the place of the agent's menu, where a model can be picked; it may have none
    pick: str = ""                   # how a model is picked once Kalino runs
    hush: str = ""                   # how the user stops being heard, and is heard again
    wake: str = ""                   # how the user begins to be heard, when the agent does not listen from the start
    allow: str = ""                  # where the user grants the agent its permissions, on a system that asks for them
    # what the user is told when nothing records the microphone; the start goes on typed, as with kalino --no-mic
    recorder: str = "No microphone found: type what to do for now."

    def agent(self) -> Path | None:
        """The agent this install has, the package's own first; None without one."""
        return next((p for p in self.agents if p.is_file() and (p.suffix or os.access(p, os.X_OK))), None)


SYSTEMS = {
    "darwin": System(
        "macOS", "{}", "lib{}.dylib",
        (PACKAGE / "mac" / "kalino-agent", CLIENTS / "mac" / ".build" / "release" / "kalino-agent"), "client/mac/",
        needs=_a_mac_new_enough, menu="the menu bar",
        pick="click the icon at the top right of the menu bar, then Connect a model",
        hush="Tap right Command to stop listening, twice to listen again.",
        wake="Tap right Command, then speak; tap it again to stop listening.",
        allow="System Settings > Privacy & Security"),
    "win32": System(
        "Windows", "{}.exe", "{}.dll",
        (PACKAGE / "win" / "kalino-agent.exe",
         CLIENTS / "win" / "target" / "x86_64-pc-windows-gnu" / "release" / "kalino-agent.exe",
         WINDOWS_APPS / "Kalino" / "kalino-agent.exe"),           # where client/win/README.md has one built put
        "client/win/",
        # its own group, which the console's Ctrl-C does not reach, and no window (CREATE_NEW_PROCESS_GROUP and
        # CREATE_NO_WINDOW, which subprocess names on Windows alone)
        flags={"creationflags": 0x0000_0200 | 0x0800_0000}, menu="the tray",
        # Windows 11 keeps a new icon behind the ^ until the user takes it out
        pick="right-click the Kalino icon at the bottom right of the taskbar (behind the ^ if it is not there), then "
             "Connect a model",
        hush="Click the Kalino icon at the bottom right of the taskbar (behind the ^ if it is not there) to stop "
             "listening, twice to listen again.",
        wake="Click the Kalino icon at the bottom right of the taskbar (behind the ^ if it is not there), then speak; "
             "click it again to stop listening."),
    "linux": System(
        "Linux", "{}", "lib{}.so",
        (PACKAGE / "linux" / "kalino-agent", CLIENTS / "linux" / "target" / "release" / "kalino-agent"), "client/linux/",
        needs=_an_x11_session, ends_children=True, pick="run kalino login in another terminal",
        recorder="Nothing here can record the microphone: install pulseaudio-utils (it has parec), then run kalino "
                 "again."),
}
HERE = SYSTEMS.get(sys.platform) or replace(SYSTEMS["linux"], agents=(), needs=_none_of_these)


def system_of(platform: str) -> System:
    """The row of the system an agent says it runs on (/health's platform); this machine's when it says none."""
    return next((s for s in SYSTEMS.values() if s.platform == platform), HERE)


def problems(env: Mapping[str, str] | None = None) -> list[str]:
    """Why the agent cannot run on this desktop, in words for the user; empty when it can."""
    out = HERE.needs(os.environ if env is None else env)
    if HERE.agents and HERE.agent() is None:
        out.append(tr("This install has no {program}: install kalino again, or build it from {source} (its README.md "
                      "says how)", program=HERE.agents[0].name, source=HERE.source))
    return out


# ---------------------------------------------------------------------------------------------- the words to listen for

def vocabulary(named: Sequence[str] = ()) -> list[str]:
    """The words worth naming to the recognizer: the folders, then the dock's apps as the agent names them (/health's
    dock). Few on purpose: the small model loses a word in a long list (all 105 names of one desktop's menus put
    Preview's Chinese name at 3.4% CER, where 8 words gave 1.5%), and the recognizer keeps the first words of a long
    one."""
    folders = [w for path in FOLDERS for w in lang.translations(posixpath.basename(path))]
    return list(dict.fromkeys([*folders, *named]))


# ---------------------------------------------------------------------------------------------- processes beside this one

def token(path: Path = AGENT_TOKEN) -> str:
    """The agent's token, made the first time (its folder and the file readable by the user alone)."""
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        try:
            fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        except FileExistsError:                  # another start made it meanwhile
            pass
        else:
            with os.fdopen(fd, "w") as f:
                f.write(secrets.token_urlsafe(32))
    return path.read_text().strip()


def free_port() -> int:
    """A port nothing holds now; whoever comes first may take it before the process it is meant for listens on it."""
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def _die_with_parent() -> None:
    """In the child, before it runs: the kernel sends it SIGTERM when the process that started it dies."""
    ctypes.CDLL(None).prctl(1, signal.SIGTERM)       # PR_SET_PDEATHSIG


def beside(cmd: list[str], log: Path, env: dict | None = None) -> subprocess.Popen:
    """A process that lives as long as this one, its output in `log`, out of reach of the terminal's Ctrl-C (this
    process stops it)."""
    log.parent.mkdir(parents=True, exist_ok=True)
    env = {**(os.environ if env is None else env), PARENT: str(os.getpid())}
    flags = {**HERE.flags, **({"preexec_fn": _die_with_parent} if HERE.ends_children else {})}
    with open(log, "ab") as f:
        return subprocess.Popen(cmd, env=env, stdin=subprocess.DEVNULL, stdout=f, stderr=subprocess.STDOUT, **flags)


def follow_parent(env: dict | None = None, every: float = 1.0) -> threading.Thread | None:
    """In a child beside started, where the kernel does not end it with its parent: a thread that ends this process once
    that parent is gone. None where there is nothing to watch."""
    env = os.environ if env is None else env
    given = (env.get(PARENT) or "").strip()
    parent = int(given) if given.isdigit() else 0       # anything else names no process to follow
    if parent <= 1 or HERE.ends_children:
        return None

    def watch() -> None:
        while os.getppid() == parent:
            time.sleep(every)
        os._exit(0)

    t = threading.Thread(target=watch, name="follow-parent", daemon=True)
    t.start()
    return t


def stop(proc: subprocess.Popen | None) -> None:
    if proc is None or proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()


# ---------------------------------------------------------------------------------------------- the agent

class Agent:
    """The agent on this desktop for the length of a with block: its address in `url`, what /health said last in
    `health`, its output in `log`."""

    def __init__(self, log: Path, port: int = 0, token_file: Path = AGENT_TOKEN):
        self.log, self.token_file = log, token_file
        self.asked = bool(port)          # a port asked for by number is not swapped for another
        self.port = port or free_port()
        self.starts = 0                  # how many more times it may be started
        self.stopped = False
        self.health: dict = {}
        self.proc: subprocess.Popen | None = None

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def _begin(self) -> None:
        """Starts the agent's process, to listen on self.port."""
        self.starts -= 1
        try:
            self.proc = beside([str(HERE.agent()), "--port", str(self.port), "--token-file", str(self.token_file)],
                               self.log, {**os.environ, **lang.agent_env()})
        except OSError as e:             # not a program this system runs (a Mac agent on an Intel Mac), or taken away
            raise RuntimeError(tr("Kalino's agent did not start:") + f"\n{e}") from None

    def ask(self, path: str) -> dict:
        """What the agent answers to a GET."""
        req = urllib.request.Request(self.url + path, headers={"Authorization": f"Bearer {token(self.token_file)}"})
        with DIRECT.open(req, timeout=2) as r:
            return json.loads(r.read())

    def __enter__(self) -> Agent:
        token(self.token_file)           # made before the agent looks for it
        self.starts = 1 if self.asked else STARTS
        self._begin()
        deadline = time.monotonic() + UP_WITHIN
        while True:
            try:
                self.health = self.ask("/health")
                return self
            except OSError:
                ended = self.proc.poll() is not None
                if ended and self.starts and not self.stopped:   # another process may have taken the port before the
                    self.port = free_port()                      # agent listened on it, and be gone again by now
                    self._begin()
                elif ended or time.monotonic() > deadline:
                    stop(self.proc)
                    raise RuntimeError(tr("Kalino's agent did not start:") + "\n"
                                       + self.log.read_text(errors="replace")[-1500:]) from None
                time.sleep(0.1)

    def again(self) -> None:
        """The agent stopped and started anew: one that came up without a permission stays without it."""
        stop(self.proc)
        self.__enter__()

    def granted(self, names: Mapping[str, str]) -> set[str]:
        """Those of these permissions (key -> the name /health gives it) that a new process of the agent finds granted
        (its --check prints a line for each): one already running keeps the answer it got at first for some."""
        try:
            said = subprocess.run([str(HERE.agent()), "--check"], env={**os.environ, **lang.agent_env()}, timeout=10,
                                  stdin=subprocess.DEVNULL, capture_output=True, encoding="utf-8", errors="replace").stdout
        except (OSError, subprocess.SubprocessError):
            return set()
        return {key for key, name in names.items() if f"✓ {name}:" in said}

    def hears(self) -> bool:
        """Whether the user is heard as it stands (/listen): some agents wait to be told."""
        try:
            return self.ask("/listen").get("hears") is not False
        except (OSError, ValueError):
            return True

    def reach(self) -> dict:
        """How a session reaches this agent, by the names of its settings (session.Options)."""
        return {"computer": self.url, "computer_token_file": str(self.token_file), "here": True}

    def __exit__(self, *exc) -> None:
        self.stopped = True
        stop(self.proc)
