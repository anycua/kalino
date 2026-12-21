"""Command line: `kalino` (start) listens and acts on this computer; `kalino login` and `kalino logout` pick the
model and forget it; `kalino live` does a task on a real screen with a real model."""
from __future__ import annotations

import argparse
import fcntl
import json
import signal
import socket
import subprocess
import sys
import threading
import time
from dataclasses import replace
from pathlib import Path
from typing import Callable

from huggingface_hub.utils import disable_progress_bars

from . import choose
from .base.lang import tr
from .base.places import AGENT_TOKEN, DATA
from .providers import (PROVIDERS, PROVIDERS_FILE, NoModel, Providers, SettingsError, api_names, api_url, capped,
                        catalog, chat_form, defined, gaps, in_use, keep_in_use, keyed, ledger as provider_ledger,
                        log_out, model_arg, name as model_name, provider_of, saved, wrong)
from .desktop import own
from .desktop.mac import MacDesktop
from .desktop.osworld import OSWorldDesktop
from .voice.endpoint import Endpointer, JevEndpointer
from .voice.listen import Listener, LocalEndpointer
from .engine.live import LIVE_CORE, LIVE_VOICE_CORE, Live
from .judge.safety import ACT_KINDS, kind_name
from .models import chatgpt as chatgpt_plan
from .models.chat import ChatClient
from .models.chatgpt import ChatGPTClient, Session
from .models.claude import ClaudeClient
from .models.server import RESENDS, server_kind
from .models.spend import Ledger, cap_of
from .models.systemone import SystemOne
from .planner.chatgpt import ChatGPTPlanner
from .planner.claude import ClaudePlanner
from .planner.compact import MAX_STEPS
from .planner.vlm import VLMPlanner
from .voice.qvoice import AgentMic, Clip, ClipMic, hear, speak
from .voice.recognizer import GATEWAY_PORT, context, download, downloaded, serve_gateway

ROOT = Path(__file__).resolve().parents[1]


def planner_for(kind: str, cfg: dict, args: argparse.Namespace, think: str, spoken: bool, mac: bool = False):
    """A planner on provider `kind` (providers.catalog) with its settings, as kalino live is set: the run's first
    one, and each one the user picks from the Mac's menu. An API the user defined without its prices is not counted:
    it bills them itself. `mac`: the desktop is a Mac, which the hosted models are told."""
    if kind == "chatgpt":
        return ChatGPTPlanner(ChatGPTClient(cfg["model"], Session(Path(args.chatgpt_store))),
                              think=think, effort=args.effort, max_calls=args.max_calls, spoken=spoken, mac=mac)
    ledger = None
    if capped(kind):
        cap = cap_of(cfg.get("cap") or 0)
        ledger = (Ledger(Path(args.spend_ledger), cap, prices=catalog()[kind].prices) if args.spend_ledger else
                  provider_ledger(kind, cap))
    if kind == "claude":
        return ClaudePlanner(ClaudeClient(cfg["model"], ledger, key=cfg.get("key", ""), url=cfg.get("url", "")),
                             think=think, effort=args.effort, max_calls=args.max_calls, spoken=spoken, mac=mac)
    if chat_form(kind, cfg["model"]):   # an API, or a model of the user's own server that is no Qwen
        return ChatGPTPlanner(ChatClient(cfg["model"], cfg.get("key", ""), api_url(kind, cfg), ledger),
                              think=think, effort=args.effort, max_calls=args.max_calls, spoken=spoken, mac=mac)
    server = server_kind(cfg["url"], cfg.get("key", ""))    # llama-server and Ollama take every picture each time
    return VLMPlanner(cfg["url"], cfg["model"], key=cfg.get("key", ""), think=think, effort=args.effort,
                      recheck=args.recheck, think_switch=args.think_switch, think_cap=args.think_cap,
                      batch=args.batch, terse=args.terse, quiet=args.quiet, bare=args.bare,
                      server_continues=args.server_continues,
                      dialect=args.dialect or ("qwen4" if "qwen4" in cfg["model"].lower() else "qwen3"),
                      final_think=args.final_think, spoken=spoken, regroup=args.regroup,
                      warm_up=not args.no_warm,
                      resend=args.resend_images or server in RESENDS, server=server,
                      delta=args.delta, delta_whole=args.delta_whole,
                      image_max=args.keep_pictures, fold=args.fold)


def live(args: argparse.Namespace) -> int:
    """One task on a real screen: the core, the model planner and a desktop, on the wall clock."""
    if args.pick_model and not args.computer:
        print(tr("--pick-model needs --computer: the model is picked in the Mac's menu bar"))
        return 2
    key, model = args.key, args.model
    kind, own_model = provider_of(model)    # chatgpt:<model>, claude-*, deepseek:<model> and the like, or a server's
    paid = kind == "claude" or keyed(kind)
    gateway = ""
    if paid:                             # the user's key for that API (and a gateway's url) as kept in the settings
        given = json.loads(Path(args.api_key_file).read_text()) if args.api_key_file else saved(kind)
        key, gateway = key or given.get("key", ""), given.get("url", "")
    elif kind == "server" and args.key_file:
        endpoint = json.loads(Path(args.key_file).read_text())
        key, model = endpoint["key"], model or endpoint.get("model", "")
    model = model or "qwen3.8-27b"
    out = Path(args.out or ROOT / "runs" / "live" / time.strftime("%Y%m%d-%H%M%S"))
    out.mkdir(parents=True, exist_ok=True)
    mac = False                          # the desktop is a Mac (its agent says so)
    if args.computer:
        token = Path(args.computer_token_file).read_text().strip() if Path(args.computer_token_file).exists() else ""
        desk = MacDesktop(args.computer, out / "shots", token=token, jpeg=args.jpeg, width=args.picture_width)
        health = desk.health()
        mac, missing = bool(health.get("mac")), health.get("missing") or []
        if missing:
            print(tr("The Mac is missing these permissions: {missing} (run kalino-agent --check on the Mac to see what each is for)", missing=", ".join(missing)))
            return 2
    else:
        token = Path(args.agent_token_file).read_text().strip() if args.agent_token_file else ""
        desk = OSWorldDesktop(args.desktop, out / "shots", after=args.after, agent=args.agent, settle=args.settle,
                              jpeg=args.jpeg, width=args.picture_width, agent_token=token)
    voices = args.voice or []
    think = "off" if args.no_thinking else args.think
    dialect = ("claude" if kind == "claude" else "chatgpt" if kind == "chatgpt" or chat_form(kind, model) else
               args.dialect or ("qwen4" if "qwen4" in model.lower() else "qwen3"))
    spoken = bool(voices) or bool(args.mic or args.mic_clips)

    def make(kind: str, cfg: dict):
        return planner_for(kind, cfg, args, think, spoken, mac)

    if args.pick_model:                  # none yet: the Mac's menu picks one, and NoModel says so meanwhile
        first, planner = NONE, NoModel()
    else:
        first = ((kind, {"model": own_model}) if kind == "chatgpt" else
                 (kind, {"model": own_model, "key": key, "cap": args.spend_cap, "url": gateway}) if paid else
                 ("server", {"url": args.model_url, "key": key, "model": model}))
        planner = make(*first)
    jevs: list[Endpointer] = []              # open microphone: a fresh endpointer for each utterance
    mic = None                               # a live microphone, listened to all the run
    if args.mic:
        mic = AgentMic(args.mic, token)          # the agent the desktop is: its token
    elif args.mic_clips:
        mic = ClipMic([Path(v) for v in args.mic_clips], gap=args.gap)
    listener = Listener.load() if (args.open_mic or mic) and args.turns == "local" else None

    def endpointer() -> Endpointer | None:
        if not args.open_mic and mic is None:
            return None
        jevs.append(LocalEndpointer(listener) if listener else
                    JevEndpointer(args.jev, json.loads(Path(args.jev_key_file).read_text())["key"]))
        return jevs[-1]

    listen = None
    if mic is not None:
        def listen(utterance):
            hear(args.qvoice, mic, endpointer, args.context, utterance)
        config, said, then = replace(LIVE_VOICE_CORE, ahead=bool(args.ahead), hold=args.hold, session=True), None, []
    elif voices:
        spoken_reqs = [lambda heard, c=_clip(Path(v)): speak(args.qvoice, c, heard, args.context, endpointer())
                       for v in voices]
        config = LIVE_CORE if args.wait_final else replace(LIVE_VOICE_CORE, ahead=bool(args.ahead), hold=args.hold)
        said, then = spoken_reqs[0], spoken_reqs[1:]
    else:
        config, said, then = LIVE_CORE, None, args.then
    watcher = SystemOne(args.watch) if args.watch else None
    if watcher:
        print(f"watching: {watcher.model} ({args.watch})")
    if args.dangerously_skip_approvals:
        print(tr("{kinds}: done without asking you first.",
                 kinds=tr(", ").join(kind_name(k) for k in args.dangerously_skip_approvals)))
    asks = tuple(k for k in ACT_KINDS if k not in args.dangerously_skip_approvals)
    runtime = Live(desk, planner, out / "trace.jsonl",
                   replace(config, session=bool(then) or mic is not None, asks=asks, check_done=args.check_done),
                   look=args.look, enter=mic is not None and sys.stdin.isatty(), watcher=watcher)
    menu = Providers(desk, make, runtime.use, first) if args.computer else None   # the menu bar picks the model
    if menu is not None:
        menu.start()
    try:
        result = runtime.run(args.text, timeout=args.timeout, speak=said, then=then, gap=args.gap, listen=listen)
    finally:
        if menu is not None:
            menu.stop()
    planner = runtime.planner                # the model at the end (the user may have picked another meanwhile)
    calls = [{"request": c.request, "seconds": round(c.seconds, 3), "prompt_tokens": c.prompt_tokens,
              "cached_tokens": c.cached_tokens, "completion_tokens": c.completion_tokens, "finish": c.finish,
              "think": c.think, "first": c.first, "parts": c.parts, "written": c.written, "cost": c.cost,
              "reply": c.reply, **({"model": c.model} if getattr(c, "model", "") else {})}
             for p in runtime.planners for c in p.calls]
    summary = {"text": args.text, "voice": voices[0] if voices else None,
               **({"then": voices[1:] or args.then} if len(voices) > 1 or args.then else {}),
               "open_mic": args.open_mic or mic is not None,
               **({"turns": args.turns} if args.open_mic or mic is not None else {}),
               **({"mic": args.mic or [str(v) for v in args.mic_clips]} if mic is not None else {}),
               "wait_final": args.wait_final,
               "ahead": args.ahead, "hold": args.hold,
               "model": model, "dialect": dialect, "thinking": think, "recheck": args.recheck,
               **({"server": planner.server, "resend": planner.resend} if isinstance(planner, VLMPlanner) else {}),
               "batch": args.batch, "terse": args.terse, "quiet": args.quiet, "bare": args.bare,
               "server_continues": args.server_continues,
               "final_think": args.final_think, "look": args.look, "jpeg": args.jpeg,
               "picture_width": args.picture_width, "delta": args.delta, "delta_whole": args.delta_whole,
               "effort": args.effort, "think_switch": args.think_switch, "think_cap": args.think_cap,
               "check_done": args.check_done, **result.summary(), "speech": result.speech,
               "endpoint": (jevs[0].log if len(jevs) == 1 else [j.log for j in jevs]) if jevs else None,
               "says": result.says, "calls": calls, "warmups": planner.warmups, "done_checks": runtime.done_checks,
               "resalted": planner.resalted,
               **({"spend": spent} if callable(getattr(planner, "spend", None)) and (spent := planner.spend()) else {}),
               **({"planners": [type(p).__name__ for p in runtime.planners]} if len(runtime.planners) > 1 else {}),
               "steps": [s.__dict__ for s in result.steps],
               "settle": desk.waits if args.settle or args.computer else None,
               "rests": desk.rests if (args.settle or args.computer) and args.look else None,
               "lookups": getattr(desk, "lookups", None)}     # ms per click reading the controls under it
    (out / "result.json").write_text(json.dumps(summary, ensure_ascii=False, indent=1))
    print(f"recorded in {out}")         # the summary is in result.json there, not on the user's terminal
    if getattr(planner, "capped", False):
        return 3                         # the approved sum is spent, or the plan said no: a set of runs stops here
    return 0 if result.status in ("done", "replied") else 1


def login(args: argparse.Namespace) -> int:
    """Pick the model and give what it needs, as the first kalino does: the ChatGPT plan (signed in in the browser),
    an API with your key (one you defined too), or your own server; `which` skips the first question. Kept as the one
    in use: kalino starts with it, and the menu bar shows it."""
    for said in defined()[1]:
        print(tr("Left out of {file}: {why}", file=PROVIDERS_FILE, why=said))
    which, terminal = args.which, sys.stdin.isatty()
    known = ["chatgpt", *api_names(), "server"]
    if which and which not in known:
        print(tr("No provider is named {name}: one of {names}", name=which, names=", ".join(known)))
        return 2
    refused = (wrong(which, "cap", args.cap or "") or wrong(which, "model", args.model or "")) if which else ""
    if refused:
        print(refused)
        return 2
    if not which:
        if not terminal:
            print(tr("kalino login asks in a terminal; or name the provider, such as kalino login deepseek "
                     "(its key on standard input)"))
            return 2
        chosen = choose.setup()
    elif which == "chatgpt":
        chosen = choose.plan(model=args.model, port=args.port, open_browser=not args.no_browser, ask=terminal)
    elif which == "server":
        chosen = choose.server() if terminal else None
        if not terminal:
            print(tr("kalino login server asks in a terminal; or name the server: kalino --server http://…/v1"))
    else:
        chosen = choose.api(which, args.model, ask=terminal, again=True)
    if chosen is None:
        return 2
    kind, cfg = chosen
    if args.cap and not capped(kind):
        print(tr("{provider} has no prices written down, so no cap applies: it bills you itself",
                 provider=catalog()[kind].title))
    cfg = {**cfg, **({"cap": args.cap} if args.cap and capped(kind) else {})}
    need = gaps(kind, cfg)
    if need:
        print(_needs_line(kind, cfg, need))
        return 2
    keep_in_use(kind, cfg)
    cap = (tr("; it may spend up to {cap} USD (kalino login {kind} --cap changes it)", cap=cfg.get("cap") or "0",
              kind=kind) if capped(kind) else "")
    print(tr("Ready: {name}{cap}. kalino starts with it", name=model_name(kind, cfg), cap=cap))
    return 0


def logout(args: argparse.Namespace) -> int:
    """Log out (providers.log_out): the next kalino asks which model to use."""
    still = log_out(plan_store=Path(args.store))
    print(tr("Logged out: the ChatGPT sign-in and the keys kept on this machine are gone; kalino asks which model next "
             "time"))
    for env in still:
        print(tr("{env} still gives a key from this environment; unset it to stop that", env=env))
    return 0


HEAR_WITHIN = 180.0                      # seconds the recognizer may take to load and listen


def _needs_line(kind: str, cfg: dict, need: list[str]) -> str:
    """What a provider kalino start was given still needs (providers.gaps), or what is wrong with it, and the command
    that gives it."""
    b = catalog()[kind]
    title = tr(b.title)
    if "login" in need:
        return tr("{provider} is not signed in: kalino login chatgpt", provider=title)
    how = (tr("kalino --server http://…/v1 --model <name>") if kind == "server" else
           f"kalino login {kind}" + (" --cap 5" if "cap" in need else "") + (" --model <name>" if "model" in need else ""))
    said = [w for f in need if (w := wrong(kind, f, str(cfg.get(f) or "")))]
    if said:
        return f"{said[0]} ({how})"
    fields = tr(", ").join(tr(f.title) for f in b.fields if f.name in need)
    return tr("{provider} still needs: {fields}; {how}", provider=title, fields=fields, how=how)


def _while_up(agent: own.Agent, run: Callable[[], int]) -> int:
    """`run` (the live session) for as long as the agent is up: when it ends first (quit from the Mac's menu bar, or
    it failed), the session stops as Ctrl-C stops it, and that is said."""
    ended, lock, gone = threading.Event(), threading.Lock(), []

    def watch() -> None:
        while not ended.wait(0.5):
            if agent.proc.poll() is not None:
                with lock:
                    if not ended.is_set():
                        gone.append(agent.proc.returncode)   # Ctrl-C, to the main thread: wakes it from a wait
                        signal.pthread_kill(threading.main_thread().ident, signal.SIGINT)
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
    if not gone:
        return code
    if gone[0] == 0:
        print(tr("The agent was quit (from the menu bar); stopped."))
        return 0
    said = agent.log.read_text(errors="replace")[-1500:].strip() if agent.log.exists() else ""
    print(tr("The agent stopped (exit {code}); stopped too.", code=gone[0])
          + ("\n" + tr("Its log:") + "\n" + said if said else ""))
    return 2


def _listening(port: int, proc: subprocess.Popen, within: float) -> bool:
    deadline = time.monotonic() + within
    while proc.poll() is None and time.monotonic() < deadline:
        try:
            socket.create_connection(("127.0.0.1", port), timeout=1).close()
            return True
        except OSError:
            time.sleep(0.2)
    return False


NONE = ("", {})                          # no model yet: the Mac's menu picks one


START_LOCK = DATA / "start.lock"         # held while a kalino start runs: one at a time on a desktop


def start(args: argparse.Namespace) -> int:
    """This desktop, its microphone and a model in one go: the agent comes up on this desktop (a Mac, or Linux on
    X11) and the recognizer on this CPU, then live listens until Ctrl-C. Esc stops whatever is under way and the next
    words are a new request; Esc pressed twice pauses all of it until the user says "continue" or presses Enter
    here. One at a time: a second would drive the same screen and answer the same key."""
    trouble = own.problems()
    if trouble:
        print("\n".join(trouble))
        return 2
    START_LOCK.parent.mkdir(parents=True, exist_ok=True)
    with open(START_LOCK, "a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            print(tr("Kalino is already running (in another terminal?): one at a time"))
            return 2
        return _start(args)


def _start(args: argparse.Namespace) -> int:
    try:
        given_key = str(json.loads(Path(args.key_file).read_text())["key"]).strip() if args.key_file else ""
    except (OSError, ValueError, KeyError, TypeError):
        print(tr("--key-file takes a JSON file with a key field, such as {example}; {file} is not one",
                 example='{"key": "…"}', file=args.key_file))
        return 2
    terminal = sys.stdin.isatty()
    if args.api and args.api not in api_names():
        print(tr("No provider is named {name}: one of {names}", name=args.api, names=", ".join(api_names())))
        return 2
    voice = not args.no_mic
    if not voice and not args.text:
        print(tr("Typing only: put what to do after it: kalino --no-mic \"open the calculator\""))
        return 2
    out = Path(args.out or DATA / "runs" / time.strftime("%Y%m%d-%H%M%S"))
    out.mkdir(parents=True, exist_ok=True)
    disable_progress_bars()              # a download behind the picking draws nothing over it
    agent = own.Agent(out / "agent.log", port=args.port)
    up = Behind(agent.__enter__)         # both under way at once, while the model is picked
    hearing = Hearing(out, args.threads)
    first = voice and not downloaded()
    heard = Behind(hearing) if voice else None
    try:
        return _started(args, given_key, terminal, out, agent, up, heard, first)
    except RuntimeError as e:
        print(e)
        return 2
    finally:
        hearing.stop()
        agent.__exit__(None, None, None)
        up.finished.wait(30)             # one that came up after it was stopped: stopped now
        agent.__exit__(None, None, None)
        for b in (up, heard):
            if b:
                b.release()


def _started(args: argparse.Namespace, given_key: str, terminal: bool, out: Path, agent: own.Agent, up: Behind,
             heard: Behind | None, first: bool) -> int:
    """kalino start once the agent and speech recognition are under way: the model (the one in use, else picked
    here), then each of them waited for, what is under way said meanwhile, then the live session."""
    if args.api:                         # an API named here: its key kept, else its environment's, else asked for
        chosen = choose.api(args.api, args.model, ask=terminal)
    elif args.model:                     # named here: over its kept settings (a key given to kalino login)
        kind, own_model = provider_of(args.model)
        url = choose.address(args.model_url) if args.model_url else ""
        named = {"model": own_model, "url": url} if kind == "server" else {"model": own_model}
        chosen = kind, {**saved(kind), **{k: v for k, v in named.items() if v}, **({"key": given_key} if given_key else {})}
    elif args.model_url:                 # a server named here: the model it serves (a Qwen first)
        url = choose.address(args.model_url)
        chosen = choose.local_server((url,), given_key or choose.server_key(url))
        if chosen is None:
            print(tr("No model answers at {url} (its key: --key-file)", url=args.model_url))
    else:                                # the one in use (the menu's or the last start's), else picked here
        for said in defined()[1]:
            print(tr("Left out of {file}: {why}", file=PROVIDERS_FILE, why=said))
        chosen = in_use()
        if chosen and chosen[0] == "server":     # the model is the server's to say: the one it serves now
            now = choose.following(chosen[1])
            if now is None:                      # stopped since: asked again, as when nothing was picked
                choose.say(tr("The server used last time does not answer: {url}", url=chosen[1].get("url", "")))
            chosen = ("server", now) if now else None
        menu = sys.platform == "darwin"  # a Mac's menu bar can pick one once started
        if chosen:
            choose.done(tr("The model: {name}, as last time (kalino login picks another)", name=model_name(*chosen)))
        elif terminal:
            chosen = choose.setup()
            if chosen is None:
                print(tr("Nothing picked") + (tr("; pick a model in the menu bar") if menu else ""))
        else:                            # no terminal to ask in: a server found here, else the commands that give one
            chosen = choose.local_server()
            if chosen is None and not menu:
                choose.no_model()
        if chosen is None and menu:
            chosen = NONE
    if chosen is None:
        return 2
    kind, cfg = chosen
    need = gaps(kind, cfg) if kind else []
    if need:
        print(_needs_line(kind, cfg, need))
        return 2
    up.wait(tr("Starting the agent on this Mac") if agent.mac else tr("Starting the agent on this desktop"))
    missing = agent.health.get("missing") or []
    if missing:                          # a Mac's: the system has asked the user for them by now
        print(tr("Grant the terminal app these permissions in System Settings > Privacy & Security, then run "
                 "kalino again: {missing}", missing=tr(", ").join(agent.health.get("missing_names") or missing)))
        return 2
    choose.done(tr("The agent is up ({input})", input=agent.health.get("input")), up.seconds)
    argv = ["live", args.text, *agent.live_args(), "--look", "--jpeg", "--think", args.think, "--effort",
            args.effort, "--ahead", str(args.ahead), "--hold", str(args.hold), "--check-done",
            str(args.check_done), "--think-cap", str(args.think_cap), "--timeout", str(args.timeout), "--out", str(out)]
    if args.dangerously_skip_approvals:
        argv += ["--dangerously-skip-approvals", ",".join(args.dangerously_skip_approvals)]
    if not kind:                         # none yet: picked in the menu (a Mac's)
        argv += ["--pick-model"]
    else:
        argv += ["--model", model_arg(kind, cfg)]
    if cfg.get("key"):                   # parsed here, in this process: the key never shows in a command line
        argv += ["--key", cfg["key"]]
    if kind == "server":
        argv += ["--model-url", cfg["url"], "--terse"]
    elif capped(kind):                   # a paid API: the cap the user set for it (kalino login, or the menu)
        argv += ["--spend-cap", cfg.get("cap") or "0"]
    if heard:
        if not agent.health.get("mic"):
            print(tr("This machine has no recorder (parec, pw-record or arecord) to hear the microphone with; "
                     "install pulseaudio-utils, or add --no-mic to type only"))
            return 2
        port = heard.wait(tr("Downloading speech recognition (Qwen3-ASR-0.6B, about 940 MB, once)") if first else
                          tr("Loading speech recognition (Qwen3-ASR-0.6B, on this CPU)"))
        choose.done(tr("Speech recognition is ready"), heard.seconds)
        argv += ["--mic", agent.url, "--turns", "local", "--qvoice", f"ws://127.0.0.1:{port}/ws",
                 "--context", context(own.vocabulary(named=agent.health.get("dock")))]  # dock and folders
    if kind:                             # the next start (and the menu) begins with this model
        keep_in_use(kind, cfg)
    else:
        choose.say(tr("No model yet: pick one in the menu bar"))
    choose.say(tr("Ready: ") + (
        tr("just speak; tap the key the menu bar names (right Command at first) to stop listening. Ctrl-C quits")
        if heard and agent.mac else tr("just speak. Ctrl-C quits") if heard else tr("on it")))
    return _while_up(agent, lambda: live(build_parser().parse_args(argv)))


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

    def wait(self, label: str) -> object:
        """What it gave, once done; `label…` said meanwhile."""
        choose.under_way(label, self.finished.is_set, self.began)
        if self.error is not None:
            raise self.error
        return self.value

    @property
    def seconds(self) -> float:
        return self.ended - self.began


class Hearing:
    """Speech recognition beside kalino start: its model fetched (the first time), then kalino hear in its own
    process until it listens; the port it listens on. stop() ends it, up or not yet."""

    def __init__(self, out: Path, threads: int):
        self.out, self.threads = out, threads
        self.proc: subprocess.Popen | None = None
        self.lock, self.stopped = threading.Lock(), False

    def __call__(self) -> int:
        try:
            download()
        except Exception as e:               # no network, the hub down, a full disk: said, not a traceback
            raise RuntimeError(tr("The speech recognition model did not download ({error}); try again, or add "
                                  "--no-mic to type only", error=f"{type(e).__name__}: {e}")) from None
        port = own.free_port()
        with self.lock:
            if self.stopped:
                return port
            self.proc = own.beside([sys.executable, "-m", "kalino", "hear", "--port", str(port),
                                    "--threads", str(self.threads)], self.out / "hear.log")
        if not _listening(port, self.proc, HEAR_WITHIN):
            raise RuntimeError(tr("Speech recognition did not start:") + "\n"
                               + (self.out / "hear.log").read_text(errors="replace")[-1500:])
        return port

    def stop(self) -> None:
        with self.lock:
            self.stopped = True
            own.stop(self.proc)


def _clip(path: Path) -> Clip:
    """A recorded clip: where its speech sits is in voices.json, two folders up."""
    info = json.loads((path.parent.parent / "voices.json").read_text(encoding="utf-8"))
    line = info[path.parent.name]["lines"][path.stem]
    return Clip(path, line["speech_start"], line["speech_end"])


def skipped(value: str) -> tuple[str, ...]:
    """--dangerously-skip-approvals: all, or some of the kinds of act (judge.safety.ACT_KINDS), comma-separated."""
    named = tuple(dict.fromkeys(k.strip() for k in value.split(",") if k.strip()))
    kinds = ACT_KINDS if named == ("all",) else named
    if not kinds or any(k not in ACT_KINDS for k in kinds):
        raise argparse.ArgumentTypeError(f"all, or some of {','.join(ACT_KINDS)}: not {value!r}")
    return kinds


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="kalino", description="Kalino: operate the computer by speaking (or typing)")
    sub = ap.add_subparsers(dest="cmd", required=True)
    lp = sub.add_parser("live", help="do one thing on a real screen with a real model")
    lp.add_argument("text", nargs="?", default="", help="what to do (typed); leave out with --voice")
    lp.add_argument("--voice", action="append",
                    help="say it instead: a recording (runs/live/voice/<voice>/<line>.wav) fed to the recognizer in real time; give it again for each next line")
    lp.add_argument("--then", action="append", default=[], help="the next line typed once the last is done; may be given again")
    lp.add_argument("--gap", type=float, default=1.5, help="seconds between the last line done and the next said")
    lp.add_argument("--qvoice", default="ws://127.0.0.1:8895/ws", help="the QVoice streaming recognition gateway")
    lp.add_argument("--context", default="", help="hotwords for the recognizer")
    lp.add_argument("--open-mic", action="store_true", help="open mic: no key; the listener judges when the words are done")
    lp.add_argument("--mic", default="", metavar="URL",
                    help="a real microphone: listen to the agent's /mic (kalino-agent from client/mac/, or client/linux/agent.py) all "
                         "along, the user speaking whenever, one recognition session an utterance; the token is the "
                         "agent's. Words while something is under way add to it or correct it; words after are a new "
                         "request")
    lp.add_argument("--mic-clips", nargs="+", default=[], metavar="WAV",
                    help="a fake microphone: 16 kHz recordings played one after another at their own pace (--gap seconds before each), heard as a real microphone, to test the whole chain")
    lp.add_argument("--turns", choices=("local", "jev"), default="local",
                    help="the open mic's listener: local is Silero VAD (MIT) and Smart Turn v3.2 (BSD-2) on this CPU, "
                         "jev is Jev-Tiny on Flide (CC BY-NC-SA 4.0, not for commercial use)")
    lp.add_argument("--jev", default="http://127.0.0.1:18773", help="--turns jev: Jev-Tiny's System One service (Flide)")
    lp.add_argument("--jev-key-file", default=str(ROOT / "runs" / "planner" / "jev.json"), help="its API key")
    lp.add_argument("--wait-final", action="store_true", help="act once said: plan only after the final transcript (the baseline)")
    lp.add_argument("--ahead", type=int, default=0,
                    help="while the user speaks, a question in flight whose words have changed is cancelled and asked again at once on the same picture (0: it comes back first, then is asked again)")
    lp.add_argument("--hold", type=float, default=0.0,
                    help="seconds the words being spoken hold still before the model is asked from them (0: at every change); a final is asked at once")
    lp.add_argument("--check-done", type=int, default=2,
                    help="before the model's word that the task is done goes to the user, a second look at the screen "
                         "against the user's words; when it finds something against them the model goes on, at most "
                         "this many times, and after that the request ends saying what was found (0: no second look)")
    lp.add_argument("--no-warm", action="store_true", help="do not warm the cache with the whole utterance put back at the start when the words hold still")
    lp.add_argument("--resend-images", action="store_true",
                    help="send every screenshot in the conversation with each request; by default vLLM gets each once and a uuid "
                         "after, from its cache (llama.cpp and Ollama do not know uuids: recognized, they get all)")
    lp.add_argument("--regroup", choices=("end", "beat"), default="end",
                    help="put the user's words back at the start of the request as one line: end when said, beat on every beat while speaking (each change costs a little more)")
    lp.add_argument("--desktop", default="http://127.0.0.1:5000", help="the OSWorld service in the VM")
    lp.add_argument("--agent", default="", help="the resident agent (client/linux/agent.py); without it Python starts for each step")
    lp.add_argument("--agent-token-file", default="", help="the file the agent was started with --token-file")
    lp.add_argument("--computer", default="", metavar="URL",
                    help="operate a computer through its kalino-agent (client/mac/ on a Mac, client/win/ on Windows), such as "
                         "http://127.0.0.1:18765 through a tunnel; with it --desktop and --agent are not used, and it always "
                         "waits for the screen to settle")
    lp.add_argument("--computer-token-file", default=str(AGENT_TOKEN),
                    help="kalino-agent's token file (written on that computer when it first starts; copy it here)")
    lp.add_argument("--model-url", default="http://127.0.0.1:18038/v1", help="an OpenAI-compatible model endpoint")
    lp.add_argument("--model", default="", help="the model: a name on the server (the model field of --key-file if left out), chatgpt:<model>, claude-*, deepseek:<model>, gemini:<model> or openai:<model>")
    lp.add_argument("--key", default="", help="the endpoint's API key")
    lp.add_argument("--key-file", default="",
                    help="the --model-url API key: this JSON's key field, its model field the default model")
    lp.add_argument("--no-thinking", action="store_true", help="no thinking, straight to the action (as --think off)")
    lp.add_argument("--think", choices=("on", "off", "auto"), default="on",
                    help="whether the model thinks: on every step (the model's default), off never, auto once the words are done or it is stuck")
    lp.add_argument("--dialect", choices=("qwen3", "qwen4"), default="",
                    help="the conversation's form: qwen3 (Qwen-CUA's, the tools in the system prompt) or qwen4 (tools in the tools "
                         "field, actions as structured calls, screenshots in tool messages); by the model's name if left out")
    lp.add_argument("--batch", action="store_true",
                    help="the system prompt lets one reply give several calls (when later steps need not see what earlier ones bring up), run in order before the next picture")
    lp.add_argument("--terse", action="store_true", help="the system prompt asks for a few words only before a call")
    lp.add_argument("--quiet", action="store_true",
                    help="the system prompt asks for calls alone on interface steps (the overlay names the action itself); the closing line as usual")
    lp.add_argument("--bare", action="store_true",
                    help="further than --quiet: on a step without thinking the request starts the call (<tool_call> to "
                         "<parameter=action>) and the model goes on from the action's name, with no room for words; the "
                         "system prompt as --quiet; a thinking step as usual. Qwen4's encoder does not continue a "
                         "message, so there the conversation sent back keeps each reply's calls and drops the words "
                         "before them (the model writes as its earlier replies did)")
    lp.add_argument("--server-continues", action="store_true",
                    help="with --bare and qwen4: the server can continue the last message (vLLM with the continuing Qwen4 "
                         "renderer), so a step without thinking starts the call too "
                         "and the model goes on from the action's name (saving the call's 15 opening tokens)")
    lp.add_argument("--final-think", choices=("always", "changed"), default="always",
                    help="with --think auto, once the user is done: always thinks as usual; changed thinks only when the words "
                         "said differ from those it last acted on while the user spoke (something new at the end, a "
                         "correction), else it is an ordinary step")
    lp.add_argument("--think-switch", choices=("template", "budget"), default="template",
                    help="how qwen4 switches thinking per request: template renders by it (the encoder's first line names the "
                         "level, so the requests differ from the start, each switch computes it all again and nothing is "
                         "warmed); budget renders all as thinking and gives the one without a thinking budget of 0 (the "
                         "server ends it at once), all requests sharing one prefix, warming included")
    lp.add_argument("--think-cap", type=int, default=0,
                    help="qwen4: a thinking step thinks at most this many tokens, then the server ends it (thinking_token_budget); 0 for no limit")
    lp.add_argument("--recheck", action="store_true",
                    help="with --think auto: when the model would end or ask the user without having thought, ask again with thinking and go by that")
    lp.add_argument("--effort", choices=("xhigh", "medium", "low"), default="low",
                    help="how deep to think: low by default (the demo's setting); Qwen's template defaults to xhigh, Claude's API to medium")
    lp.add_argument("--api-key-file", default="",
                    help="for --model claude-*, deepseek:<model>, gemini:<model> or openai:<model>: that API's key in this JSON's "
                         "key field, and a gateway in its url field (optional); the one kept by kalino login if left "
                         "out, else its environment variable's (ANTHROPIC_API_KEY for Claude)")
    lp.add_argument("--chatgpt-store", default=str(chatgpt_plan.STORE),
                    help="for --model chatgpt:<model>: the ChatGPT sign-in kalino login kept here (readable by you alone)")
    lp.add_argument("--pick-model", action="store_true",
                    help="with --computer: no model yet; the one picked in the Mac's menu bar plans (--model is not read)")
    lp.add_argument("--spend-cap", type=cap_of, default=0.0, metavar="USD",
                    help="the most a paid API may spend in all (USD), counted in --spend-ledger, stopping there; 0 by default, so no paid call without it")
    lp.add_argument("--spend-ledger", default="",
                    help=f"where the spending is counted (shared by all runs); {DATA / 'spend'}/<api>.json by default")
    lp.add_argument("--max-calls", type=int, default=MAX_STEPS,
                    help="Claude, the ChatGPT plan, an API: steps on one thing asked before asking whether to go on")
    lp.add_argument("--after", type=float, default=0.5, help="seconds to wait for the screen after each action")
    lp.add_argument("--jpeg", action="store_true",
                    help="send screenshots as JPEG (quality 95, no chroma subsampling) in place of PNG: about 6 ms a frame in the VM in place of about 70 ms, and quicker to send and decode (needs the resident agent)")
    lp.add_argument("--picture-width", type=int, default=0, metavar="N",
                    help="shrink screenshots to N pixels wide in the VM before the model sees them (1280: 1920×1080 to 1280×720, about 895 image tokens in place of 2055); clicks are still mapped to the real screen (needs the resident agent)")
    lp.add_argument("--keep-pictures", type=int, default=20, metavar="N",
                    help="keep at most the latest N screenshots in the conversation, folding older ones into a line of text (20 by default, as Qwen's own scaffold; 1 sees only the current screen)")
    lp.add_argument("--fold", type=int, default=10, metavar="N",
                    help="past --keep-pictures, fold N screenshots at once, so the cached prefix holds between folds (10 by default; 1 when keeping 1 to 3)")
    lp.add_argument("--delta", type=float, default=0.0, metavar="F",
                    help="when only part of the screen changed, send the model just the changed parts (each with its place on the screen); past fraction F of the screen (such as 0.5), the whole screen")
    lp.add_argument("--delta-whole", type=int, default=0, metavar="W",
                    help="with --delta: the changed parts followed by the whole screen shrunk to W pixels wide, for the model to read points on")
    lp.add_argument("--settle", action="store_true", help="wait for the screen to change and come to rest (needs the resident agent) in place of a fixed --after")
    lp.add_argument("--watch", metavar="URL",
                    help="watch: after each step ask this System One service (such as OneJev from a local flide serve) whether "
                         "the steps go round, get anywhere, or are done; in the trace only, never stepping in")
    lp.add_argument("--look", action="store_true",
                    help="think while acting (with --settle): once an action takes effect, plan from the screen before it settles; if it changes again on settling, that plan is dropped and it looks again")
    lp.add_argument("--timeout", type=float, default=600.0)
    lp.add_argument("--out", help="the record's folder, runs/live/<time> by default")
    lp.add_argument("--dangerously-skip-approvals", metavar="KINDS", type=skipped, default=(),
                    help=f"do these without asking first: all, or some of {','.join(ACT_KINDS)} (comma-separated)")
    apis = [k for k, b in PROVIDERS.items() if b.group == "API"]     # and any the user defined (not read here)
    gp = sub.add_parser("login", help="pick the model and give what it needs: your ChatGPT plan (Plus or Pro, signed in "
                                      "in the browser), an API with your key, or your own server; kalino starts with it")
    gp.add_argument("which", nargs="?", default="", metavar="PROVIDER",
                    help=f"skip the first question: chatgpt, {', '.join(apis)} or one you defined (its key asked for, "
                         "or read from standard input), or server")
    gp.add_argument("--model", help="the model (the last one, or the API's default, if left out)")
    gp.add_argument("--cap", help="for a paid API: the most it may spend in all (USD; the last one if left out, 5 the "
                                  "first time)")
    gp.add_argument("--port", type=int, default=chatgpt_plan.PORT,
                    help="chatgpt: the browser comes back to http://127.0.0.1:<port> after signing in; on a remote "
                         "machine forward this port to your own")
    gp.add_argument("--no-browser", action="store_true",
                    help="chatgpt: print the sign-in address without opening a browser")
    op = sub.add_parser("logout", help="log out: the ChatGPT sign-in and the keys kept go, and kalino asks which "
                                       "model next time")
    op.add_argument("--store", default=str(chatgpt_plan.STORE), help="where the sign-in is kept")
    hp = sub.add_parser("hear", help="serve speech recognition (Qwen3-ASR-0.6B) on this CPU, for kalino live --qvoice")
    hp.add_argument("--host", default="127.0.0.1")
    hp.add_argument("--port", type=int, default=GATEWAY_PORT)
    hp.add_argument("--threads", type=int, default=4, help="CPU threads for recognition")
    so = argparse.ArgumentParser(add_help=False)          # what kalino start takes
    so.add_argument("text", nargs="?", default="", help="a first thing to do, typed (or leave it out and speak)")
    so.add_argument("--api", metavar="API",
                    help=f"use this API ({', '.join(apis)}, or one you defined) with your key: the one kept "
                         "(kalino login), else its environment variable "
                         "(ANTHROPIC_API_KEY, DEEPSEEK_API_KEY, GEMINI_API_KEY, OPENAI_API_KEY), else asked for here")
    so.add_argument("--model", default="",
                    help="the model: chatgpt:<model> (after kalino login chatgpt), claude-*, deepseek:<model>, "
                         "gemini:<model>, openai:<model>, <an API you defined>:<model>, or a model on --server; with "
                         "--api, that API's model; the one in use if left out")
    so.add_argument("--server", "--model-url", dest="model_url", default="",
                    help="your own model server (an OpenAI-compatible endpoint, such as a local vLLM's "
                         "http://127.0.0.1:8000/v1); the Qwen model it serves unless --model names one")
    so.add_argument("--key-file", default="", help="the --server's API key: this JSON's key field")
    so.add_argument("--no-mic", action="store_true", help="no microphone: only the typed request")
    so.add_argument("--think", choices=("on", "off", "auto"), default="on", help="as kalino live --think")
    so.add_argument("--effort", choices=("xhigh", "medium", "low"), default="low", help="as kalino live --effort")
    so.add_argument("--ahead", type=int, default=1, help="as kalino live --ahead")
    so.add_argument("--hold", type=float, default=0.5, help="as kalino live --hold")
    so.add_argument("--dangerously-skip-approvals", metavar="KINDS", type=skipped, default=(),
                    help=f"do these without asking first: all, or some of {','.join(ACT_KINDS)} (comma-separated)")
    so.add_argument("--check-done", type=int, default=2, help="as kalino live --check-done")
    so.add_argument("--think-cap", type=int, default=256, help="as kalino live --think-cap")
    so.add_argument("--threads", type=int, default=4, help="CPU threads for speech recognition")
    so.add_argument("--port", type=int, default=0, help="the agent's port (a free one by default)")
    so.add_argument("--timeout", type=float, default=86400.0, help="the most seconds to run")
    so.add_argument("--out", help=f"the record's folder, {DATA / 'runs'}/<time> by default")
    sub.add_parser("start", parents=[so],
                   help="everything in one command (also plain kalino): the agent on this desktop (a Mac, or Linux on "
                        "X11), speech recognition on the CPU, the microphone and a model; speak and it is done, Ctrl-C "
                        "to quit. With no model set up yet, it asks which one, as kalino login does")
    return ap


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if not argv or (argv[0].startswith("-") and argv[0] not in ("-h", "--help")):
        argv = ["start", *argv]          # plain kalino (and its options) starts
    args = build_parser().parse_args(argv)
    try:
        return _run(args)
    except SettingsError as e:               # the settings file, written by hand: said, and nothing written over it
        print(e)
        return 2


def _run(args: argparse.Namespace) -> int:
    try:
        if args.cmd == "start":
            return start(args)
        if args.cmd == "live":
            return live(args)
        if args.cmd == "login":          # in a terminal it goes on to start, as plain kalino does
            code = login(args)
            return code if code or not sys.stdin.isatty() else start(build_parser().parse_args(["start"]))
        if args.cmd == "logout":
            return logout(args)
        own.follow_parent()                  # kalino hear, started by kalino start: gone with it
        serve_gateway(args.host, args.port, args.threads)
        return 0
    except KeyboardInterrupt:                # Ctrl-C before or after the run's own handling: no traceback
        return 130
