"""The ears beside kalino start: speech recognition and the turns of the microphone in a process of its own, behind
QVoice's protocol. That is kalino-hear (built from crates/voice), when this install has it with the ONNX Runtime library
it loads; else the same in Python (kalino.voice.gateway), when the packages that needs are installed. Either is started
with the same arguments and answers the same messages; neither is loaded into this process."""
from __future__ import annotations

import importlib.util
import json
import os
import re
import socket
import subprocess
import sys
import time
from collections import deque
from pathlib import Path
from threading import Lock
from typing import NamedTuple

from ..base.lang import tr
from ..desktop import own

NAME = own.HERE.program.format("kalino-hear")
BUILT = own.PACKAGE.parent / "crates" / "voice" / "target"           # a checkout's builds
HEARS = (own.PACKAGE / "hear" / NAME,                                # the one the package carries
         BUILT / "release" / NAME, BUILT / "x86_64-pc-windows-gnu" / "release" / NAME)
LIBRARY_AT = "ORT_DYLIB_PATH"            # in kalino-hear's environment: the library, when it is not beside it
STAND_IN = ("onnxruntime", "tokenizers", "huggingface_hub")          # the packages the Python one needs: kalino[ears]
LOADED_WITHIN = 180.0                    # seconds the models may take to load
UNREACHED = "cannot reach"               # how the ears' error begins when the hub did not answer, its host after it
PACE_OVER, PACE_FROM = 10.0, 2.0         # seconds a download's speed is measured over, and at least


class Program(NamedTuple):
    """How the ears are started, and what they need in their environment besides this process's."""
    argv: tuple[str, ...]
    env: dict[str, str] = {}


def library(folder: Path, system: own.System = own.HERE) -> Path | None:
    """The ONNX Runtime library for a kalino-hear in `folder`: the one beside it (a package carries it there), else the
    one the environment names, else (a checkout's) the one in Python's onnxruntime package, found without importing
    it. None: this install has none."""
    beside = folder / system.library.format("onnxruntime")
    if beside.is_file():
        return beside
    if named := os.environ.get(LIBRARY_AT):
        return Path(named)
    package = importlib.util.find_spec("onnxruntime")
    for at in (package.submodule_search_locations or ()) if package else ():
        for f in sorted((Path(at) / "capi").glob("*onnxruntime.*")):         # libonnxruntime.so.1.32.0
            if f.name.startswith(beside.name.split(".")[0] + ".") and f.suffix != ".py":
                return f
    return None


def program(hears: tuple[Path, ...] | None = None) -> Program | None:
    """The ears this install has (kalino-hear in HEARS unless `hears` says), the package's own first; None without
    any. Windows finds what the library needs in turn (msvc-runtime) beside this Python."""
    path = os.pathsep.join([str(Path(sys.executable).parent), os.environ.get("PATH", "")])
    for exe in HEARS if hears is None else hears:
        if exe.is_file() and (at := library(exe.parent)):
            return Program((str(exe),), {LIBRARY_AT: str(at), "PATH": path})
    if all(importlib.util.find_spec(p) for p in STAND_IN):
        return Program((sys.executable, "-m", "kalino.voice.gateway"))
    return None


def missing() -> str:
    """Why there are no ears here, for the user; empty when there are."""
    return "" if program() else (tr("This install has no speech recognition (kalino-hear): install kalino again "
                                    "(from source without Rust: kalino[ears]).") + "\n" + typing())


def typing() -> str:
    """What there is to do without a voice, for the user."""
    return tr("To type instead: kalino --no-mic \"open the calculator\"")


class Download(NamedTuple):
    """How far the models' download is: the bytes here and in all, and how many come a second just now (None before
    that can be told)."""
    done: int
    total: int
    pace: float | None


def serve(args: list[str]) -> int:
    """The ears in the foreground, their output the terminal's, until they are stopped."""
    ears = program()
    if ears is None:
        print(missing())
        return 2
    return subprocess.call([*ears.argv, *args], env={**os.environ, **ears.env, own.PARENT: str(os.getpid())})


class Hearing:
    """The ears beside this process: called, it fetches their models (the first time), starts them and waits until
    they listen; the port they listen on. stop() ends them, up or not yet. With `turns_only` they hear turns and no
    words, for a recognizer elsewhere."""

    def __init__(self, out: Path, threads: int = 4, turns_only: bool = False):
        self.log, self.fetch_log = out / "hear.log", out / "fetch.log"
        self.threads, self.only = threads, ["--turns-only"] if turns_only else []
        self.proc: subprocess.Popen | None = None
        self.lock, self.stopped = Lock(), False
        self.fetching = False
        self._read = 0                           # of the fetch log, how much coming() has read
        self._files: dict[str, dict] = {}        # the last word there on each file
        self._came: deque[tuple[float, int]] = deque()   # when, and the bytes that had come since this start

    def __call__(self) -> int:
        ears = program()
        if ears is None:
            raise RuntimeError(missing())
        port = own.free_port()
        for log in (self.log, self.fetch_log):   # what they say now, not in a run before into the same folder
            log.unlink(missing_ok=True)
        self.fetching = True
        fetched = self._run(ears, ["fetch", *self.only], self.fetch_log)
        code = fetched.wait() if fetched else 0
        self.fetching = False
        if code and not self.stopped:
            said = [line for line in self._said(self.fetch_log).splitlines() if not line.startswith("{")]
            if said and said[-1].startswith("kalino-hear: "):
                raise self._did_not_come(said[-1].removeprefix("kalino-hear: "))
            raise self._did_not_start("\n".join(said) or f"exit {code}")       # it did not get to say anything
        proc = self._run(ears, ["--port", str(port), "--threads", str(self.threads), *self.only], self.log)
        if proc and not listening(port, proc, LOADED_WITHIN) and not self.stopped:
            raise self._did_not_start(self._said(self.log) or f"exit {proc.poll()}")
        return port

    @staticmethod
    def _did_not_come(why: str) -> RuntimeError:
        """The models were not fetched: what that is to the user, and what there is to do."""
        silent = re.search(rf"{UNREACHED} (\S+)", why)
        if not silent:                           # a full disk, a file that is not what it should be: as the ears say it
            return RuntimeError(tr("The voice models did not come ({error}). Run kalino again to go on from there.",
                                   error=why) + "\n" + typing())
        return RuntimeError("\n".join([
            tr("The voice models did not come: {host} cannot be reached.", host=silent[1]),
            tr("Once the network is back, run kalino again: what has come already stays."),
            tr("With a mirror of huggingface.co, name it in HF_ENDPOINT first."), typing()]))

    @staticmethod
    def _did_not_start(why: str) -> RuntimeError:
        return RuntimeError(tr("Speech recognition did not start:") + "\n" + why)

    def _run(self, ears: Program, args: list[str], log: Path) -> subprocess.Popen | None:
        """The ears started with these arguments, unless they were stopped meanwhile."""
        with self.lock:
            if self.stopped:
                return None
            try:
                self.proc = own.beside([*ears.argv, *args], log, {**os.environ, **ears.env})
            except OSError as e:                 # not a program this system runs, or taken away by an antivirus
                raise self._did_not_start(str(e)) from None
            return self.proc

    @staticmethod
    def _said(log: Path) -> str:
        return log.read_text(errors="replace")[-1500:].strip() if log.exists() else ""

    def coming(self) -> Download | None:
        """How far the download is, while there is one; None when nothing has to come."""
        if not self.fetching or not self.fetch_log.exists():
            return None
        with open(self.fetch_log, "rb") as f:
            f.seek(self._read)
            for line in f:
                if not line.endswith(b"\n"):             # still being written
                    break
                self._read += len(line)
                if line.startswith(b"{"):
                    step = json.loads(line)
                    self._files[step["file"]] = step
        if not self._files:
            return None
        done, total, had = (sum(f.get(k, 0) for f in self._files.values()) for k in ("done", "total", "had"))
        now = time.monotonic()
        self._came.append((now, done - had))
        while now - self._came[0][0] > PACE_OVER:
            self._came.popleft()
        since, then = self._came[0]
        return Download(done, total, (done - had - then) / (now - since) if now - since >= PACE_FROM else None)

    def stop(self) -> None:
        with self.lock:
            self.stopped = True
            own.stop(self.proc)


def listening(port: int, proc: subprocess.Popen, within: float) -> bool:
    """Whether the process listens on this port of this machine, waited for."""
    deadline = time.monotonic() + within
    while proc.poll() is None and time.monotonic() < deadline:
        try:
            socket.create_connection(("127.0.0.1", port), timeout=1).close()
            return True
        except OSError:
            time.sleep(0.2)
    return False
