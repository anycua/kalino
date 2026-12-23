"""One session: what the user says or types, planned by a model from the screen and done on a desktop, until it is
over. Options is everything a session can be told, with the value each thing has when it is not; kalino live fills one
from its command line, and kalino start (start.py) makes one."""
from __future__ import annotations

import http.client
import json
import sys
import threading
import time
from collections.abc import Sequence
from contextlib import ExitStack
from dataclasses import dataclass, field, replace
from pathlib import Path

from .base.lang import tr
from .base.places import AGENT_TOKEN
from .desktop import lacks, own
from .desktop.agent import AgentDesktop
from .desktop.osworld import OSWorldDesktop
from .engine.live import LIVE_CORE, LIVE_VOICE_CORE, Live
from .engine.terminal import Conversation
from .judge.safety import ACT_KINDS, kind_name
from .menu import NoModel, Providers
from .models.chat import APIS, SWITCHED, ChatClient
from .models.chatgpt import STORE, ChatGPTClient, Session
from .models.claude import ClaudeClient
from .models.server import RESENDS, server_kind
from .models.spend import Ledger, cap_of
from .models.systemone import SystemOne
from .planner.brief import Machine
from .planner.chatgpt import ChatGPTPlanner
from .planner.claude import ClaudePlanner
from .planner.compact import MAX_STEPS
from .planner.vlm import VLMPlanner
from .prompt import say
from .providers import (api_url, capped, catalog, chat_form, keyed, ledger as provider_ledger, provider_of, runs_on,
                        saved)
from .voice import hearing
from .voice.endpoint import Endpointer, JevEndpointer
from .voice.qvoice import AgentMic, Clip, ClipMic, HearEndpointer, hear, hears_turns, judge_at, speak

ROOT = Path(__file__).resolve().parents[1]
NONE = ("", {})                          # no model yet: the menu picks one


@dataclass(frozen=True)
class Options:
    """All that a session can be told, and what it is when it is not: the one place these values are. A name that is
    none of these is an error where an Options is made, so nothing that was asked for is dropped in silence. What each
    does is told in kalino live --help (cli.py), which has a switch for all but `here`, `follow` and `conversation`."""
    # what is asked
    text: str = ""
    voice: list[str] = field(default_factory=list)
    then: list[str] = field(default_factory=list)
    gap: float = 1.5
    # how it is heard
    qvoice: str = "ws://127.0.0.1:8895/ws"
    context: str = ""
    hotwords: Sequence[str] = ()
    open_mic: bool = False
    mic: str = ""
    mic_clips: Sequence[str] = ()
    turns: str = "local"
    jev: str = "http://127.0.0.1:18773"
    jev_key_file: str = str(ROOT / "runs" / "planner" / "jev.json")
    wait_final: bool = False
    # spoken: what may come of words not yet final (CoreConfig.early): "lull" thinks when the user falls silent and acts
    # once they are done, "model" lets the model act on them, "probe" lets every step under the bar run; "prefill" plans
    # once they are final, and at each lull reads the request they would make into the model's cache (Live.prefill)
    early: str = "lull"
    ahead: int = 0                       # early model: new words cancel the plan out and ask again at once
    hold: float = 0.0                    # seconds the words being spoken hold still before they are asked from
    # the desktop
    desktop: str = "http://127.0.0.1:5000"
    agent: str = ""
    agent_token_file: str = ""
    computer: str = ""
    computer_token_file: str = str(AGENT_TOKEN)
    here: bool = False                   # that one is on this computer, at no tunnel's other end
    after: float = 0.5
    settle: bool = False
    look: bool = False
    jpeg: bool = False
    picture_width: int = 0
    # the model
    model: str = ""
    model_url: str = "http://127.0.0.1:18038/v1"
    key: str = field(default="", repr=False)
    key_file: str = ""
    api_key_file: str = ""
    chatgpt_store: str = str(STORE)
    pick_model: bool = False
    follow: bool = False                 # goes over to the model that kalino login puts in use meanwhile
    spend_cap: float = 0.0
    spend_ledger: str = ""
    max_calls: int = MAX_STEPS
    # how it thinks and is asked
    no_thinking: bool = False
    think: str = "on"
    effort: str = "low"
    think_switch: str = "template"
    think_cap: int = 0
    recheck: bool = False
    final_think: str = "always"
    dialect: str = ""
    batch: bool = False
    terse: bool = False
    quiet: bool = False
    bare: bool = False
    server_continues: bool = False
    regroup: str = "end"
    no_warm: bool = False
    resend_images: bool = False
    keep_pictures: int = 20
    fold: int = 10
    delta: float = 0.0
    delta_whole: int = 0
    # when it asks, checks and ends
    dangerously_skip_approvals: Sequence[str] = ()
    check_done: int = 0                  # no second look at an ending unless asked (--check-done N)
    watch: str = ""
    conversation: bool = False           # the terminal shows what the user needs, not every line of the trace
    timeout: float = 600.0
    out: str = ""


def planner_for(kind: str, cfg: dict, args: Options, think: str, spoken: bool, machine: Machine = Machine()):
    """A planner on provider `kind` (providers.catalog) with its settings, as the session is set: its first one, and
    each one the user picks in the menu or another terminal. An API the user defined without its prices is not counted:
    it bills them itself. `machine`: the computer to drive, which the model is told of, as it is told the model it runs
    on (providers.runs_on). Where the core plans from words still being spoken, the model is told so (alongside). Every
    planner in the chat dialect gives the screen's actions as act; DeepSeek is told whether it thinks with its own
    switch (models.chat.SWITCHED)."""
    alongside = spoken and not args.wait_final and args.early in ("probe", "model")
    about = runs_on(kind, cfg)
    if kind == "chatgpt":
        return ChatGPTPlanner(ChatGPTClient(cfg["model"], Session(Path(args.chatgpt_store))),
                              think=think, effort=args.effort, max_calls=args.max_calls, spoken=spoken, machine=machine,
                              alongside=alongside, runs_on=about, act=True)
    ledger = None
    if capped(kind):
        cap = cap_of(cfg.get("cap") or 0)
        ledger = (Ledger(Path(args.spend_ledger), cap, prices=catalog()[kind].prices) if args.spend_ledger else
                  provider_ledger(kind, cap))
    if kind == "claude":
        return ClaudePlanner(ClaudeClient(cfg["model"], ledger, key=cfg.get("key", ""), url=api_url(kind, cfg)),
                             think=think, effort=args.effort, max_calls=args.max_calls, spoken=spoken, machine=machine,
                             alongside=alongside, runs_on=about)
    if chat_form(kind, cfg["model"]):   # an API, or a model of the user's own server that is no Qwen
        # The APIs in APIS have not been tried with replies that come in pieces: theirs come whole.
        client = ChatClient(cfg["model"], cfg.get("key", ""), api_url(kind, cfg), ledger, streams=kind not in APIS,
                            switch=kind in SWITCHED)
        return ChatGPTPlanner(client, think=think, effort=args.effort, max_calls=args.max_calls, spoken=spoken,
                              machine=machine, alongside=alongside, runs_on=about, act=True)
    server = server_kind(cfg["url"], cfg.get("key", ""))    # llama-server and Ollama take every picture each time
    return VLMPlanner(cfg["url"], cfg["model"], key=cfg.get("key", ""), think=think, effort=args.effort,
                      recheck=args.recheck, think_switch=args.think_switch, think_cap=args.think_cap,
                      batch=args.batch, terse=args.terse, quiet=args.quiet, bare=args.bare,
                      server_continues=args.server_continues,
                      dialect=args.dialect or ("qwen4" if "qwen4" in cfg["model"].lower() else "qwen3"),
                      final_think=args.final_think, spoken=spoken, alongside=alongside, regroup=args.regroup,
                      warm_up=not args.no_warm, machine=machine, runs_on=about,
                      resend=args.resend_images or server in RESENDS, server=server,
                      delta=args.delta, delta_whole=args.delta_whole,
                      image_max=args.keep_pictures, fold=args.fold)


def live(args: Options) -> int:
    """One task on a real screen, or all that is said until it is stopped: the core, the model planner and a desktop, on
    the wall clock."""
    if args.pick_model and not args.computer:
        print(tr("--pick-model needs --computer: the model is picked in its menu"))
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
    machine, system, health = Machine(), own.HERE, {}
    if args.computer:
        token = Path(args.computer_token_file).read_text().strip() if Path(args.computer_token_file).exists() else ""
        desk = AgentDesktop(args.computer, out / "shots", token=token, jpeg=args.jpeg, width=args.picture_width,
                            here=args.here)
        try:
            health = desk.health()
        except PermissionError:
            print(tr("kalino-agent at {url} does not take the token in {file}: copy the one from that computer",
                     url=args.computer, file=args.computer_token_file))
            return 2
        except (OSError, http.client.HTTPException):
            print(tr("Cannot reach {url}: start kalino-agent on that computer first", url=args.computer))
            return 2
        machine = Machine(str(health.get("platform") or ""), health.get("apps") is True)
        system = own.system_of(machine.platform)
        if missing := lacks(health, voice=bool(args.mic)):
            print(tr("That computer still needs these permissions: {missing} (in {where} there)", missing=", ".join(missing),
                     where=tr(system.allow)))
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
        return planner_for(kind, cfg, args, think, spoken, machine)

    none = NoModel(system.pick)
    if args.pick_model:                  # none yet: the menu picks one, and NoModel says so meanwhile
        first, planner = NONE, none
    else:
        first = ((kind, {"model": own_model}) if kind == "chatgpt" else
                 (kind, {"model": own_model, "key": key, "cap": args.spend_cap, "url": gateway}) if paid else
                 ("server", {"url": args.model_url, "key": key, "model": model}))
        planner = make(*first)
    local = args.turns == "local" and bool(args.open_mic or args.mic or args.mic_clips)
    itself = local and hears_turns(args.qvoice)        # kalino-hear: it hears a microphone's turns, and answers for ours
    mic = None                               # a live microphone, listened to all the run
    if args.mic:                             # of the agent the desktop is: its token, and what the computer plays too
        mic = AgentMic(args.mic, token, played=itself and health.get("played") is True)    # for it to be taken out
    elif args.mic_clips:
        mic = ClipMic([Path(v) for v in args.mic_clips], gap=args.gap)
    after, asked = ExitStack(), None         # what ends with the run; the connection our own turns are judged over
    if local and not (itself and mic is not None):
        ears = args.qvoice
        if not itself:                       # QVoice: a kalino-hear beside, the recognizer not loaded
            helper = hearing.Hearing(out, turns_only=True)
            after.callback(helper.stop)
            try:
                ears = f"ws://127.0.0.1:{helper()}/ws"
            except RuntimeError as e:
                print(e)
                after.close()
                return 2
        asked = after.enter_context(judge_at(ears))
    windows: list = []                       # open microphone: each turn's windows as the listener judged them
    done = threading.Event()                 # the run is over: no more listening, and the ears may go

    def endpointer() -> Endpointer:          # a fresh one for each turn
        return HearEndpointer(asked) if local else \
            JevEndpointer(args.jev, json.loads(Path(args.jev_key_file).read_text())["key"])

    def play(clip: Clip, heard) -> dict:
        e = endpointer() if args.open_mic else None
        if e:
            windows.append(e.log)
        return speak(args.qvoice, clip, heard, args.context, e, args.hotwords)

    voice_core = (replace(LIVE_VOICE_CORE, commit="final") if args.wait_final or args.early == "prefill" else
                  replace(LIVE_VOICE_CORE, early=args.early, ahead=bool(args.ahead) and args.early == "model",
                          hold=args.hold if args.early != "lull" else 0.0))    # ahead and hold: early model's
    listen = None
    if mic is not None:
        def listen(utterance):
            pieces, channels = (runtime.microphone(mic, mic.channels), mic.channels) if args.mic else (mic, 1)
            hear(args.qvoice, pieces, None if itself else endpointer, args.context, utterance, done, args.hotwords,
                 windows, channels)
        config, said, then = replace(voice_core, session=True), None, []
    elif voices:
        spoken_reqs = [lambda heard, c=_clip(Path(v)): play(c, heard) for v in voices]
        config = LIVE_CORE if args.wait_final else voice_core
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
    typed = sys.stdin.isatty() and (bool(args.mic) or args.conversation)       # the user can type to it as it runs
    session = bool(then) or mic is not None or typed and not args.text         # one thing after another
    runtime = Live(desk, planner, out / "trace.jsonl",
                   replace(config, session=session, asks=asks, check_done=args.check_done),
                   look=args.look, enter=typed, watcher=watcher, view=Conversation() if args.conversation else None,
                   prefill=spoken and not args.wait_final and args.early == "prefill")
    menu = (Providers(desk, make, runtime.use, first, follow=none if args.follow else None)
            if args.computer or args.follow else None)       # where the user changes the model meanwhile
    if menu is not None:
        menu.start()
    try:
        result = runtime.run(args.text, timeout=args.timeout, speak=said, then=then, gap=args.gap, listen=listen)
    finally:
        done.set()
        if menu is not None:
            menu.stop()
        runtime.close()
        if isinstance(desk, AgentDesktop):
            desk.close()
        after.close()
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
               "wait_final": args.wait_final, "early": args.early, "ahead": args.ahead, "hold": args.hold,
               "model": model, "dialect": dialect, "thinking": think, "recheck": args.recheck,
               **({"server": planner.server, "resend": planner.resend} if isinstance(planner, VLMPlanner) else {}),
               "batch": args.batch, "terse": args.terse, "quiet": args.quiet, "bare": args.bare,
               "server_continues": args.server_continues,
               "final_think": args.final_think, "regroup": args.regroup, "warm": not args.no_warm,
               "look": args.look, "jpeg": args.jpeg,
               "picture_width": args.picture_width, "delta": args.delta, "delta_whole": args.delta_whole,
               "effort": args.effort, "think_switch": args.think_switch, "think_cap": args.think_cap,
               "check_done": args.check_done, **result.summary(), "speech": result.speech,
               "endpoint": (windows[0] if len(windows) == 1 else windows) if windows else None,
               "says": result.says, "calls": calls, "warmups": planner.warmups, "done_checks": runtime.done_checks,
               "resalted": planner.resalted,
               **({"spend": spent} if (spent := planner.spend()) else {}),
               **({"planners": [type(p).__name__ for p in runtime.planners]} if len(runtime.planners) > 1 else {}),
               "steps": [s.__dict__ for s in result.steps],
               "settle": desk.waits if args.settle or args.computer else None,
               "rests": desk.rests if (args.settle or args.computer) and args.look else None,
               "lookups": getattr(desk, "lookups", None)}     # ms per click reading the controls under it
    (out / "result.json").write_text(json.dumps(summary, ensure_ascii=False, indent=1), encoding="utf-8")
    say(tr("This session's record is in {folder}", folder=out))       # the summary too, in its result.json
    if planner.capped:
        return 3                         # the approved sum is spent, or the plan said no: a set of runs stops here
    return 0 if result.status in ("done", "replied") else 1


def _clip(path: Path) -> Clip:
    """A recorded clip: where its speech sits is in voices.json, two folders up."""
    info = json.loads((path.parent.parent / "voices.json").read_text(encoding="utf-8"))
    line = info[path.parent.name]["lines"][path.stem]
    return Clip(path, line["speech_start"], line["speech_end"])
