"""kalino start: from the command typed to the first words said. The agent comes up on this desktop and the recognizer on
this CPU, both behind the questions; what can stop the start is found out before any is asked (own.problems, no ears, a
permission missing, which is waited for), and with no microphone it goes on typed; the model is the one named, the one in
use or one picked here, and is kept as soon as it is picked; then the user is told where what is heard and seen goes, and
live listens until Ctrl-C."""
from __future__ import annotations

import _thread
import json
import math
import shutil
import signal
import sys
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass, replace
from pathlib import Path

from . import choose
from .base import locks
from .base.lang import tr
from .base.places import DATA
from .desktop import lacks, own
from .models.spend import cap_of
from .prompt import done, note, say, ticking, under_way
from .providers import (PROVIDERS_FILE, api_names, capped, defined, gaps, goes_to, in_use, keep_in_use, ledger,
                        model_arg, name as model_name, provider_of, saved)
from .session import NONE, Options, live
from .voice import hearing

# A session as kalino start has it: it plans while the screen still settles, thinks a bounded while, lasts a day, goes over
# to the model that kalino login picks meanwhile, and shows the user a conversation.
# ahead and hold: as early = model asks, when the user picks it (--early model)
START_SESSION = Options(look=True, jpeg=True, think_cap=256, timeout=86400.0, follow=True, conversation=True, ahead=1,
                        hold=0.5)
START_LOCK = DATA / "start.lock"         # held while a kalino start runs: one at a time on a desktop
RUNS = DATA / "runs"                     # the records of the sessions, a folder each, named by when it began (NAMED)
NAMED = "%Y%m%d-%H%M%S"
KEEP_SHOTS = 3                           # the sessions, the latest, whose screenshots stay on disk
KEEP_DAYS = 14                           # days a session's record stays at all
STILL_MISSING = 30.0                     # seconds with no more of it after which the user is told what else to do


@dataclass(frozen=True)
class Asked:
    """What kalino is asked for on its command line: a model for this time, how it is set up, and the session itself."""
    api: str = ""
    model: str = ""
    model_url: str = ""
    key_file: str = ""
    no_mic: bool = False
    threads: int = 4
    port: int = 0
    out: str = ""
    settled: bool = False                # the model has just been picked and said, by kalino login
    session: Options = START_SESSION

    @property
    def names_a_model(self) -> bool:
        return bool(self.api or self.model or self.model_url)


@contextmanager
def _alone() -> Iterator[bool]:
    """This desktop held for one kalino start: whether it is ours, or another has it."""
    START_LOCK.parent.mkdir(parents=True, exist_ok=True)
    with open(START_LOCK, "a") as lock:
        try:
            locks.hold(lock, wait=False)
        except OSError:
            yield False
        else:
            yield True


def running() -> bool:
    """Whether a kalino start is under way on this desktop, in another terminal."""
    with _alone() as ours:
        return not ours


def start(asked: Asked = Asked()) -> int:
    """This desktop, its microphone and a model in one go, then live until Ctrl-C. Esc stops whatever is under way and
    the next words are a new request; Esc pressed twice pauses all of it until the user says "continue" or presses Enter
    here. One at a time: a second would drive the same screen and answer the same key."""
    if trouble := own.problems():
        say("\n".join(trouble))
        return 2
    with _alone() as ours:
        if not ours:
            say(tr("Kalino is already running (in another terminal?): one at a time"))
            return 2
        return _start(asked)


def _start(asked: Asked) -> int:
    try:
        key = str(json.loads(Path(asked.key_file).read_text())["key"]).strip() if asked.key_file else ""
    except (OSError, ValueError, KeyError, TypeError):
        say(tr("--key-file takes a JSON file with a key field, such as {example}; {file} is not one",
               example='{"key": "…"}', file=asked.key_file))
        return 2
    names = api_names()                  # read now: a settings file that cannot be is said before anything begins
    if asked.api and asked.api not in names:
        say(tr("No provider is named {name}: one of {names}", name=asked.api, names=", ".join(names)))
        return 2
    if asked.no_mic and _untyped(asked):
        return 2
    if not asked.no_mic and (why := hearing.missing()):
        say(why)
        return 2
    out = Path(asked.out) if asked.out else new_run(RUNS)
    out.mkdir(parents=True, exist_ok=True)
    agent, ears = own.Agent(out / "agent.log", port=asked.port), hearing.Hearing(out, asked.threads)
    up, heard = Behind(agent.__enter__), None if asked.no_mic else Behind(ears)       # both while the model is picked
    try:
        return _started(asked, key, out, agent, up, ears, heard)
    except RuntimeError as e:
        say(str(e))
        return 2
    finally:
        ears.stop()
        agent.__exit__(None, None, None)
        up.finished.wait(30)             # one that came up after it was stopped: stopped now
        agent.__exit__(None, None, None)
        for b in (up, heard):
            if b:
                b.release()


def _started(asked: Asked, key: str, out: Path, agent: own.Agent, up: Behind, ears: hearing.Hearing,
             heard: Behind | None) -> int:
    """The start once the agent and the ears are under way: the agent first, since what it finds missing is to be said
    before anything is asked; then the model, then the ears, then the session. With no microphone it goes on typed, as
    kalino --no-mic does, until the next start."""
    up.wait(tr("Connecting to the screen, mouse and keyboard"))
    if heard and not agent.health.get("mic"):
        say(tr(own.HERE.recorder))
        ears.stop()
        if _untyped(asked):
            return 2
        heard = None
    _permitted(agent, voice=heard is not None)
    done(tr("Connected to the screen, mouse and keyboard"), up.seconds)
    chosen = _named(asked, key) if asked.names_a_model else _usual(quiet=asked.settled)
    if chosen is None:
        return 2
    kind, cfg = chosen
    if kind and (need := gaps(kind, cfg)):
        say(choose.needs(kind, cfg, need))
        return 2
    if kind and asked.names_a_model:     # this time only: what kalino starts with stays as it is
        done(tr("Model: {name}, this time only. For every time: {command}", name=model_name(kind, cfg),
                command=choose.for_good(kind, cfg)))
    elif kind:                           # kept now, whatever comes after: not asked for again
        keep_in_use(kind, cfg)
    session = replace(asked.session, **agent.reach(), out=str(out), pick_model=not kind)
    if kind:
        session = replace(session, model=model_arg(kind, cfg), key=cfg.get("key", ""),
                          **({"model_url": cfg["url"], "terse": True} if kind == "server" else {}),
                          **({"spend_cap": cap_of(cfg.get("cap") or 0)} if capped(kind) else {}))
    if heard:
        port = heard.wait(lambda: tr("Loading speech recognition") if ears.coming() is None else
                          tr("Getting the voice models (once)"), lambda: _far(ears.coming()))
        done(tr("Speech recognition is ready, on this computer"), heard.seconds)
        session = replace(session, mic=agent.url, qvoice=f"ws://127.0.0.1:{port}/ws",
                          hotwords=own.vocabulary(agent.health.get("dock") or ()))
    _ready(kind, cfg, agent, heard is not None, asked.session.text)
    return _while_up(agent, lambda: live(session))


def _untyped(asked: Asked) -> bool:
    """Whether a start that only reads what is typed has nothing to read: off a terminal, with nothing put after the
    command (said so)."""
    if asked.session.text or sys.stdin.isatty():
        return False
    say(tr("Typing only: put what to do after it: kalino --no-mic \"open the calculator\""))
    return True


def _named(asked: Asked, key: str) -> tuple[str, dict] | None:
    """The model the command line names, over its kept settings; None (and why) when that is not one to use."""
    if asked.api:                        # an API: its key kept, else its environment's, else asked for
        return choose.api(asked.api, asked.model, ask=sys.stdin.isatty())
    url = choose.address(asked.model_url) if asked.model_url else ""
    if asked.model:
        kind, own_model = provider_of(asked.model)
        given = {"model": own_model, "url": url if kind == "server" else "", "key": key}
        return kind, {**saved(kind), **{k: v for k, v in given.items() if v}}
    chosen = choose.local_server((url,), key or choose.server_key(url))        # a server: the model it serves
    if chosen is None:
        say(tr("No model answers at {url} (its key: --key-file)", url=asked.model_url))
    return chosen


def _usual(quiet: bool = False) -> tuple[str, dict] | None:
    """The model kalino starts with: the one in use (said, unless `quiet`), else one picked here (else, off a terminal, a
    server found on this computer). NONE when none is and the agent's menu can pick one later, None when it cannot."""
    for said in defined()[1]:
        say(tr("Left out of {file}: {why}", file=PROVIDERS_FILE, why=said))
    chosen = in_use()
    if chosen and chosen[0] == "server":         # the model is the server's to say: the one it serves now
        now = choose.following(chosen[1])
        if now is None:                          # stopped since: asked again, as when nothing was picked
            say(tr("The server used last time does not answer: {url}", url=chosen[1].get("url", "")))
        chosen = ("server", now) if now else None
    if chosen:
        if not quiet:
            done(tr("Model: {name}, as last time (kalino login changes it)", name=model_name(*chosen)))
        return chosen
    terminal, menu = sys.stdin.isatty(), own.HERE.menu
    chosen = choose.setup() if terminal else choose.local_server()
    if chosen:
        done(tr("Model: {name}, remembered (kalino login changes it)", name=model_name(*chosen)))
    elif menu:
        return NONE
    elif terminal:
        say(tr("Nothing picked"))
    else:
        choose.no_model()
    return chosen


# ---------------------------------------------------------------------------------------------- what is waited for

def _permitted(agent: own.Agent, voice: bool) -> None:
    """Waits while the user grants what the system asks them for (a Mac's four): looked at every second by a new process
    of the agent, as a running one never sees some of them granted, and each ticked once it is there. Then the agent is
    started anew, so that it begins with them all."""
    if not lacks(agent.health, voice):
        return
    say("\n" + tr("Kalino needs these permissions for the terminal you are using.") + "\n"
        + tr("Turn each of them on in {where}:", where=tr(own.HERE.allow)) + "\n")
    while missing := lacks(agent.health, voice):
        called = dict(zip(agent.health["missing"], agent.health.get("missing_names") or ()))
        names = {p: called.get(p, p) for p in missing}
        there: set[str] = set()
        since = time.monotonic()         # when one of them last came

        def look() -> dict[str, bool]:
            nonlocal since
            if agent.proc.poll() is not None:
                raise RuntimeError(tr("Kalino was quit from its menu; stopped."))
            if came := agent.granted(names) - there:
                there.update(came)
                since = time.monotonic()
            return {name: k in there for k, name in names.items()}

        def hint() -> str:
            return (tr("On, and still no ✓? Quit the terminal app, open it again and run kalino.")
                    if time.monotonic() - since > STILL_MISSING else
                    tr("If asked to quit the terminal, choose Later. This goes on by itself."))
        ticking(look, hint)
        agent.again()
    print()


def _far(coming: hearing.Download | None) -> str:
    """How far the models' download is: how much of all, how fast, how much longer."""
    if coming is None:
        return ""
    far = f"{coming.done / 1e6:.0f}/{coming.total / 1e6:.0f} MB"
    if coming.pace is None:
        return far
    if coming.pace < 1e3:
        return far + tr(", nothing is coming just now")
    return far + tr(", {pace} MB/s, about {left} left", pace=f"{coming.pace / 1e6:.1f}",
                    left=_about((coming.total - coming.done) / coming.pace))


def _about(seconds: float) -> str:
    """A time as one says it: tens of seconds, then minutes, then hours."""
    if seconds < 55:
        return tr("{n} s", n=max(10, 10 * math.ceil(seconds / 10)))
    return tr("{n} min", n=math.ceil(seconds / 60)) if seconds < 5400 else tr("{n} h", n=round(seconds / 3600))


def _ready(kind: str, cfg: dict, agent: own.Agent, voice: bool, text: str = "") -> None:
    """The last lines before the session: what to do now, where what is heard and seen goes, what it may cost, and how
    to stop it."""
    hears, system = voice and agent.hears(), own.HERE
    print()
    if not kind:
        say(tr("No model yet: {how}.", how=tr(system.pick)))
    say(tr("Ready. {wake}", wake=tr(system.wake)) if voice and not hears else
        tr("Ready: just speak, or type here.") if voice and sys.stdin.isatty() else
        tr("Ready: just speak.") if voice else tr("On it.") if text else tr("Ready."))
    if kind:
        where = goes_to(kind, cfg)
        note(tr("What it hears (people nearby too), as text, and screenshots go to {where}.", where=where)
             if voice else tr("What you type and screenshots go to {where}.", where=where))
        if capped(kind):
            note(tr("Spending: ${spent} of at most ${cap} (kalino login {kind} --cap 10 changes it).",
                    cap=f"{cap_of(cfg.get('cap') or 0):g}", spent=f"{ledger(kind).spent():.2f}", kind=kind))
        elif kind not in ("server", "chatgpt"):
            note(tr("What it costs, it bills you itself; there is no cap here."))
    note(tr("Ctrl-C quits.") if not hears else tr("{hush} Ctrl-C quits.", hush=tr(system.hush)) if system.hush else
         tr("It listens until you quit with Ctrl-C."))
    print()


# ---------------------------------------------------------------------------------------------- the session's life

def _interrupt() -> None:
    """Ctrl-C to the main thread, from another: a signal wakes it from a wait where a thread can be sent one; elsewhere
    (Windows) it comes once the wait is over (the session's are short)."""
    if hasattr(signal, "pthread_kill"):
        signal.pthread_kill(threading.main_thread().ident, signal.SIGINT)
    else:
        _thread.interrupt_main()


def _while_up(agent: own.Agent, run: Callable[[], int]) -> int:
    """`run` (the live session) for as long as the agent is up: when it ends first (quit from its menu, or it failed),
    the session stops as Ctrl-C stops it, and that is said."""
    ended, lock, gone = threading.Event(), threading.Lock(), []
    ignored = signal.getsignal(signal.SIGINT) is signal.SIG_IGN
    if ignored:                          # begun by a script's &: Ctrl-C stays ignored, the agent's end does not
        signal.signal(signal.SIGINT, lambda *at: gone and signal.default_int_handler(*at))

    def watch() -> None:
        while not ended.wait(0.5):
            if agent.proc.poll() is not None:
                with lock:
                    if not ended.is_set():
                        gone.append(agent.proc.returncode)
                        _interrupt()
                return

    threading.Thread(target=watch, name="agent-watch", daemon=True).start()
    try:
        try:
            code = run()
        finally:
            with lock:
                ended.set()
    except KeyboardInterrupt:
        if not gone:
            raise
        code = 1
    finally:
        if ignored:
            signal.signal(signal.SIGINT, signal.SIG_IGN)
    if not gone:
        return code
    if gone[0] == 0:
        say(tr("Kalino was quit from its menu; stopped."))
        return 0
    said = agent.log.read_text(errors="replace")[-1500:].strip() if agent.log.exists() else ""
    say(tr("Kalino's agent stopped (exit {code}); stopped too.", code=gone[0])
        + ("\n" + tr("Its log:") + "\n" + said if said else ""))
    return 2


def new_run(runs: Path) -> Path:
    """A new session's folder under runs, it and they readable by the user alone. What was said, typed and seen in the
    ones before does not stay for good: their screenshots go but for the latest KEEP_SHOTS - 1 (one is written for every
    step), and after KEEP_DAYS all of it. Called with this desktop held, so no session under way loses its own."""
    runs.mkdir(parents=True, exist_ok=True)
    runs.chmod(0o700)
    older = sorted(d for d in runs.iterdir() if d.is_dir() and not d.is_symlink())
    for d in older:
        d.chmod(0o700)
    for d in older[:max(0, len(older) - (KEEP_SHOTS - 1))]:
        shutil.rmtree(d / "shots", ignore_errors=True)
    for d in older:
        if _began(d) < time.time() - KEEP_DAYS * 86400:
            shutil.rmtree(d, ignore_errors=True)
    out = runs / time.strftime(NAMED)
    out.mkdir(mode=0o700, exist_ok=True)
    return out


def _began(run: Path) -> float:
    """When a session began, by its folder's name; a folder named otherwise is none of ours, and never old."""
    try:
        return time.mktime(time.strptime(run.name, NAMED))
    except (ValueError, OverflowError):
        return math.inf


class Behind:
    """Work begun in a thread as kalino starts, under way while the model is picked (the agent coming up, speech
    recognition loading): when it began and ended, and what it gave or raised. The thread stays until release(): on
    Linux a process it started is ended with it (beside's parent-death signal follows the thread that started the
    process, not the process)."""

    def __init__(self, work: Callable[[], object]):
        self.began, self.ended = time.monotonic(), 0.0
        self.value: object = None
        self.error: BaseException | None = None
        self.finished, self._released = threading.Event(), threading.Event()
        threading.Thread(target=self._run, args=(work,), name="start-behind", daemon=True).start()

    def _run(self, work: Callable[[], object]) -> None:
        try:
            self.value = work()
        except BaseException as e:           # raised again where it is waited for
            self.error = e
        self.ended = time.monotonic()
        self.finished.set()
        self._released.wait()

    def release(self) -> None:
        """Lets the thread end, once what it started is stopped."""
        self._released.set()

    def wait(self, label: str | Callable[[], str], far: Callable[[], str] = str) -> object:
        """What it gave, once done; `label` said meanwhile, and how far it is."""
        under_way(label, self.finished.is_set, self.began, far)
        if self.error is not None:
            raise self.error
        return self.value

    @property
    def seconds(self) -> float:
        return self.ended - self.began
