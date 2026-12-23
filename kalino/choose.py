"""Picking the model in a terminal, for kalino login and for kalino start with none set up yet: which kind (the
ChatGPT plan, an API with the user's key, a model server of the user's own, or another API that speaks OpenAI's), then
what that one needs. A key an environment variable gives is offered first, as Claude Code offers ANTHROPIC_API_KEY, and
the API is asked at once whether it takes a key that is given. What is picked is kept in the settings the menu reads too
(providers.py), so the next start begins with it. Esc, or an empty answer, leaves: nothing is started then.
"""
from __future__ import annotations

import json
import math
import re
import shutil
import sys
import threading
import time
from pathlib import Path
from urllib.parse import urlsplit

from .base import places
from .base.lang import tr
from .base.lexicon import sign_in_failed_line, unpriced_line
from .models import chatgpt
from .models.server import DEFAULT_URLS, SERVER_NAMES, gpus, local_models, ranked, servings
from .models.spend import priced, priced_like, user_prices
from .prompt import INDENT, ask, ask_hidden, done, note, pick, say, shell_lines, under_way
from .providers import (GROUPS, OTHER, PAID, PROVIDERS, PROVIDERS_FILE, RESERVED, Listed, catalog, define, defined,
                        env_key, keep, kept, listed, saved, signed_in, use_of, wrong)

ABOUT = {                               # what each group is, under its name in the first question
    "ChatGPT account": "Your Plus or Pro plan, signed in with the browser",
    "API": "Claude, DeepSeek, Gemini or OpenAI, with your own key",
    "Self-hosted": "vLLM, llama.cpp, Ollama or LM Studio: the model it serves",
    OTHER: "Any other that speaks OpenAI's: its address, your key and a model",
}
EXAMPLES = ("http://127.0.0.1:8000/v1", "http://192.168.1.20:8000/v1")    # this machine's server, another one's


# ---------------------------------------------------------------------------------------------- the three kinds

def ask_key(prompt: str, optional: bool = False) -> str:
    """A key typed or pasted by the user, not shown, and asked for again while it holds what no key does; empty when
    none is given."""
    kept_here = tr("Not shown as you type; kept on this machine, readable by you alone")
    while True:
        typed = ask_hidden(prompt, tr("{kept}; Enter for none", kept=kept_here) if optional else kept_here)
        if not (stray := wrong("", "key", typed)):
            return typed
        say(stray)


def _asked(kind: str, cfg: dict, about: str) -> Listed:
    """An API asked for its models, that said meanwhile."""
    got: list[Listed] = []
    asking = threading.Thread(target=lambda: got.append(listed(kind, cfg)), daemon=True)
    asking.start()
    under_way(about, lambda: not asking.is_alive(), time.monotonic())
    return got[0]


def _takes(kind: str, key: str) -> bool:
    """Whether to go on with this key, the API asked and its answer said: yes when it takes the key, and when it cannot
    be asked now (then the key is kept as it is). An API the user defined may list its models for anyone, so its answer
    says nothing of the key."""
    title = tr(catalog()[kind].title)
    got = _asked(kind, {**saved(kind), "key": key}, tr("Asking {provider} about the key", provider=title))
    if got.refused:
        say(tr("{provider} does not take this key:", provider=title))
        note(got.why)
    elif got.why:
        say(tr("{provider} could not be asked about the key, so it is kept unchecked:", provider=title))
        note(got.why)
    elif kind in PAID:
        done(tr("{provider} takes the key", provider=title))
    else:
        done(tr("{provider} answers; whether it takes the key shows at the first request", provider=title))
    return not got.refused


def key_for(kind: str, optional: bool = False) -> str | None:
    """The key an API is to use, asked on a terminal once it is picked: the one kept on this machine or the one its
    environment variable gives, when the user takes it, else one the user types; typed at once when there is neither.
    One the API does not take is said, and another asked for. None when the user leaves, or types nothing for an API
    that needs a key; empty for one that does not (`optional`)."""
    b, mine, env = catalog()[kind], kept(kind).get("key", ""), env_key(kind)
    have = [(tr("Use the key kept on this machine"), mine)] if mine else []
    have += [(tr("Use the key in {env}", env=b.env), env)] if env and env != mine else []
    if have:
        i = pick(tr("Select a {provider} API key:", provider=tr(b.title)), [name for name, _ in have] + [tr("Type another key")])
        if i is None:
            return None
        if i < len(have) and _takes(kind, have[i][1]):
            return have[i][1]
    while True:
        typed = ask_key(tr("{provider} API key: ", provider=tr(b.title)), optional)
        if not typed and not optional:
            say(tr("Nothing given; nothing changed"))
            return None
        if not typed or _takes(kind, typed):
            break
    if typed:
        keep(kind, {"key": typed})
    return typed


def api(kind: str, model: str = "", ask: bool = True, again: bool = False) -> tuple[str, dict] | None:
    """An API ready to plan: its kept settings (its key, else the one its environment variable gives) with the model
    named here over them. Its key is settled with the user (key_for) when `again` (picked in kalino login) or none
    is there, on a terminal (`ask`); off one, read from standard input when `again` (kalino login deepseek < key.txt),
    and kept when the API takes it. None (and why) when the API needs a key and none is given. An API with no model yet
    asks which, when `ask`."""
    b = catalog()[kind]
    cfg = {**saved(kind), **({"model": model} if model else {})}
    needs_key = not next(f for f in b.fields if f.name == "key").optional
    if ask and (again or not cfg.get("key")) and (needs_key or again):
        got = key_for(kind, not needs_key)
        if got is None:
            return None
        cfg["key"] = got
    elif again and not ask and (typed := sys.stdin.read().strip()):
        if stray := wrong(kind, "key", typed):
            say(stray)
            return None
        if not _takes(kind, typed):
            return None
        cfg["key"] = typed
        keep(kind, {"key": typed})
    if needs_key and not cfg.get("key"):
        say(tr("{provider} has no key yet: kalino login {kind}", provider=tr(b.title), kind=kind)
            + (tr(", or set {env}", env=b.env) if b.env else ""))
        return None
    if not cfg.get("model") and ask:     # an API with no model of its own to start with (OpenAI, one defined)
        cfg["model"] = _listed_model(kind, cfg)
        if not cfg["model"]:
            return None
    if ask and kind in PAID and cfg.get("model") and not priced(cfg["model"]) and not keep_prices(cfg["model"]):
        return None
    return kind, cfg


def _price_of(prompt: str, model: str) -> float | None:
    """What the user types after `prompt` for one of the model's prices per million tokens: a finite number of 0 or
    more (asked again until it is one); None when nothing is typed."""
    while True:
        typed = ask(prompt, tr("What {model} costs; Enter to give up", model=model))
        if not typed:
            return None
        try:
            value = float(typed.removeprefix("$"))
        except ValueError:
            value = math.nan
        if math.isfinite(value) and value >= 0:
            return value
        say(tr("{typed} is not a price: a number of 0 or more, such as 1.25", typed=typed))


def keep_prices(model: str) -> bool:
    """A paid API's model Kalino has no prices for: ask the user its input and output price per million tokens, keep
    them in the price file (the other entries there stay) and go on with the model. When the user gives up (nothing
    typed), or the file cannot be written, the refusal is said and nothing is changed."""
    for problem in user_prices()[1]:
        say(problem)
    prices = []
    for prompt in (tr("Input price, US dollars per million tokens: "),
                   tr("Output price, US dollars per million tokens: ")):
        if (got := _price_of(prompt, model)) is None:
            break
        prices.append(got)
    if len(prices) < 2:
        say(unpriced_line(model, priced_like(model)))
        return False
    path = places.PRICES_FILE
    try:
        try:
            have = json.loads(path.read_text(encoding="utf-8"))
        except FileNotFoundError:
            have = {}
        if not isinstance(have, dict):
            raise ValueError(tr("{file} should hold an object of model names with their prices", file=path))
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps({**have, model: {"input": prices[0], "output": prices[1]}}, indent=2) + "\n",
                        encoding="utf-8")
    except (OSError, ValueError) as e:      # a file that is not JSON is not overwritten
        say(tr("Cannot keep the prices in {file}: {error}", file=path, error=e))
        say(unpriced_line(model, priced_like(model)))
        return False
    say(tr("Prices of {model} kept in {file}", model=model, file=path))
    return True


def _listed_model(kind: str, cfg: dict) -> str:
    """One of the models an API serves with its key, the user's pick (of a built-in one, those Kalino has prices
    for, or another typed, whose prices are asked next; of one the user defined, any, or the name typed when it lists none); empty when none is picked."""
    title = tr(catalog()[kind].title)
    names, why, _ = _asked(kind, cfg, tr("Asking {provider} which models it has", provider=title))
    if why:                              # a key it does not take, no network: said (and typed, for one defined)
        say(tr("{provider} did not list its models: {error}", provider=title, error=why))
        if kind in PAID:
            return ""
    if kind in PAID:
        names = [m for m in names if priced(m)]
        if not names:
            say(tr("{provider} lists no model Kalino has prices for", provider=title))
            return model_of([])
        other = tr("Another model, with prices you give")
        got = model_of([*names, other])
        return model_of([]) if got == other else got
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


def _sign_in_page(said: str) -> None:
    """What chatgpt.sign_in says of the page to sign in on, for the user: the page's address is its last line, whole on
    a line of its own, to be copied where no browser opened."""
    print()
    say(tr("Sign in to ChatGPT in the browser, allow it, then come back here: this waits."))
    note(tr("No browser opened? Open this address yourself:"))
    print(said.rsplit("\n", 1)[-1], flush=True)
    print()


def plan_sign_in(store: Path = chatgpt.STORE, port: int = chatgpt.PORT, open_browser: bool = True) -> bool:
    """Sign in with a ChatGPT account in the browser; whether the sign-in lets this app use the plan (why not, said)."""
    try:
        g = chatgpt.sign_in(store, port=port, open_browser=open_browser, say=_sign_in_page)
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


def _server_cfg(url: str, model: str, key: str = "") -> tuple[str, dict]:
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
    """The model served at one of these addresses (served), set up as the provider; None when none."""
    found = served(urls, key)
    return _server_cfg(*found[:2], key) if found else None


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
    url, _, key, models = got
    now = saved("server").get("model")
    model = models[0] if len(models) == 1 else model_of(models, models.index(now) if now in models else 0)
    return _server_cfg(url, model, key) if model else None


def _typed_server() -> tuple[str, str, str, list[str]] | None:
    """A server at the address the user types, with the key it asks for if any, as servers() gives each."""
    while True:
        typed = ask(tr("Server address: "), tr("Such as {here} (this machine) or {there} (another one); Enter to "
                                               "leave", here=EXAMPLES[0], there=EXAMPLES[1]))
        if not typed:
            return None
        url = address(typed)
        key = ask_hidden(tr("Its key: "), tr("Only if it asks for one; not shown as you type, Enter for none"))
        if stray := wrong("server", "key", key):
            say(stray)
            continue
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
        lines = shell_lines(s.command, room)
        say()
        say(tr("  {backend} ({weights}):", backend=SERVER_NAMES.get(s.backend, s.backend), weights=s.weights))
        print("\n".join(INDENT + "    " + ("  " if i else "") + line for i, line in enumerate(lines)))   # as is, to copy


def needs(kind: str, cfg: dict, missing: list[str]) -> str:
    """What a provider still needs (providers.gaps), or what is wrong with it, and the command that gives it."""
    b = catalog()[kind]
    title = tr(b.title)
    if "login" in missing:
        return tr("{provider} is not signed in: kalino login chatgpt", provider=title)
    how = (tr("kalino --server http://…/v1 --model <name>") if kind == "server" else
           f"kalino login {kind}" + (" --cap 5" if "cap" in missing else "")
           + (" --model <name>" if "model" in missing else ""))
    said = [w for f in missing if (w := wrong(kind, f, str(cfg.get(f) or "")))]
    if said:
        return f"{said[0]} ({how})"
    fields = tr(", ").join(tr(f.title) for f in b.fields if f.name in missing)
    return tr("{provider} still needs: {fields}; {how}", provider=title, fields=fields, how=how)


def for_good(kind: str, cfg: dict) -> str:
    """The command that makes a model named on the command line the one kalino starts with: a server is given there anew,
    any other with its model, when that is not the one kept for it."""
    other = kind != "server" and cfg.get("model") != saved(kind).get("model")
    return f"kalino login {kind}" + (f" --model {cfg['model']}" if other else "")


def no_model() -> None:
    """Said when there is no model and no terminal to pick one in: the commands that give one."""
    say(tr("No model yet: run kalino login in a terminal to pick one, or name it: kalino login deepseek (or "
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
    key = ask_key(tr("API key: "), optional=True)
    names, why, _ = _asked("", {"url": url, "key": key}, tr("Asking {provider} which models it has", provider=url))
    if why:                              # an API without a model list, a key it does not take: said, and typed
        say(tr("{provider} did not list its models: {error}", provider=url, error=why))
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
