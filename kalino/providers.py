"""The model providers there are and what each needs (PROVIDERS, the one definition the menu and the questions in a
terminal are drawn from), and the user's settings for them: one file only the user can read, the secrets in the
system's keychain.

Four kinds of provider: a sign-in (a ChatGPT plan), an API with the user's key (Claude, DeepSeek, Gemini, OpenAI), a
server of the user's own (vLLM, llama.cpp, Ollama or LM Studio, any model it serves), or another API that speaks
OpenAI's Chat Completions, which the user defines in the settings file's "providers" section as Codex's
model_providers are defined (name, base_url, env_key, and a model and prices if they like). What the user gives is kept
in PROVIDERS_FILE, a secret in the keychain under that file's path (base/vault.py). There is the one place a provider's
settings live: the menu (menu.py), kalino login and kalino start all read and write it, and a run started without a
model uses the one in use there.
"""
from __future__ import annotations

import json
import os
import re
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import NamedTuple
from urllib.parse import urlsplit

from .base import locks
from .base.hosts import here
from .base.lang import tr
from .base.lexicon import unpriced_line
from .base.places import CONFIG, DATA, read_private, write_private
from .base.vault import forget_secret, read_secret, write_secret
from .models import api, chatgpt, claude
from .models.chat import APIS, ChatClient
from .models.server import qwen_form
from .models.spend import Ledger, Prices, cap_of, priced, priced_like, prices_from
from .planner.brief import ModelPlanner

PROVIDERS_FILE = CONFIG / "providers.json"
DEFAULT_CAP = "5"                  # US dollars a paid API may spend until the user sets another cap


class SettingsError(ValueError):
    """The settings file cannot be read (written by hand, and wrongly): what is wrong, in words. Nothing is written
    over it meanwhile."""


def settings(store: Path = PROVIDERS_FILE) -> dict:
    """The settings file as written; {} when there is none. SettingsError when it is no JSON table."""
    try:
        s = read_private(store)
    except (ValueError, UnicodeDecodeError) as e:
        raise SettingsError(tr("{file} is not valid JSON ({error}): fix it, or move it away to start over",
                               file=store, error=e)) from None
    if not isinstance(s, dict):
        raise SettingsError(tr("{file} holds no table of settings: fix it, or move it away to start over",
                               file=store))
    return s


@dataclass(frozen=True)
class Field:
    name: str
    title: str
    secret: bool = False
    optional: bool = False


@dataclass(frozen=True)
class Provider:
    title: str
    group: str
    fields: tuple[Field, ...]
    defaults: tuple[tuple[str, str], ...] = ()
    login: str = ""                 # the menu item that signs in, for a provider reached by signing in
    env: str = ""                   # the environment variable that gives its key (its makers' name), used when none is kept
    url: str = ""                   # where an API the user defined is reached (its base_url)
    prices: Prices | None = None    # what such an API costs, when the user wrote it down: then its spending is capped


KEY, MODEL, CAP = Field("key", "API key", secret=True), Field("model", "Model"), Field("cap", "Spending cap (USD)")
GROUPS = ("ChatGPT account", "API", "Self-hosted", "Other APIs")       # the menu shows each in the user's language
PROVIDERS = {
    "claude": Provider("Claude", "API", (KEY, MODEL, CAP), (("model", "claude-haiku-5-5"), ("cap", DEFAULT_CAP)),
                       env="ANTHROPIC_API_KEY"),
    "deepseek": Provider("DeepSeek", "API", (KEY, MODEL, CAP), (("model", APIS["deepseek"][1]), ("cap", DEFAULT_CAP)),
                         env="DEEPSEEK_API_KEY"),
    "gemini": Provider("Gemini", "API", (KEY, MODEL, CAP), (("model", APIS["gemini"][1]), ("cap", DEFAULT_CAP)),
                       env="GEMINI_API_KEY"),
    "openai": Provider("OpenAI", "API", (KEY, MODEL, CAP), (("cap", DEFAULT_CAP),), env="OPENAI_API_KEY"),
    "chatgpt": Provider("ChatGPT plan", "ChatGPT account", (MODEL,), login="Sign in with ChatGPT…"),
    "server": Provider("Your own server", "Self-hosted",
                    (Field("url", "Address"), Field("key", "Key", secret=True, optional=True), MODEL)),
}
PAID = ("claude", *APIS)           # the built-in providers whose calls cost money, counted against the user's cap
OFFICIAL = {"claude": claude.URL, **{kind: url for kind, (url, _) in APIS.items()}}      # where each of those is
ELSEWHERE = {"claude": "ANTHROPIC_BASE_URL", "openai": "OPENAI_BASE_URL"}   # the variable its makers' own tools read
#                                                                             another address from
ASKED_WITHIN = 10.0                # seconds an API may take to list its models
SAID_AT_MOST = 200                 # characters of its own words on why it does not (some answer with a whole page)
KEY_REFUSED = (400, 401, 403)      # what it answers a key it does not take (Gemini: 400), asked for nothing but that

# ---------------------------------------------------------------------------------------------- APIs the user defines

DEFINED = "providers"              # the settings file's section where the user defines APIs of their own
OTHER = "Other APIs"               # their group
RESERVED = {"use", DEFINED}        # names in the settings file that are no provider's


def _defined(name: str, d) -> Provider | str:
    """One API the user defined in the settings file, as a provider; or what is wrong with it, in words."""
    if not re.fullmatch(r"[a-z0-9][a-z0-9_-]*", name) or name in PROVIDERS or name in RESERVED:
        return tr("its name takes small letters, digits, - and _, and is none of {taken}",
                  taken=", ".join([*PROVIDERS, *sorted(RESERVED)]))
    if not isinstance(d, dict):
        return tr("it takes name, base_url, env_key, model and prices")
    url = str(d.get("base_url", "")).strip().rstrip("/")
    if urlsplit(url).scheme not in ("http", "https") or not urlsplit(url).netloc:
        return tr("its base_url is an address such as {example}", example="https://api.example.com/v1")
    env = str(d.get("env_key", "")).strip()
    if env and not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", env):
        return tr("its env_key names an environment variable, such as {example}", example="EXAMPLE_API_KEY")
    prices = None
    if "prices" in d:
        try:
            prices = prices_from(d["prices"])
        except ValueError:
            return tr("its prices are US dollars per million tokens: input, output, and cache_read if it has one")
    model = str(d.get("model", "")).strip()
    return Provider(str(d.get("name") or name).strip(), OTHER,
                    (Field("key", "API key", secret=True, optional=True), MODEL, *((CAP,) if prices else ())),
                    ((("model", model),) if model else ()) + ((("cap", DEFAULT_CAP),) if prices else ()),
                    env=env, url=url, prices=prices)


def defined(store: Path = PROVIDERS_FILE) -> tuple[dict[str, Provider], list[str]]:
    """The APIs the user defined, and what is wrong with each one left out ("<name>: <why>")."""
    raw = settings(store).get(DEFINED, {})
    if not isinstance(raw, dict):
        return {}, [tr("{section}: it takes one table for each API", section=DEFINED)]
    out, wrong_ones = {}, []
    for name, d in raw.items():
        got = _defined(str(name), d)
        if isinstance(got, Provider):
            out[str(name)] = got
        else:
            wrong_ones.append(f"{name}: {got}")
    return out, wrong_ones


def catalog(store: Path = PROVIDERS_FILE) -> dict[str, Provider]:
    """Every provider: the built-in ones, then the APIs the user defined."""
    return {**PROVIDERS, **defined(store)[0]}


def define(name: str, definition: dict, store: Path = PROVIDERS_FILE) -> None:
    """Keep an API's definition in the settings file (as it would be written there by hand)."""
    s = settings(store)
    s[DEFINED] = {**(s.get(DEFINED) if isinstance(s.get(DEFINED), dict) else {}), name: definition}
    write_private(store, s)


def keyed(kind: str, store: Path = PROVIDERS_FILE) -> bool:
    """Reached over an API with the user's key, the generic planner's way: a built-in API or one the user defined."""
    return kind in APIS or kind in defined(store)[0]


def chat_form(kind: str, model: str, store: Path = PROVIDERS_FILE) -> bool:
    """Planned in OpenAI's Chat Completions form, as an API's model is (planner/chatgpt.py): an API reached with a key,
    or a model on the user's own server that is no Qwen (models.server.qwen_form)."""
    return keyed(kind, store) or (kind == "server" and not qwen_form(model))


def capped(kind: str, store: Path = PROVIDERS_FILE) -> bool:
    """Its spending is counted and kept under a cap: a built-in paid API, or one the user defined with its prices."""
    b = defined(store)[0].get(kind)
    return kind in PAID or bool(b and b.prices)


def api_names(store: Path = PROVIDERS_FILE) -> list[str]:
    """The providers reached with the user's key: the built-in APIs, then those the user defined."""
    return [k for k, b in catalog(store).items() if b.group in ("API", OTHER)]


def api_url(kind: str, cfg: dict, store: Path = PROVIDERS_FILE) -> str:
    """Where an API is reached: a gateway kept for it (its url), the base_url of one the user defined, the address its
    makers' own tools would read from the environment (ELSEWHERE), else its own."""
    b = catalog(store).get(kind)
    return (cfg.get("url") or (b.url if b else "") or os.environ.get(ELSEWHERE.get(kind, ""), "").strip()
            or OFFICIAL[kind])


def goes_to(kind: str, cfg: dict, store: Path = PROVIDERS_FILE) -> str:
    """Where all that a model is asked with goes (the words, the screenshots), as the user is told: the provider's name
    when that is its own address, else the host too, a server on this computer told from one that is not, and plain
    http to another computer for what it is."""
    if kind == "chatgpt":
        return tr("OpenAI (your ChatGPT plan)")
    url = cfg.get("url", "") if kind == "server" else api_url(kind, cfg, store)
    title, at = tr(catalog(store)[kind].title), urlsplit(url)
    if url == OFFICIAL.get(kind):
        return title
    host = (at.hostname or url) + (f":{at.port}" if at.port else "")
    local = here(at.hostname or "")
    where = (tr("{host} on this computer", host=host) if local else
             host if kind == "server" or title == at.hostname else
             tr("{host}, the address set for {provider}", host=host, provider=title) if kind in OFFICIAL else
             f"{title} ({host})")
    return where if local or at.scheme != "http" else tr("{where} (over http, not encrypted)", where=where)


class Listed(NamedTuple):
    """What an API says when it is asked for its models with a key, which costs nothing: the models; else why there are
    none, and whether that was the key."""
    models: list[str]
    why: str = ""
    refused: bool = False


def listed(kind: str, cfg: dict, store: Path = PROVIDERS_FILE) -> Listed:
    """An API asked for its models with these settings. What goes wrong is told without the key in it."""
    key, url = cfg.get("key", ""), api_url(kind, cfg, store).rstrip("/")
    try:
        if kind == "claude":                 # Anthropic's own list, asked for its own way
            got = api.get(url + "/v1/models", {"x-api-key": key, "anthropic-version": claude.VERSION}, ASKED_WITHIN)
            return Listed([str(m["id"]) for m in got.get("data") or [] if m.get("id")])
        return Listed(ChatClient("", key, url, timeout=ASKED_WITHIN).models())
    except Exception as e:                   # turned down, no network, or an answer that is no list
        said = f"{e.status} {e.message}".strip() if isinstance(e, api.APIError) else str(getattr(e, "reason", "") or e)
        why = (said.replace(key, "…") if key else said)[:SAID_AT_MOST]
        return Listed([], why or type(e).__name__, isinstance(e, api.APIError) and e.status in KEY_REFUSED)


def provider_of(model: str) -> tuple[str, str]:
    """The provider a --model names, and the model's own name: chatgpt:<model> a model of the user's ChatGPT plan,
    deepseek:<model> (gemini:, openai:, or an API the user defined) that API, claude-* Anthropic's API, anything else
    a model on a server."""
    head, _, rest = model.partition(":")
    if head == "chatgpt" or keyed(head):
        return head, rest
    return ("claude" if model.startswith("claude-") else "server"), model


def model_arg(kind: str, cfg: dict) -> str:
    """The --model that names provider `kind` with its model (provider_of the other way round)."""
    m = cfg.get("model", "")
    return f"{kind}:{m}" if kind == "chatgpt" or keyed(kind) else m


def env_key(kind: str, store: Path = PROVIDERS_FILE) -> str:
    """The key a provider's environment variable gives (the one its makers' tools read); empty when none."""
    b = catalog(store).get(kind)
    return os.environ.get(b.env, "").strip() if b and b.env else ""


def layered(kind: str, kept_here: dict, store: Path = PROVIDERS_FILE) -> dict:
    """A provider's settings: the ones kept, over the key its environment variable gives, over its defaults."""
    from_env = {"key": k} if (k := env_key(kind, store)) else {}
    return {**dict(catalog(store)[kind].defaults), **from_env, **kept_here}


def secrets(b: Provider) -> set[str]:
    """A provider's secret fields."""
    return {f.name for f in b.fields if f.secret}


def keys_of(store: Path) -> Path:
    """Where a settings file's secrets are kept (base/vault.py): in the keychain, under this path; in this file,
    beside the settings, only where no keychain takes them."""
    return store.with_name("keys.json")


def _joined(s: dict, keys: dict) -> dict:
    return {**s, **{kind: {**s.get(kind, {}), **secret} for kind, secret in keys.items()}}


def all_settings(store: Path = PROVIDERS_FILE) -> dict:
    """All the settings: each provider's, its secrets (from the keychain) with the rest (from the file), and which
    provider is in use."""
    return _joined(settings(store), read_secret(keys_of(store)))


def kept(kind: str, store: Path = PROVIDERS_FILE) -> dict:
    """A provider's settings as the user kept them, without its environment's key or its defaults."""
    return all_settings(store).get(kind, {})


def saved(kind: str, store: Path = PROVIDERS_FILE) -> dict:
    """A provider's settings as last kept, over its environment's key and its defaults (layered)."""
    return layered(kind, kept(kind, store), store)


def use_of(store: Path = PROVIDERS_FILE) -> str:
    """The provider in use (picked in the menu or with kalino login, or the last one started); empty when none."""
    return str(settings(store).get("use", ""))


def keep(kind: str, values: dict, use: bool = False, store: Path = PROVIDERS_FILE,
         say: Callable[[str], None] = print) -> dict:
    """Keep settings for a provider (empty values left out), its secrets in the keychain (with any an older version
    left in the settings file), and make it the one in use if `use`; all the settings (all_settings). Where no
    keychain takes a secret, it is kept in a file only the user can read, and that is said."""
    s, keys, cat = settings(store), read_secret(keys_of(store)), catalog(store)
    before = json.dumps(keys, sort_keys=True)
    for k, cfg in s.items():             # secrets kept in the settings file by an older version: to the keychain
        if k in cat and isinstance(cfg, dict):
            for f in secrets(cat[k]) & cfg.keys():
                keys.setdefault(k, {})[f] = cfg.pop(f)
    for k, v in values.items():
        if v not in ("", None):
            (keys.setdefault(kind, {}) if k in secrets(cat[kind]) else s.setdefault(kind, {}))[k] = str(v).strip()
    changed = json.dumps(keys, sort_keys=True) != before
    if changed or keys_of(store).exists():   # a file left from a time no keychain took them: tried again
        why = write_secret(keys_of(store), keys)
        if why and changed:
            say(tr("The keychain did not take the key ({why}); it is kept in {file}, readable by you alone",
                   why=why, file=keys_of(store)))
    if use:
        s["use"] = kind
    write_private(store, s)
    return _joined(s, keys)


class LoggedOut(NamedTuple):
    """What a log-out could not do: the environment variables that still give a key, which only the user can unset, and
    why a secret is still kept, if one is."""
    env: list[str]
    left: str


def log_out(store: Path = PROVIDERS_FILE, plan_store: Path = chatgpt.STORE) -> LoggedOut:
    """Logged out, as codex logout is: no provider in use, the ChatGPT sign-in and every key kept gone (from the
    keychain, the file where none took them, and the settings file where an older version left one); models,
    caps and addresses stay. The next start asks which model."""
    s, cat = settings(store), catalog(store)
    for kind, cfg in s.items():
        if kind in cat and isinstance(cfg, dict):
            for f in secrets(cat[kind]) & cfg.keys():
                cfg.pop(f)
    s.pop("use", None)
    if store.exists():
        write_private(store, s)
    plan_store.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    # The lock chatgpt.Session.refresh holds: a Kalino renewing its access token would write the sign-in back after it.
    with open(plan_store.with_name(plan_store.name + ".lock"), "w") as lock:
        locks.hold(lock)
        left = [forget_secret(plan_store), forget_secret(keys_of(store))]
    return LoggedOut([b.env for kind, b in cat.items() if b.env and env_key(kind, store)], next(filter(None, left), ""))


def keep_in_use(kind: str, cfg: dict, store: Path = PROVIDERS_FILE) -> dict:
    """Keep a provider just picked or started, as the one in use: the next start (and the menu) begins with it. A key
    its environment variable gives stays there, out of the keychain."""
    return keep(kind, {k: v for k, v in cfg.items() if k != "key" or v != env_key(kind, store)}, use=True, store=store)


def signed_in(plan_store: Path = chatgpt.STORE) -> bool:
    g = read_secret(plan_store)
    return bool(g.get("access_token")) and chatgpt.PLAN_SCOPE in g.get("scopes", [])


LEDGERS = DATA / "spend"           # what each paid provider has spent, all runs together: <provider>.json


def ledger(kind: str, cap: float = 0.0, store: Path = PROVIDERS_FILE) -> Ledger:
    """A paid provider's spending, kept across runs (kalino live and the menu read the same one), at the prices the
    user wrote down for an API they defined."""
    b = catalog(store).get(kind)
    return Ledger(LEDGERS / f"{kind}.json", cap, prices=b.prices if b else None)


def wrong(kind: str, field: str, value: str) -> str:
    """What is wrong with a value for one of a provider's fields, in words; empty when nothing is. A key with a space, a
    line break or a letter no key has in it, a spending cap that is no sum in US dollars, or a paid API's model with no
    prices here (its calls could not be kept under the cap)."""
    if not value:
        return ""
    if field == "key" and not re.fullmatch(r"[!-~]+", value):
        return tr("That key has a space, a line break or the like in it. Copy it again.")
    if field == "cap":
        try:
            cap_of(value)
        except ValueError:
            return tr("The spending cap is a sum in US dollars, such as 5; {given} is not one", given=value)
    if field == "model" and kind in PAID and not priced(value):
        return unpriced_line(value, priced_like(value))
    return ""


def gaps(kind: str, cfg: dict, plan_store: Path = chatgpt.STORE, store: Path = PROVIDERS_FILE) -> list[str]:
    """What a provider still needs before it can plan: its fields not filled (or filled with what they cannot take), and
    a sign-in for the ChatGPT plan."""
    out = [f.name for f in catalog(store)[kind].fields
           if (not f.optional and not cfg.get(f.name)) or wrong(kind, f.name, str(cfg.get(f.name) or ""))]
    if kind == "chatgpt" and not signed_in(plan_store):
        out.insert(0, "login")
    return out


def in_use(store: Path = PROVIDERS_FILE, plan_store: Path = chatgpt.STORE) -> tuple[str, dict] | None:
    """The provider in use (picked in the menu, or the last one started) with its settings, when it has all it needs."""
    kind = use_of(store)
    if kind not in catalog(store):
        return None
    cfg = saved(kind, store)
    return None if gaps(kind, cfg, plan_store, store) else (kind, cfg)


def runs_on(kind: str, cfg: dict, store: Path = PROVIDERS_FILE) -> str:
    """The model a planner on provider `kind` runs on, as its system prompt names it after "based on": the model, and the
    provider it comes from by its title ("deepseek-flash from DeepSeek"), or the plan it comes through ("gpt-6.3-astra
    through the ChatGPT plan"); a server's model by the name it goes by there. "" when no model is named. The settings
    file is read only for an API the user defined there."""
    model = "" if cfg.get("model") is None else str(cfg["model"])
    if not model or kind == "server":
        return model
    b = PROVIDERS.get(kind) or catalog(store).get(kind)
    if b is None or not b.title:
        return model
    return f"{model} through the {b.title}" if kind == "chatgpt" else f"{model} from {b.title}"


def name(kind: str, cfg: dict, store: Path = PROVIDERS_FILE) -> str:
    """The model in use as the menu's first line names it."""
    model = cfg.get("model", "")
    if kind == "server":
        host = urlsplit(cfg.get("url", "")).netloc
        return tr("{model} ({host})", model=model, host=host) if host else model
    if kind == "chatgpt":
        return f"ChatGPT {model}".strip()
    return f"{catalog(store)[kind].title} {model}".strip()
