"""Picking the model in a terminal, for kalino login and for kalino start with none set up yet: which kind (the
ChatGPT plan, an API with the user's key, a model server of the user's own, or another API that speaks OpenAI's), then
what that one needs. A key an environment variable gives is offered first, as Claude Code offers ANTHROPIC_API_KEY. What
is picked is kept in the settings the menu bar reads too (providers.py), so the next start begins with it. Esc, or an
empty answer, leaves: nothing is started then.
"""
from __future__ import annotations

import getpass
import os
import re
import select
import shutil
import sys
import time
import unicodedata
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path
from urllib.parse import urlsplit

try:                                    # a terminal that keys can be read from one at a time (not Windows')
    import termios
    import tty
except ImportError:
    termios = tty = None

from .base.lang import tr
from .base.lexicon import sign_in_failed_line
from .models import chatgpt
from .models.chat import ChatClient
from .models.server import DEFAULT_URLS, SERVER_NAMES, gpus, local_models, ranked, servings
from .models.spend import priced
from .providers import (GROUPS, OTHER, PAID, PROVIDERS, PROVIDERS_FILE, RESERVED, api_url, catalog, define,
                        defined, env_key, kept, keep, saved, signed_in, use_of)

ABOUT = {                               # what each group is, under its name in the first question
    "ChatGPT account": "Your Plus or Pro plan, signed in with the browser",
    "API": "Claude, DeepSeek, Gemini or OpenAI, with your own key",
    "Self-hosted": "vLLM, llama.cpp, Ollama or LM Studio: the model it serves",
    OTHER: "Any other that speaks OpenAI's: its address, your key and a model",
}
EXAMPLES = ("http://127.0.0.1:8000/v1", "http://192.168.1.20:8000/v1")    # this machine's server, another one's
ARROWS = {b"[A": "up", b"[B": "down", b"OA": "up", b"OB": "down"}
KEYS = {b"\r": "enter", b"\n": "enter", b"k": "up", b"j": "down", b"q": "esc"}


# ---------------------------------------------------------------------------------------------- the look

INDENT = " "                            # every line kalino starts with, one column in, as Claude Code's are
BOLD, DIM, ACCENT = "1", "2", "1;36"     # terminal styles: a question, what explains an option, the option at hand
Option = str | tuple[str, str]           # an option's name, or its name and what it is (drawn dim after it)
TURNING = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏"                  # the mark of a step under way, one a tenth of a second


def _paint(style: str, text: str) -> str:
    """Text in a terminal style; plain where NO_COLOR is set (no-color.org) or the output is no terminal."""
    if not text or os.environ.get("NO_COLOR") or not sys.stdout.isatty():
        return text
    return f"\x1b[{style}m{text}\x1b[0m"


def _cells(c: str) -> int:
    """The terminal columns a character takes: two for a Chinese one, none for a combining mark."""
    return 0 if unicodedata.combining(c) else 2 if unicodedata.east_asian_width(c) in "WF" else 1


def _cut(text: str, room: int) -> str:
    """Text cut to fit in `room` columns, … where it was cut: one row of the terminal each, so a drawing can be drawn
    over."""
    if sum(map(_cells, text)) <= room:
        return text
    out, used = "", 0
    for c in text:
        if used + _cells(c) > room - 1:
            break
        out, used = out + c, used + _cells(c)
    return out + "…"


def say(text: str = "") -> None:
    """Lines of the picking, indented as its questions are."""
    print("\n".join(INDENT + line if line else "" for line in text.split("\n")))


def under_way(label: str, finished: Callable[[], bool], began: float) -> None:
    """Waits until finished(), saying meanwhile what is under way: `label…`, a turning mark and the seconds since
    `began`, redrawn in place on a terminal; elsewhere the label once. Nothing when it is finished already."""
    if finished():
        return
    if not sys.stdout.isatty():
        print(INDENT + label + "…", flush=True)
    turn = 0
    while not finished():
        if sys.stdout.isatty():
            sys.stdout.write(f"\r\x1b[K{INDENT}{_paint(ACCENT, TURNING[turn % len(TURNING)])} {label}… "
                             + _paint(DIM, f"{time.monotonic() - began:.0f} s"))
            sys.stdout.flush()
        turn += 1
        time.sleep(0.1)
    if sys.stdout.isatty():
        sys.stdout.write("\r\x1b[K")


def done(text: str, seconds: float | None = None) -> None:
    """A step done: ✓, what it gave, and the seconds it took, dim."""
    print(INDENT + _paint(ACCENT, "✓") + " " + text + (_paint(DIM, f" · {seconds:.1f} s") if seconds is not None else ""),
          flush=True)


def _about(about: str) -> None:
    """A blank line, then what a typed answer is, dim, above its prompt."""
    print()
    if about:
        say(_paint(DIM, about))


def ask(prompt: str, about: str = "") -> str:
    """What the user types after this short prompt, with what it is above it."""
    _about(about)
    return input(INDENT + _paint(BOLD, prompt)).strip()


def ask_hidden(prompt: str, about: str = "") -> str:
    """A secret the user types after this short prompt, not shown, with what it is above it."""
    _about(about)
    return getpass.getpass(INDENT + _paint(BOLD, prompt)).strip()


def _shell_lines(command: str, room: int) -> list[str]:
    """A long shell command as lines to copy and run: broken before its options (a quoted part kept whole), each line
    but the last ending in a backslash."""
    words = re.findall(r"""(?:[^\s'"]+|'[^']*'|"[^"]*")+""", command)
    groups: list[list[str]] = []          # the program and its words, each option with its value, the words after
    for w in words:
        last = groups[-1] if groups else None
        if last and not w.startswith("-") and (not last[0].startswith("-") or len(last) == 1):
            last.append(w)
        else:
            groups.append([w])
    lines = [""]
    for g in map(" ".join, groups):
        if lines[-1] and len(lines[-1]) + 1 + len(g) > room - 2:
            lines.append(g)
        else:
            lines[-1] = f"{lines[-1]} {g}".strip()
    return [line + " \\" for line in lines[:-1]] + lines[-1:]


# ---------------------------------------------------------------------------------------------- picking from a list

@contextmanager
def _terminal_keys() -> Iterator[Callable[[], str]]:
    """The keys pressed on this terminal, read one at a time by name (up, down, enter, esc, or the character), with
    the terminal in cbreak mode meanwhile (no echo, no waiting for Enter), the cursor hidden, and as it was
    afterwards."""
    fd = sys.stdin.fileno()
    was = termios.tcgetattr(fd)

    def read() -> str:
        c = os.read(fd, 1)
        if c == b"\x1b":
            return ARROWS.get(os.read(fd, 2), "") if select.select([fd], [], [], 0.05)[0] else "esc"
        return KEYS.get(c, c.decode(errors="ignore"))

    try:
        tty.setcbreak(fd)
        sys.stdout.write("\x1b[?25l")
        yield read
    finally:
        sys.stdout.write("\x1b[?25h")
        sys.stdout.flush()
        termios.tcsetattr(fd, termios.TCSADRAIN, was)


def _rows(title: str, options: list[Option], at: int | None, hint: str) -> list[str]:
    """A question as drawn, as Claude Code draws its own: a blank row, the question, a blank row, each option
    numbered on its row (the one `at` marked ❯ and in the accent colour, what it is after a dim ·), then a blank row
    and the keys, dim. Each fits in one row."""
    room = shutil.get_terminal_size().columns - len(INDENT) - 1
    digits = len(str(len(options)))
    rows = ["", INDENT + _paint(BOLD, _cut(title, room)), ""]
    for i, o in enumerate(options):
        name, about = (o, "") if isinstance(o, str) else o
        line = _cut(f"{'❯' if i == at else ' '} {i + 1:>{digits}}. {name}" + (f" · {about}" if about else ""), room)
        head, _, rest = line.partition(" · ")
        rows.append(INDENT + (_paint(ACCENT, head) if i == at else head) + (_paint(DIM, " · " + rest) if rest else ""))
    return rows + (["", INDENT + _paint(DIM, _cut(hint, room))] if hint else [])


def _draw(rows: list[str], over: int) -> int:
    """These rows, drawn over the `over` rows drawn last; how many were drawn."""
    sys.stdout.write((f"\x1b[{over}A" if over else "") + "\r\x1b[J" + "".join(r + "\n" for r in rows))
    sys.stdout.flush()
    return len(rows)


def pick(title: str, options: list[Option], at: int = 0, keys: Callable[[], str] | None = None) -> int | None:
    """The option the user picks: ↑ ↓ (or j k) move, Enter picks, a digit picks that one, Esc (or q) leaves (None).
    Once picked, the question folds into one line with the answer. `keys` reads the next key by name, this
    terminal's when not given; a terminal that cannot be read a key at a time takes the option's number and Enter."""
    if keys is None and termios is None:
        return _typed(title, options)
    if keys is None:
        with _terminal_keys() as read:
            return pick(title, options, at, read)
    hint = tr("↑↓ to select · Enter to confirm · Esc to exit")
    drawn = _draw(_rows(title, options, at, hint), 0)
    while True:
        k = keys()
        if k in ("up", "down"):
            at = (at + (1 if k == "down" else -1)) % len(options)
            drawn = _draw(_rows(title, options, at, hint), drawn)
            continue
        chosen = (None if k == "esc" else at if k == "enter" else
                  int(k) - 1 if k.isdigit() and 1 <= int(k) <= len(options) else -1)
        if chosen == -1:
            continue
        name = "" if chosen is None else options[chosen] if isinstance(options[chosen], str) else options[chosen][0]
        gap = "" if title and _cells(title[-1]) == 2 else " "        # a wide colon has its own space after it
        _draw(["", INDENT + _paint(BOLD, title) + gap + _paint(ACCENT, name)] if name else [], drawn)
        return chosen


def _typed(title: str, options: list[Option]) -> int | None:
    for row in _rows(title, options, None, ""):
        print(row)
    got = ask(tr("Enter a number: "))
    return int(got) - 1 if got.isdigit() and 1 <= int(got) <= len(options) else None


# ---------------------------------------------------------------------------------------------- the three kinds

def ask_key(kind: str, optional: bool = False) -> str:
    """An API's key, typed by the user without it showing; empty when none is given."""
    return ask_hidden(tr("{provider} API key: ", provider=tr(catalog()[kind].title)),
                      tr("Not shown as you type; kept on this machine, readable by you alone; Enter for none")
                      if optional else tr("Not shown as you type; kept on this machine, readable by you alone"))


def key_for(kind: str, optional: bool = False) -> str | None:
    """The key an API is to use, asked on a terminal once it is picked: the one kept on this machine or the one its
    environment variable gives, when the user takes it, else one the user types (kept); typed at once when there is
    neither. None when the user leaves, or types nothing for an API that needs a key; empty for one that does
    not (`optional`)."""
    b, mine, env = catalog()[kind], kept(kind).get("key", ""), env_key(kind)
    have = [(tr("Use the key kept on this machine"), mine)] if mine else []
    have += [(tr("Use the key in {env}", env=b.env), env)] if env and env != mine else []
    if have:
        i = pick(tr("Select a {provider} API key:", provider=tr(b.title)), [name for name, _ in have] + [tr("Type another key")])
        if i is None:
            return None
        if i < len(have):
            return have[i][1]
    typed = ask_key(kind, optional)
    if not typed and not optional:
        say(tr("Nothing given; nothing changed"))
        return None
    if typed:
        keep(kind, {"key": typed})
    return typed


def api(kind: str, model: str = "", ask: bool = True, again: bool = False) -> tuple[str, dict] | None:
    """An API ready to plan: its kept settings (its key, else the one its environment variable gives) with the model
    named here over them. Its key is settled with the user (key_for) when `again` (picked in kalino login) or none
    is there, on a terminal (`ask`); off one, read from standard input when `again` (kalino login deepseek < key.txt)
    and kept. None (and why) when the API needs a key and none is given. An API with no model yet asks which, when
    `ask`."""
    b = catalog()[kind]
    cfg = {**saved(kind), **({"model": model} if model else {})}
    needs_key = not next(f for f in b.fields if f.name == "key").optional
    if ask and (again or not cfg.get("key")) and (needs_key or again):
        got = key_for(kind, not needs_key)
        if got is None:
            return None
        cfg["key"] = got
    elif again and not ask and (typed := sys.stdin.readline().strip()):
        cfg["key"] = typed
        keep(kind, {"key": typed})
    if needs_key and not cfg.get("key"):
        print(tr("{provider} has no key yet: kalino login {kind}", provider=tr(b.title), kind=kind)
              + (tr(", or set {env}", env=b.env) if b.env else ""))
        return None
    if not cfg.get("model") and ask:     # an API with no model of its own to start with (OpenAI, one defined)
        cfg["model"] = _listed_model(kind, cfg)
        if not cfg["model"]:
            return None
    return kind, cfg


def _listed_model(kind: str, cfg: dict) -> str:
    """One of the models an API serves with its key, the user's pick (of a built-in one, those Kalino has prices
    for; of one the user defined, any, or the name typed when it lists none); empty when none is picked."""
    title = tr(catalog()[kind].title)
    try:
        names = ChatClient("", cfg.get("key", ""), api_url(kind, cfg)).models()
    except Exception as e:               # a key it does not take, no network: said (and typed, for one defined)
        say(tr("{provider} did not list its models: {error}", provider=title, error=f"{type(e).__name__}: {e}"))
        if kind in PAID:
            return ""
        names = []
    if kind in PAID:
        names = [m for m in names if priced(m)]
        if not names:
            say(tr("{provider} lists no model Kalino has prices for", provider=title))
            return ""
    return model_of(names)


def model_of(names: list[str], at: int = 0) -> str:
    """The model the user picks of these (starting at `at`): from the list when it fits on the screen; else (an API
    that serves hundreds) typed, and asked again with the ones like it until it is one of them; typed when there are
    none. Empty when the user leaves."""
    typed, about = tr("Model: "), tr("Its name as the API knows it; Enter to leave")
    if not names:
        return ask(typed, about)
    if len(names) + 6 <= shutil.get_terminal_size().lines:      # the question's rows (_rows) all on the screen
        i = pick(tr("Select a model:"), names, at)
        return "" if i is None else names[i]
    say()
    say(tr("It serves {n} models, such as {some}", n=len(names), some=", ".join(names[:5])))
    while True:
        got = ask(typed, about)
        if not got or got in names:
            return got
        like = [m for m in names if got.lower() in m.lower()][:8]
        say(tr("No model is named {name}{like}", name=got,
               like=tr("; some like it: {names}", names=", ".join(like)) if like else ""))


def plan_sign_in(store: Path = chatgpt.STORE, port: int = chatgpt.PORT, open_browser: bool = True) -> bool:
    """Sign in with a ChatGPT account in the browser; whether the sign-in lets this app use the plan (why not, said)."""
    try:
        g = chatgpt.sign_in(store, port=port, open_browser=open_browser)
    except chatgpt.SignInError as e:
        say(sign_in_failed_line(e))
        return False
    say(tr("{signed}, kept in {store}", signed=tr("Signed in as {email}", email=g["email"] or g["sub"]),
             store=store if store.exists() else tr("the keychain")))
    if chatgpt.PLAN_SCOPE not in g["scopes"]:
        say(tr("This sign-in did not allow this app to use the ChatGPT plan (it takes Plus or Pro, and agreeing on "
               "the consent page)"))
        return False
    return True


def plan(kind: str = "chatgpt", model: str = "", port: int = chatgpt.PORT, open_browser: bool = True,
         ask: bool = True) -> tuple[str, dict] | None:
    """A model of the ChatGPT plan: the one named, else the user's pick (when `ask`; else the one kept, or the plan's
    first); signed in first (in the browser) when not yet."""
    if not signed_in() and not plan_sign_in(port=port, open_browser=open_browser):
        return None
    try:
        names = chatgpt.ChatGPTClient("", chatgpt.Session(chatgpt.STORE)).models()
    except chatgpt.PlanError as e:
        say(tr("The plan says no: {why}", why=e))
        return None
    if not names:
        say(tr("This ChatGPT plan has no models to use"))
        return None
    if model and model not in names:
        say(tr("The plan has no model {model}: one of {names}", model=model, names=", ".join(names)))
        return None
    now = model or saved(kind).get("model")
    if model or not ask:
        return kind, {"model": now if now in names else names[0]}
    i = pick(tr("Select a model:"), names, names.index(now) if now in names else 0)
    return None if i is None else (kind, {"model": names[i]})


def served(urls: tuple[str, ...] | None = None, key: str = "") -> tuple[str, str, str] | None:
    """The model to start with at one of these addresses (by default this machine's servers at their default
    addresses: vllm serve, llama-server, ollama serve, LM Studio's) as (url, model, kind of server): a Qwen4 before an
    older Qwen before any other (models.server.ranked); None when none answers."""
    found = local_models(key=key) if urls is None else local_models(urls, timeout=5.0, key=key)
    best = ranked([m for _, m, _ in found])
    return next(f for f in found if f[1] == best[0]) if found else None


def _server_cfg(url: str, model: str, kind: str, key: str = "") -> tuple[str, dict]:
    say(tr("Using the model server {server} at {url}, model {model}",
           server=SERVER_NAMES.get(kind) or tr("an OpenAI-compatible server"), url=url, model=model))
    return "server", {"model": model, "url": url, **({"key": key} if key else {})}


def server_key(url: str) -> str:
    """The key kept for the server at this address; none for any other address (a key goes to its own server only)."""
    mine = saved("server")
    return mine.get("key", "") if mine.get("url") and mine["url"].rstrip("/") == url.rstrip("/") else ""


def servers() -> list[tuple[str, str, str, list[str]]]:
    """The model servers that answer, as (url, kind of server, key, its models best first): the one kept from
    before, asked with its kept key, then those at this machine's default addresses (one that asks for a key is the
    user's to give)."""
    mine = saved("server")
    asks = ([(mine["url"], mine.get("key", ""), 5.0)] if mine.get("url") else []) + [(u, "", 0.5) for u in DEFAULT_URLS]
    out, seen = [], set()
    for url, key, wait in asks:
        if url.rstrip("/") in seen:
            continue
        seen.add(url.rstrip("/"))
        found = local_models((url,), timeout=wait, key=key)
        if found:
            out.append((url, found[0][2], key, ranked([m for _, m, _ in found])))
    return out


def local_server(urls: tuple[str, ...] | None = None, key: str = "") -> tuple[str, dict] | None:
    """The model served at one of these addresses (served), said and set up as the provider; None when none."""
    found = served(urls, key)
    return _server_cfg(*found, key) if found else None


def following(cfg: dict) -> dict | None:
    """A server's settings with the model it serves now: the model is the backend's to say (vllm serve and
    llama-server serve one, set when they start), so one kept that it no longer serves gives way to its best one.
    None when it does not answer (stopped, or its key refused)."""
    found = [m for _, m, _ in local_models((cfg.get("url", ""),), timeout=5.0, key=cfg.get("key", ""))]
    if not found:
        return None
    return cfg if cfg.get("model") in found else {**cfg, "model": ranked(found)[0]}


def address(typed: str) -> str:
    """A server's address as typed, made whole: http:// when it has no scheme, /v1 when it has no path (where vLLM,
    llama-server and Ollama serve the OpenAI API)."""
    url = typed.strip() if "://" in typed else "http://" + typed.strip()
    return url.rstrip("/") + "/v1" if urlsplit(url).path in ("", "/") else url


def server(kind: str = "server") -> tuple[str, dict] | None:
    """A model server of the user's own: one that answers (the one kept from before, one on this machine), or one at
    the address the user gives (asked again until one answers, or nothing is typed). Its model is the one it serves:
    asked only when it holds several (an Ollama, an LM Studio)."""
    found = servers()
    if found:
        i = pick(tr("Select a server:"),
                 [(tr("{server} at {url}", server=SERVER_NAMES.get(k) or tr("A model server"), url=u),
                   ", ".join(models)) for u, k, _, models in found] + [tr("Another address")])
        if i is None:
            return None
        got = found[i] if i < len(found) else _typed_server()
    else:
        serve_hint()
        got = _typed_server()
    if got is None:
        return None
    url, by, key, models = got
    now = saved("server").get("model")
    model = models[0] if len(models) == 1 else model_of(models, models.index(now) if now in models else 0)
    return _server_cfg(url, model, by, key) if model else None


def _typed_server() -> tuple[str, str, str, list[str]] | None:
    """A server at the address the user types, with the key it asks for if any, as servers() gives each."""
    while True:
        typed = ask(tr("Server address: "), tr("Such as {here} (this machine) or {there} (another one); Enter to "
                                               "leave", here=EXAMPLES[0], there=EXAMPLES[1]))
        if not typed:
            return None
        url = address(typed)
        key = ask_hidden(tr("Its key: "), tr("Only if it asks for one; not shown as you type, Enter for none"))
        found = local_models((url,), timeout=5.0, key=key)
        if found:
            return url, found[0][2], key, ranked([m for _, m, _ in found])
        say(tr("No model answers at {url}: is the server up, and the key right?", url=url))


def serve_hint() -> None:
    """What to start on this machine's biggest GPU for a model of its own, printed; nothing when no GPU here holds
    one."""
    found = gpus()
    gpu = max(found, key=lambda g: g.gib) if found else None
    ways = servings(gpu)
    if not ways:
        return
    say()
    say(tr("This machine's {gpu} ({gib}{shared}) can serve Qwen4-35B-A3B itself; start it, then run kalino:",
           gpu=gpu.name, gib=f"{gpu.gib:.0f}G", shared=tr(", shared with the CPU") if gpu.shared else ""))
    room = shutil.get_terminal_size().columns - len(INDENT) - 7
    for s in ways:
        lines = _shell_lines(s.command, room)
        say()
        say(tr("  {backend} ({weights}):", backend=SERVER_NAMES.get(s.backend, s.backend), weights=s.weights))
        say("\n".join(["    " + lines[0], *("      " + line for line in lines[1:])]))


def no_model() -> None:
    """Said when there is no model and no terminal to pick one in: the commands that give one."""
    print(tr("No model yet: run kalino login in a terminal to pick one, or name it: kalino login deepseek (or "
             "claude, gemini, openai) with your key, kalino login chatgpt for a ChatGPT plan, or kalino --server "
             "http://…/v1 for a model server of your own"))
    serve_hint()


# ---------------------------------------------------------------------------------------------- APIs the user adds

EXAMPLE_API = "https://api.example.com/v1"


def api_address(typed: str) -> str:
    """An API's address as typed, made whole: https:// when it has no scheme, /v1 when it has no path."""
    url = typed.strip() if "://" in typed else "https://" + typed.strip()
    return url.rstrip("/") + "/v1" if urlsplit(url).path in ("", "/") else url.rstrip("/")


def name_for(url: str, taken) -> str:
    """A name for an API at this address, none of `taken`: its host's own part (openrouter for openrouter.ai, siliconflow
    for api.siliconflow.cn), with -2, -3… when that is taken."""
    host = (urlsplit(url).hostname or "").lower()
    parts = [p for p in host.split(".") if p not in ("api", "www")]
    base = re.sub(r"[^a-z0-9_-]+", "-", parts[0] if len(parts) > 1 and not host.replace(".", "").isdigit() else "api")
    base = base.strip("-_") or "api"
    name, n = base, 1
    while name in taken:
        n += 1
        name = f"{base}-{n}"
    return name


def add_api() -> tuple[str, dict] | None:
    """Another API that speaks OpenAI's, added here: its address, its key and a model (listed by the API, or typed),
    kept in the settings file's providers section (as one written there by hand), its key in the keychain."""
    typed = ask(tr("API address: "), tr("Such as {example}; Enter to leave", example=EXAMPLE_API))
    if not typed:
        return None
    url = api_address(typed)
    key = ask_hidden(tr("API key: "), tr("Not shown as you type; kept on this machine, readable by you alone; Enter "
                                         "for none"))
    try:
        names = ChatClient("", key, url).models()
    except Exception as e:               # an API without a model list, a key it does not take: said, and typed
        say(tr("{url} did not list its models: {error}", url=url, error=f"{type(e).__name__}: {e}"))
        names = []
    model = model_of(names)
    if not model:
        return None
    name = name_for(url, {*catalog(), *RESERVED})
    define(name, {"name": urlsplit(url).hostname or name, "base_url": url})
    keep(name, {"key": key, "model": model})
    say(tr("Kept as {name} in {file}. It bills you itself, with no cap here; to have one, write its prices there",
           name=name, file=PROVIDERS_FILE))
    return name, saved(name)


def other() -> tuple[str, dict] | None:
    """An API the user defined: one picked from those defined, or another one added here."""
    names = list(defined()[0])
    i = pick(tr("Select an API:"), [_api_line(k) for k in names] + [tr("Add another…")]) if names else len(names)
    if i is None:
        return None
    return api(names[i], again=True) if i < len(names) else add_api()


# ---------------------------------------------------------------------------------------------- the whole choice

# what each group's provider needs, asked for once it is picked (an API's key settled with the user, key_for)
FOR_GROUP = {"ChatGPT account": plan, "API": lambda kind: api(kind, again=True), "Self-hosted": server, OTHER: other}


def _api_line(kind: str) -> tuple[str, str]:
    """An API as the list of them shows it: its name, then its model and whether a key is kept or its environment
    gives one."""
    b, model = catalog()[kind], saved(kind).get("model")
    has = (tr("key kept") if kept(kind).get("key") else
           tr("key from {env}", env=b.env) if env_key(kind) else tr("no key yet"))
    return tr(b.title), " · ".join(filter(None, [model, has]))


def setup() -> tuple[str, dict] | None:
    """The model the user picks in this terminal: the kind, then the provider of that kind (where there are several),
    then what it needs (an API's key: the one kept or its environment's, if the user takes it, else typed). The
    choice starts at the provider in use. None when the user leaves."""
    now, cat = use_of(), catalog()
    groups = list(GROUPS)
    g = pick(tr("Select login method:"), [(tr(x), tr(ABOUT[x])) for x in groups],
             groups.index(cat[now].group) if now in cat else 0)
    if g is None:
        return None
    if groups[g] == OTHER:
        return other()
    kinds = [k for k, b in PROVIDERS.items() if b.group == groups[g]]
    i = 0 if len(kinds) == 1 else pick(tr("Select a provider:"), [_api_line(k) for k in kinds],
                                       kinds.index(now) if now in kinds else 0)
    return None if i is None else FOR_GROUP[groups[g]](kinds[i])
