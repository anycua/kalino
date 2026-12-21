"""This machine's own desktop, for kalino start: the agent that comes with the package started on it, and what it
needs first. On a Mac that is kalino-agent (built from client/mac/, carried in kalino/mac/); on Linux (X11) it is
client/linux/agent.py.

The agent runs as a process of its own and listens on 127.0.0.1 only; every request carries the token in
places.AGENT_TOKEN, made once and readable by the user alone. On Linux it types and clicks through X's XTEST extension
(OSD_INPUT=xtest), so it needs python-xlib and Pillow and nothing the system has to install; on a Mac it works under
the four permissions the user grants the terminal (its /health names the missing ones). Processes started here live
as long as this one: they stop at the end of the with block, or when this process dies (on Linux the kernel tells
them, PR_SET_PDEATHSIG; on a Mac each watches for it, told which process by PARENT in its environment).
"""
from __future__ import annotations

import ctypes
import gettext
import importlib.util
import json
import os
import re
import secrets
import signal
import platform as host
import posixpath
import socket
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

from ..base import lang
from ..base.lang import tr
from ..base.lexicon import FOLDERS
from ..base.places import AGENT_TOKEN

PACKAGE = Path(__file__).resolve().parents[1]
CHECKOUT = PACKAGE.parent / "client"     # the clients' sources, when the package runs from a checkout
LINUX_AGENTS = (PACKAGE / "linux" / "agent.py",          # the one the package carries (client/linux, put there by the build)
                CHECKOUT / "linux" / "agent.py")         # a checkout's
AGENT = next((p for p in LINUX_AGENTS if p.is_file()), LINUX_AGENTS[-1])
MAC_AGENTS = (PACKAGE / "mac" / "kalino-agent",                                   # the one the package carries
              CHECKOUT / "mac" / ".build" / "release" / "kalino-agent")          # a checkout's
MAC_SINCE = 15           # the oldest macOS the Mac agent runs on (client/mac/Package.swift)
PARENT = "KALINO_PARENT"   # in a child's environment: the process it lives as long as
UP_WITHIN = 30.0         # seconds the agent may take to answer /health once started
MENUS = (Path.home() / ".local" / "share" / "applications", Path("/usr/local/share/applications"),
         Path("/usr/share/applications"), Path("/var/lib/flatpak/exports/share/applications"),
         Path("/var/lib/snapd/desktop/applications"))     # where menus find applications, the one that wins first
BRAND = re.compile(r"([A-Za-z][\w.+-]*) +[^\x00-\x7f]")     # "Firefox Web Browser" translated: the brand before it
LOCALE_DIRS = ("/usr/share/locale-langpack", "/usr/share/locale")   # the menus' translations (Ubuntu's language packs)
DOCK = ("gsettings", "get", "org.gnome.shell", "favorite-apps")    # the apps GNOME's dock shows, by desktop id


def mac_agent(where: tuple[Path, ...] | None = None) -> Path | None:
    """The Mac agent this install has (in MAC_AGENTS unless `where` says), the package's own first; None without
    one."""
    return next((p for p in (MAC_AGENTS if where is None else where) if p.is_file() and os.access(p, os.X_OK)), None)


def problems(env: dict | None = None, platform: str = sys.platform, mac: str | None = None,
             agents: tuple[Path, ...] | None = None) -> list[str]:
    """Why the agent cannot run on this desktop, in words for the user; empty when it can. `mac` is the Mac's
    version (this one's when left out)."""
    env = os.environ if env is None else env
    if platform == "darwin":
        version = mac if mac is not None else host.mac_ver()[0]
        out = []
        major = version.split(".")[0].strip()
        if not major.isdigit() or int(major) < MAC_SINCE:
            out.append(tr("The Mac agent needs macOS {since} or later; this Mac has {version}", since=MAC_SINCE,
                          version=version.strip() or "?"))
        if mac_agent(agents) is None:
            out.append(tr("This install has no Mac agent (kalino-agent): install kalino again, or build it from "
                          "client/mac/ (see client/mac/README.md)"))
        return out
    if not platform.startswith("linux"):
        return [tr("Kalino drives a Mac or a Linux (X11) desktop; this is {platform}", platform=platform)]
    out = []
    if env.get("XDG_SESSION_TYPE") == "wayland":
        out.append(tr("This is a Wayland session: the agent needs X11; pick Xorg when logging in (such as Ubuntu on Xorg "
                       "under the gear at the bottom right of the GDM login screen)"))
    elif not env.get("DISPLAY"):
        out.append(tr("No graphical desktop (no DISPLAY): run this in a terminal opened in the desktop session"))
    if importlib.util.find_spec("Xlib") is None:
        out.append(tr("python-xlib is missing: pip install python-xlib"))
    return out


def _entry(path: Path) -> dict[str, str]:
    """The [Desktop Entry] group of a .desktop file (its actions' groups left out)."""
    out, inside = {}, False
    try:
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return out
    for line in lines:
        line = line.strip()
        if line.startswith("["):
            inside = line == "[Desktop Entry]"
        elif inside and "=" in line and not line.startswith("#"):
            k, v = line.split("=", 1)
            out.setdefault(k.strip(), v.strip())
    return out


def _apps(menus: tuple[Path, ...], locales: tuple[str, ...]) -> dict[str, list[str]]:
    """Each application this desktop's menus show, by desktop id: the names people call it, its name in each language
    the file has where the entry gives one (or the menus translate it), then its own."""
    apps: dict[str, list[str]] = {}
    for folder in menus:
        for f in sorted(folder.glob("*.desktop")) if folder.is_dir() else ():
            e = _entry(f)
            if e.get("Type", "Application") != "Application" or "true" in (e.get("NoDisplay"), e.get("Hidden")):
                continue
            domain = e.get("X-GNOME-Gettext-Domain") or e.get("X-Ubuntu-Gettext-Domain")
            keys = [f"Name[{loc}]" for loc in lang.LOCALES]
            for loc, key in zip(lang.LOCALES, keys):
                if domain and e.get("Name") and not e.get(key):   # translated where the menus translate it
                    for where in locales:
                        said = gettext.translation(domain, localedir=where, languages=[loc], fallback=True) \
                            .gettext(e["Name"])
                        if said != e["Name"]:
                            e[key] = said
                            break
            names = [e[k] for k in (*keys, "Name") if e.get(k)]
            brand = BRAND.match(names[0]) if names else None
            apps.setdefault(f.name, names + ([brand.group(1)] if brand else []))
    return apps


def app_names(menus: tuple[Path, ...] = MENUS, locales: tuple[str, ...] = LOCALE_DIRS) -> list[str]:
    """The names of the applications this desktop's menus show, each once."""
    return list(dict.fromkeys(n for names in _apps(menus, locales).values() for n in names))


def dock() -> list[str]:
    """The desktop ids of the apps in the dock (GNOME's favorites); none where the desktop keeps no such list."""
    try:
        out = subprocess.run(DOCK, capture_output=True, text=True, timeout=5).stdout
    except (OSError, subprocess.SubprocessError):
        return []
    return re.findall(r"'([^']+[.]desktop)'", out)


def vocabulary(menus: tuple[Path, ...] = MENUS, locales: tuple[str, ...] = LOCALE_DIRS,
           docked: list[str] | None = None, named: list[str] | None = None) -> list[str]:
    """The words worth naming to the recognizer: the folders, then the dock's apps by their names (`named` when the
    agent gave them, as a Mac's does; else found through this desktop's menus). Few on purpose: the small model loses
    a word in a long list (all 105 menu names put Preview's Chinese name at 3.4% CER, where 8 words gave 1.5%), and
    the recognizer keeps the first words of a long one."""
    if named is None:
        apps = _apps(menus, locales)
        named = [n for i in (dock() if docked is None else docked) for n in apps.get(i, [])]
    folders = [w for path in FOLDERS for w in lang.translations(posixpath.basename(path))]
    return list(dict.fromkeys(folders + named))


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
    linux = {"preexec_fn": _die_with_parent} if sys.platform.startswith("linux") else {}
    with open(log, "ab") as f:
        return subprocess.Popen(cmd, env=env, stdin=subprocess.DEVNULL, stdout=f, stderr=subprocess.STDOUT,
                                start_new_session=True, **linux)


def follow_parent(env: dict | None = None, every: float = 1.0) -> threading.Thread | None:
    """In a child beside started, where the kernel does not end it with its parent (a Mac): a thread that ends this
    process once that parent is gone. None where there is nothing to watch."""
    env = os.environ if env is None else env
    given = (env.get(PARENT) or "").strip()
    parent = int(given) if given.isdigit() else 0       # anything else names no process to follow
    if parent <= 1 or sys.platform.startswith("linux"):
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


class Agent:
    """The agent on this desktop for the length of a with block: its address in `url`, what /health said in
    `health`, its output in `log`."""

    def __init__(self, log: Path, port: int = 0, token_file: Path = AGENT_TOKEN, platform: str = sys.platform):
        self.log, self.token_file, self.mac = log, token_file, platform == "darwin"
        self.port = port or free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.health: dict = {}
        self.proc: subprocess.Popen | None = None

    def __enter__(self) -> Agent:
        key = token(self.token_file)
        env = {**os.environ, **lang.agent_env()}
        if self.mac:
            self.proc = beside([str(mac_agent()), "--port", str(self.port), "--token-file", str(self.token_file)],
                               self.log, env)
        else:
            self.proc = beside([sys.executable, str(AGENT), str(self.port), "--token-file", str(self.token_file)],
                               self.log, {**env, "OSD_INPUT": "xtest"})
        deadline = time.monotonic() + UP_WITHIN
        while True:
            try:
                req = urllib.request.Request(self.url + "/health", headers={"Authorization": f"Bearer {key}"})
                with urllib.request.urlopen(req, timeout=2) as r:
                    self.health = json.loads(r.read())
                return self
            except OSError:
                if self.proc.poll() is not None or time.monotonic() > deadline:
                    stop(self.proc)
                    raise RuntimeError(tr("The agent did not start:") + "\n" + self.log.read_text(errors="replace")[-1500:]) from None
                time.sleep(0.1)

    def live_args(self) -> list[str]:
        """How kalino live reaches this agent."""
        if self.mac:                       # live waits for a Mac's screen to settle by itself
            return ["--computer", self.url, "--computer-token-file", str(self.token_file)]
        return ["--agent", self.url, "--agent-token-file", str(self.token_file), "--settle"]

    def __exit__(self, *exc) -> None:
        stop(self.proc)
