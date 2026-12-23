"""Command line: `kalino` (start) listens and acts on this computer; `kalino login` and `kalino logout` pick the
model and forget it; `kalino live` does a task on a real screen with a real model, with every switch there is. This
parses and hands on: what a session is set to when a switch is left out is told by session.Options and start.Asked."""
from __future__ import annotations

import argparse
import sys
from dataclasses import fields, replace
from pathlib import Path

import truststore

from . import __version__, choose
from .base import lang
from .base.lang import tr
from .base.places import DATA
from .desktop import own
from .engine.terminal import console_escapes
from .judge.safety import ACT_KINDS
from .models import chatgpt
from .models.spend import cap_of
from .prompt import note, say
from .providers import (PROVIDERS, PROVIDERS_FILE, SettingsError, api_names, capped, catalog, defined, gaps,
                        keep_in_use, log_out, name as model_name, wrong)
from .session import Options, live
from .start import KEEP_DAYS, RUNS, START_SESSION, Asked, running, start
from .voice import hearing

COMMANDS = ("start", "login", "logout", "live", "hear")


def login(args: argparse.Namespace) -> int:
    """Pick the model and give what it needs, as the first kalino does: the ChatGPT plan (signed in in the browser),
    an API with your key (one you defined too), or your own server; `which` skips the first question. Kept as the one
    in use: kalino starts with it, the menu shows it, and one that is running goes over to it."""
    for said in defined()[1]:
        say(tr("Left out of {file}: {why}", file=PROVIDERS_FILE, why=said))
    which, terminal = args.which, sys.stdin.isatty()
    known = ["chatgpt", *api_names(), "server"]
    if which and which not in known:
        say(tr("No provider is named {name}: one of {names}", name=which, names=", ".join(known)))
        return 2
    refused = (wrong(which, "cap", args.cap or "") or wrong(which, "model", args.model or "")) if which else ""
    if refused:
        say(refused)
        return 2
    if not which:
        if not terminal:
            say(tr("kalino login asks in a terminal; or name the provider, such as kalino login deepseek "
                   "(its key on standard input)"))
            return 2
        chosen = choose.setup()
    elif which == "chatgpt":
        chosen = choose.plan(model=args.model, port=args.port, open_browser=not args.no_browser, ask=terminal)
    elif which == "server":
        chosen = choose.server() if terminal else None
        if not terminal:
            say(tr("kalino login server asks in a terminal; or name the server: kalino --server http://…/v1"))
    else:
        chosen = choose.api(which, args.model, ask=terminal, again=True)
    if chosen is None:
        return 2
    kind, cfg = chosen
    if args.cap and not capped(kind):
        say(tr("{provider} has no prices written down, so no cap applies: it bills you itself",
               provider=catalog()[kind].title))
    cfg = {**cfg, **({"cap": args.cap} if args.cap and capped(kind) else {})}
    if need := gaps(kind, cfg):
        say(choose.needs(kind, cfg, need))
        return 2
    keep_in_use(kind, cfg)
    cap = (tr("; it may spend up to {cap} USD (kalino login {kind} --cap changes it)", cap=cfg.get("cap") or "0",
              kind=kind) if capped(kind) else "")
    say(tr("Ready: {name}{cap}. kalino starts with it", name=model_name(kind, cfg), cap=cap))
    return 0


def logout(args: argparse.Namespace) -> int:
    """Log out (providers.log_out): the next kalino asks which model to use. What is not gone, and what stays on this
    machine, is said."""
    out = log_out(plan_store=Path(args.store))
    if out.left:
        say(tr("Not logged out all the way: a key or the ChatGPT sign-in may still be in the system's keychain."))
        note(out.left)
        note(tr("Unlock it (at the computer itself, not over SSH), then run kalino logout again."))
    else:
        say(tr("Logged out: the ChatGPT sign-in and the keys kept on this machine are gone; kalino asks which model "
               "next time"))
    for env in out.env:
        say(tr("{env} still gives a key from this environment; unset it to stop that", env=env))
    if RUNS.is_dir() and any(RUNS.iterdir()):
        say(tr("What was said, typed and seen stays in {folder}, each session for {days} days. Delete that folder to be "
               "rid of it now.", folder=RUNS, days=KEEP_DAYS))
    return 1 if out.left else 0


def skipped(value: str) -> tuple[str, ...]:
    """--dangerously-skip-approvals: all, or some of the kinds of act (judge.safety.ACT_KINDS), comma-separated."""
    named = tuple(dict.fromkeys(k.strip() for k in value.split(",") if k.strip()))
    kinds = ACT_KINDS if named == ("all",) else named
    if not kinds or any(k not in ACT_KINDS for k in kinds):
        raise argparse.ArgumentTypeError(f"all, or some of {','.join(ACT_KINDS)}: not {value!r}")
    return kinds


def _everywhere() -> argparse.ArgumentParser:
    """The options that go with any command, or with none."""
    p = argparse.ArgumentParser(add_help=False, allow_abbrev=False)
    p.add_argument("--version", action="version", version=f"kalino {__version__}")
    p.add_argument(lang.OPTION, metavar="LANG",
                   help=f"the language Kalino speaks, from now on ({', '.join(lang.LANGUAGES)}); it understands them all")
    return p


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="kalino", parents=[_everywhere()],
                                 description="Kalino: operate the computer by speaking (or typing). With no command it "
                                             "starts; anything else than a command is what to do first: kalino \"open "
                                             "the calculator\"")
    sub = ap.add_subparsers(dest="cmd", required=True)
    apis = [k for k, b in PROVIDERS.items() if b.group == "API"]     # and any the user defined (not read here)
    so = sub.add_parser("start", help="everything in one command, and what plain kalino does: this desktop, its "
                                      "microphone, speech recognition on this computer and a model; speak and it is "
                                      "done, Ctrl-C to quit. With no model set up yet, it asks which one")
    so.set_defaults(**{**vars(START_SESSION), **{k: v for k, v in vars(Asked()).items() if k != "session"}, "text": []})
    so.add_argument("text", nargs="*", help="a first thing to do, typed (or leave it out and speak)")
    so.add_argument("--api", metavar="API",
                    help=f"this time, use this API ({', '.join(apis)}, or one you defined) with your key: the one "
                         "kept (kalino login), else its environment variable "
                         "(ANTHROPIC_API_KEY, DEEPSEEK_API_KEY, GEMINI_API_KEY, OPENAI_API_KEY), else asked for here")
    so.add_argument("--model",
                    help="this time, use this model: chatgpt:<model> (after kalino login chatgpt), claude-*, deepseek:<model>, "
                         "gemini:<model>, openai:<model>, <an API you defined>:<model>, or a model on --server; with "
                         "--api, that API's model; the one in use if left out")
    so.add_argument("--server", "--model-url", dest="model_url",
                    help="this time, use your own model server (an OpenAI-compatible endpoint, such as a local vLLM's "
                         "http://127.0.0.1:8000/v1); the Qwen model it serves unless --model names one")
    so.add_argument("--key-file", help="the --server's API key: this JSON's key field")
    so.add_argument("--no-mic", action="store_true", help="no microphone: only what is typed here")
    so.add_argument("--think", choices=("on", "off", "auto"), help="as kalino live --think")
    so.add_argument("--early", choices=("lull", "prefill", "model", "probe"), help="as kalino live --early")
    so.add_argument("--ahead", type=int, help="as kalino live --ahead")
    so.add_argument("--hold", type=float, help="as kalino live --hold")
    so.add_argument("--effort", choices=("xhigh", "medium", "low"), help="as kalino live --effort")
    so.add_argument("--dangerously-skip-approvals", metavar="KINDS", type=skipped,
                    help=f"do these without asking first: all, or some of {','.join(ACT_KINDS)} (comma-separated)")
    so.add_argument("--check-done", type=int, help="as kalino live --check-done")
    so.add_argument("--think-cap", type=int, help="as kalino live --think-cap")
    so.add_argument("--threads", type=int, help="CPU threads for speech recognition")
    so.add_argument("--port", type=int, help="the agent's port (a free one by default)")
    so.add_argument("--timeout", type=float, help="the most seconds to run")
    so.add_argument("--out", help=f"the record's folder, {DATA / 'runs' / '<time>'} by default")
    gp = sub.add_parser("login", help="pick the model and give what it needs: your ChatGPT plan (Plus or Pro, signed in "
                                      "in the browser), an API with your key, or your own server; kalino starts with it")
    gp.add_argument("which", nargs="?", default="", metavar="PROVIDER",
                    help=f"skip the first question: chatgpt, {', '.join(apis)} or one you defined (its key asked for, "
                         "or read from standard input), or server")
    gp.add_argument("--model", help="the model (the last one, or the API's default, if left out)")
    gp.add_argument("--cap", help="for a paid API: the most it may spend in all (USD; the last one if left out, 5 the "
                                  "first time)")
    gp.add_argument("--port", type=int, default=chatgpt.PORT,
                    help="chatgpt: the browser comes back to http://127.0.0.1:<port> after signing in; on a remote "
                         "machine forward this port to your own")
    gp.add_argument("--no-browser", action="store_true",
                    help="chatgpt: print the sign-in address without opening a browser")
    op = sub.add_parser("logout", help="log out: the ChatGPT sign-in and the keys kept go, and kalino asks which "
                                       "model next time")
    op.add_argument("--store", default=str(chatgpt.STORE), help="where the sign-in is kept")
    lp = sub.add_parser("live", help="do one thing on a real screen with a real model: every switch there is")
    lp.set_defaults(**vars(Options()))
    lp.add_argument("text", nargs="?", help="what to do (typed); leave out with --voice")
    lp.add_argument("--voice", action="append",
                    help="say it instead: a recording (runs/live/voice/<voice>/<line>.wav) fed to the recognizer in real time; give it again for each next line")
    lp.add_argument("--then", action="append", help="the next line typed once the last is done; may be given again")
    lp.add_argument("--gap", type=float, help="seconds between the last line done and the next said")
    lp.add_argument("--qvoice", help="the QVoice streaming recognition gateway")
    lp.add_argument("--context", help="the context the recognizer is given")
    lp.add_argument("--hotwords", metavar="WORDS", type=lambda words: [w.strip() for w in words.split(",") if w.strip()],
                    help="words the user may say (comma-separated), named to kalino's own recognizer where no --context is given")
    lp.add_argument("--open-mic", action="store_true", help="open mic: no key; the listener judges when the words are done")
    lp.add_argument("--mic", metavar="URL",
                    help="a real microphone: listen to the /mic of a kalino-agent (--computer's address again) all "
                         "along, the user speaking whenever, one recognition session an utterance; the token is the "
                         "agent's. Words while something is under way add to it or correct it; words after are a new "
                         "request")
    lp.add_argument("--mic-clips", nargs="+", metavar="WAV",
                    help="a fake microphone: 16 kHz recordings played one after another at their own pace (--gap seconds before each), heard as a real microphone, to test the whole chain")
    lp.add_argument("--turns", choices=("local", "jev"),
                    help="the open mic's listener: local is Silero VAD (MIT) and Smart Turn v3.2 (BSD-2) on this CPU "
                         "(in the --qvoice gateway when it is kalino hear, else in a process of its own), "
                         "jev is Jev-Tiny on Flide (CC BY-NC-SA 4.0, not for commercial use)")
    lp.add_argument("--jev", help="--turns jev: Jev-Tiny's System One service (Flide)")
    lp.add_argument("--jev-key-file", help="its API key")
    lp.add_argument("--wait-final", action="store_true", help="act once said: plan only after the final transcript (the baseline)")
    lp.add_argument("--early", choices=("lull", "prefill", "model", "probe"),
                    help="what may come of the words being spoken, before the final: lull (the default) asks the model "
                         "as soon as the user falls silent and acts once they are done; prefill asks it once they are "
                         "done, and at each silence reads the request the words would make into the model server's "
                         "cache, nothing asked of it; model asks it from every change of "
                         "the words, tells it the user is still speaking, and runs the step it chooses; probe asks it the "
                         "same, and runs a step of a kind cheap to undo (bringing an app forward, pressing, selecting, "
                         "opening a file) at once")
    lp.add_argument("--ahead", type=int,
                    help="--early model: while the user speaks, a question in flight whose words have changed is "
                         "cancelled and asked again at once on the same picture (0: it comes back first, then is asked "
                         "again)")
    lp.add_argument("--hold", type=float,
                    help="--early model or probe: seconds the words being spoken hold still before the model is asked "
                         "from them (0: at every change); a final is asked at once")
    lp.add_argument("--no-warm", action="store_true",
                    help="do not warm the cache with the whole utterance put back at the start when the words hold still")
    lp.add_argument("--regroup", choices=("end", "beat"),
                    help="--early model or probe: put the user's words back at the start of the request as one line: end "
                         "when said, beat on every beat while speaking (each change costs a little more)")
    lp.add_argument("--check-done", type=int,
                    help="before the model's word that the task is done goes to the user, a second look at the screen "
                         "against the user's words; when it finds something against them the model goes on, at most "
                         "this many times, and after that the request ends saying what was found (0: no second look)")
    lp.add_argument("--resend-images", action="store_true",
                    help="send every screenshot in the conversation with each request; by default vLLM gets each once and a uuid "
                         "after, from its cache (llama.cpp and Ollama do not know uuids: recognized, they get all)")
    lp.add_argument("--desktop", help="the OSWorld service in the VM")
    lp.add_argument("--agent", help="the VM's resident agent (client/linux/agent.py); without it Python starts for each step")
    lp.add_argument("--agent-token-file", help="the file the agent was started with --token-file")
    lp.add_argument("--computer", metavar="URL",
                    help="operate a computer through its kalino-agent (client/mac/, client/win/, client/linux/), such as "
                         "http://127.0.0.1:18765 through a tunnel; with it --desktop and --agent are not used, and it always "
                         "waits for the screen to settle")
    lp.add_argument("--computer-token-file",
                    help="kalino-agent's token file (written on that computer when it first starts; copy it here)")
    lp.add_argument("--model-url", help="an OpenAI-compatible model endpoint")
    lp.add_argument("--model", help="the model: a name on the server (the model field of --key-file if left out), chatgpt:<model>, claude-*, deepseek:<model>, gemini:<model> or openai:<model>")
    lp.add_argument("--key", help="the endpoint's API key")
    lp.add_argument("--key-file",
                    help="the --model-url API key: this JSON's key field, its model field the default model")
    lp.add_argument("--no-thinking", action="store_true", help="no thinking, straight to the action (as --think off)")
    lp.add_argument("--think", choices=("on", "off", "auto"),
                    help="whether the model thinks: on every step (the model's default), off never, auto once the words are done or it is stuck")
    lp.add_argument("--dialect", choices=("qwen3", "qwen4"),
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
    lp.add_argument("--final-think", choices=("always", "changed"),
                    help="with --think auto, once the user is done: always thinks as usual; changed thinks only when the "
                         "words said differ from those it last acted on while the user spoke (something new at the end, a "
                         "correction), else it is an ordinary step")
    lp.add_argument("--think-switch", choices=("template", "budget"),
                    help="how qwen4 switches thinking per request: template renders by it (the encoder's first line names the "
                         "level, so the requests differ from the start, each switch computes it all again and nothing is "
                         "warmed); budget renders all as thinking and gives the one without a thinking budget of 0 (the "
                         "server ends it at once), all requests sharing one prefix, warming included")
    lp.add_argument("--think-cap", type=int,
                    help="qwen4: a thinking step thinks at most this many tokens, then the server ends it (thinking_token_budget); 0 for no limit")
    lp.add_argument("--recheck", action="store_true",
                    help="with --think auto: when the model would end or ask the user without having thought, ask again with thinking and go by that")
    lp.add_argument("--effort", choices=("xhigh", "medium", "low"),
                    help="how deep to think: low by default (the demo's setting); Qwen's template defaults to xhigh, Claude's API to medium")
    lp.add_argument("--api-key-file",
                    help="for --model claude-*, deepseek:<model>, gemini:<model> or openai:<model>: that API's key in this JSON's "
                         "key field, and a gateway in its url field (optional); the one kept by kalino login if left "
                         "out, else its environment variable's (ANTHROPIC_API_KEY for Claude)")
    lp.add_argument("--chatgpt-store",
                    help="for --model chatgpt:<model>: the ChatGPT sign-in kalino login kept here (readable by you alone)")
    lp.add_argument("--pick-model", action="store_true",
                    help="with --computer: no model yet; the one picked in its menu plans (--model is not read)")
    lp.add_argument("--spend-cap", type=cap_of, metavar="USD",
                    help="the most a paid API may spend in all (USD), counted in --spend-ledger, stopping there; 0 by default, so no paid call without it")
    lp.add_argument("--spend-ledger",
                    help=f"where the spending is counted (shared by all runs); {DATA / 'spend' / '<api>.json'} by default")
    lp.add_argument("--max-calls", type=int,
                    help="Claude, the ChatGPT plan, an API: steps on one thing asked before asking whether to go on")
    lp.add_argument("--after", type=float, help="seconds to wait for the screen after each action")
    lp.add_argument("--jpeg", action="store_true",
                    help="send screenshots as JPEG (quality 95, no chroma subsampling) in place of PNG: about 6 ms a frame in the VM in place of about 70 ms, and quicker to send and decode (needs the resident agent)")
    lp.add_argument("--picture-width", type=int, metavar="N",
                    help="shrink screenshots to N pixels wide in the VM before the model sees them (1280: 1920×1080 to 1280×720, about 895 image tokens in place of 2055); clicks are still mapped to the real screen (needs the resident agent)")
    lp.add_argument("--keep-pictures", type=int, metavar="N",
                    help="keep at most the latest N screenshots in the conversation, folding older ones into a line of text (20 by default, as Qwen's own scaffold; 1 sees only the current screen)")
    lp.add_argument("--fold", type=int, metavar="N",
                    help="past --keep-pictures, fold N screenshots at once, so the cached prefix holds between folds (10 by default; 1 when keeping 1 to 3)")
    lp.add_argument("--delta", type=float, metavar="F",
                    help="when only part of the screen changed, send the model just the changed parts (each with its place on the screen); past fraction F of the screen (such as 0.5), the whole screen")
    lp.add_argument("--delta-whole", type=int, metavar="W",
                    help="with --delta: the changed parts followed by the whole screen shrunk to W pixels wide, for the model to read points on")
    lp.add_argument("--settle", action="store_true", help="wait for the screen to change and come to rest (needs the resident agent) in place of a fixed --after")
    lp.add_argument("--watch", metavar="URL",
                    help="watch: after each step ask this System One service (such as OneJev from a local flide serve) whether "
                         "the steps go round, get anywhere, or are done; in the trace only, never stepping in")
    lp.add_argument("--look", action="store_true",
                    help="think while acting (with --settle): once an action takes effect, plan from the screen before it settles; if it changes again on settling, that plan is dropped and it looks again")
    lp.add_argument("--timeout", type=float)
    lp.add_argument("--out", help="the record's folder, runs/live/<time> by default")
    lp.add_argument("--dangerously-skip-approvals", metavar="KINDS", type=skipped,
                    help=f"do these without asking first: all, or some of {','.join(ACT_KINDS)} (comma-separated)")
    hp = sub.add_parser("hear", help="serve speech recognition (Qwen3-ASR-0.6B) on this CPU, for kalino live --qvoice")
    hp.add_argument("--host", help="127.0.0.1 if left out")
    hp.add_argument("--port", help="8895 if left out")
    hp.add_argument("--threads", help="CPU threads for recognition (4 if left out)")
    return ap


def _asked(args: argparse.Namespace) -> Asked:
    """kalino start's command line as start takes it: what is its own, and the rest over the session it makes."""
    given = {**vars(args), "text": " ".join(args.text)}
    own_names = {f.name for f in fields(Asked)} - {"session"}
    return Asked(**{k: v for k, v in given.items() if k in own_names},
                 session=replace(START_SESSION, **{k: v for k, v in given.items() if k not in own_names}))


def main(argv: list[str] | None = None) -> int:
    truststore.inject_into_ssl()             # HTTPS checked by the system, as its browser checks it: a new Windows has
    #                                          few roots on disk and fetches the rest when one is first needed
    console_escapes()                        # Windows' older console window draws colours and redraws as a terminal does
    given, argv = _everywhere().parse_known_args(sys.argv[1:] if argv is None else argv)
    try:
        if given.lang is not None:
            code = lang.code_of(given.lang)
            if code not in lang.LANGUAGES:
                say(tr("Kalino does not speak {given}: one of {names}", given=given.lang, names=", ".join(lang.LANGUAGES)))
                return 2
            over = lang.remember(code)
            say(tr("From now on Kalino speaks English (for Chinese: kalino --lang zh)"))
            if over:
                say(tr("But KALINO_LANG={over} is set in this environment and goes first the next time; unset it", over=over))
        if argv[:1] == ["help"]:
            argv = ["--help"]
        if not argv or argv[0] not in (*COMMANDS, "-h", "--help"):
            argv = ["start", *argv]          # plain kalino, its options, or the first thing to do
        args = build_parser().parse_args(argv)
        del args.lang
        return _run(args.__dict__.pop("cmd"), args)
    except SettingsError as e:               # the settings file, written by hand: said, and nothing written over it
        say(str(e))
        return 2
    except KeyboardInterrupt:                # Ctrl-C before or after the run's own handling: no traceback
        return 130


def _run(cmd: str, args: argparse.Namespace) -> int:
    if cmd == "start":
        return start(_asked(args))
    if cmd == "live":
        return live(Options(**vars(args)))
    if cmd == "login":
        code = login(args)
        if code:
            return code
        if running():
            say(tr("The Kalino already running switches to it too, from your next request on"))
            return 0
        return start(Asked(settled=True)) if sys.stdin.isatty() else 0       # in a terminal it goes on to start
    if cmd == "logout":
        return logout(args)
    own.follow_parent()                      # kalino hear, started by a process of ours: gone with it
    return hearing.serve([a for flag, value in vars(args).items() if value for a in (f"--{flag}", value)])
