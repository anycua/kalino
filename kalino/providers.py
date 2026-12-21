"""The model provider the user picks from the menu bar: the providers there are and what each needs (PROVIDERS, the one
definition the menu is drawn from), the user's settings for them (one file only the user can read, the secrets in the
system's keychain), and the thread
that reads the menu's inbox on the agent, signs in to ChatGPT through it and hands the live run a new planner.

Four kinds of provider: a sign-in (a ChatGPT plan), an API with the user's key (Claude, DeepSeek, Gemini, OpenAI), a
server of the user's own (vLLM, llama.cpp, Ollama or LM Studio, any model it serves), or another API that speaks
OpenAI's Chat Completions, which the user defines in the settings file's "providers" section as Codex's
model_providers are defined (name, base_url, env_key, and a model and prices if they like). The menu shows each with what it needs; a value
the user types goes to the agent's inbox, comes here, and is kept in PROVIDERS_FILE, a secret in the keychain under
that file's path (base/vault.py). A secret never goes back to the menu: it shows only whether one is set. There is the
one place a provider's settings live: the menu, kalino login and kalino start all read and write it, and a run
started without a model uses the one in use there.
"""
from __future__ import annotations

import json
import math
import os
import re
import threading
import time
import traceback
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from urllib.parse import urlsplit

from .base.lang import tr
from .base.lexicon import NO_MODEL_LINE, sign_in_failed_line, unpriced_line
from .base.places import CONFIG, DATA, read_private, write_private
from .base.vault import forget_secret, read_secret, write_secret
from .base.protocol import Decision, Plan
from .models import chatgpt
from .models.chat import APIS, ChatClient
from .models.server import local_models, qwen_form, ranked
from .models.spend import Ledger, Prices, cap_of, priced, priced_like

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
LISTED = ("chatgpt", "openai")      # providers whose models the menu lists to pick from
PAID = ("claude", *APIS)           # the built-in providers whose calls cost money, counted against the user's cap

# ---------------------------------------------------------------------------------------------- APIs the user defines

DEFINED = "providers"              # the settings file's section where the user defines APIs of their own
OTHER = "Other APIs"               # their group
RESERVED = {"use", DEFINED}        # names in the settings file that are no provider's


def _price(value) -> float:
    p = float(value)
    if not math.isfinite(p) or p < 0:
        raise ValueError(value)
    return p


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
            p = d["prices"]
            prices = Prices(_price(p["input"]), _price(p["output"]), 0.0, _price(p.get("cache_read", p["input"])))
        except (TypeError, KeyError, ValueError):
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
    """Where an OpenAI-style API is reached: a gateway kept for it (its url), the base_url of one the user defined,
    OpenAI's from OPENAI_BASE_URL (as OpenAI's own tools read it), else the API's own address."""
    b = catalog(store).get(kind)
    if cfg.get("url"):
        return cfg["url"]
    if b and b.url:
        return b.url
    if kind == "openai" and os.environ.get("OPENAI_BASE_URL", "").strip():
        return os.environ["OPENAI_BASE_URL"].strip()
    return APIS[kind][0]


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


def log_out(store: Path = PROVIDERS_FILE, plan_store: Path = chatgpt.STORE) -> list[str]:
    """Logged out, as codex logout is: no provider in use, the ChatGPT sign-in and every key kept gone (from the
    keychain, the file where none took them, and the settings file where an older version left one); models,
    caps and addresses stay. The next start asks which model. The environment variables that still give a key, which
    only the user can unset."""
    s, cat = settings(store), catalog(store)
    for kind, cfg in s.items():
        if kind in cat and isinstance(cfg, dict):
            for f in secrets(cat[kind]) & cfg.keys():
                cfg.pop(f)
    s.pop("use", None)
    if store.exists():
        write_private(store, s)
    forget_secret(plan_store)
    forget_secret(keys_of(store))
    return [b.env for kind, b in cat.items() if b.env and env_key(kind, store)]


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
    """What is wrong with a value for one of a provider's fields, in words; empty when nothing is. A spending cap that
    is no sum in US dollars, or a paid API's model with no prices here (its calls could not be kept under the cap)."""
    if not value:
        return ""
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


def name(kind: str, cfg: dict, store: Path = PROVIDERS_FILE) -> str:
    """The model in use as the menu's first line names it."""
    model = cfg.get("model", "")
    if kind == "server":
        host = urlsplit(cfg.get("url", "")).netloc
        return tr("{model} ({host})", model=model, host=host) if host else model
    if kind == "chatgpt":
        return f"ChatGPT {model}".strip()
    return f"{catalog(store)[kind].title} {model}".strip()


@dataclass
class NoModel:
    """The planner while no model is picked (kalino start on a Mac with none set up yet): each request is answered
    with where to pick one; the one the user picks in the menu takes over."""
    calls: list = field(default_factory=list)
    warmups: int = 0
    resalted: int = 0

    def __call__(self, req: Plan) -> Decision:
        return Decision("say", text=NO_MODEL_LINE)


class Providers:
    """The settings, the menu's inbox and the switch. `make(kind, settings)` makes a planner; `use(planner, name)`
    hands it to the run. The run's own provider (from its command line) is `first`: its settings count for this run,
    over the kept ones, and are not kept."""

    def __init__(self, desk, make: Callable[[str, dict], object], use: Callable[[object, str], None],
                 first: tuple[str, dict], store: Path = PROVIDERS_FILE, plan_store: Path = chatgpt.STORE,
                 say: Callable[[str], None] = print):
        self.desk, self.make, self.use, self.say = desk, make, use, say
        self.store, self.plan_store = store, plan_store
        self.settings: dict = all_settings(store)
        kind, cfg = first                # kind "": none picked yet (NoModel plans meanwhile)
        self.given = {kind: {k: str(v) for k, v in cfg.items() if v not in ("", None)}} if kind else {}
        self.settings["use"] = kind
        self.choices: dict[str, list[str]] = {}
        self.email = ""
        self.signin: chatgpt.SignIn | None = None
        self.note = ""
        self.tone = ""                   # the note's, one of protocol.TONES or none
        self.over = False

    # ------------------------------------------------------------------ the settings

    def catalog(self) -> dict[str, Provider]:
        return catalog(self.store)

    def config(self, kind: str) -> dict:
        """A provider's settings for this run: this run's own, over the kept ones (layered)."""
        return {**layered(kind, self.settings.get(kind, {}), self.store), **self.given.get(kind, {})}

    def value(self, kind: str, field: str) -> str:
        return self.config(kind).get(field, "")

    def missing(self, kind: str) -> list[str]:
        return gaps(kind, self.config(kind), self.plan_store, self.store)

    def status(self) -> dict:
        """The menu as it should look: the model in use, the last word on what happened, and every provider by
        group with its fields (a secret as whether it is set)."""
        use, cat = self.settings["use"], self.catalog()
        groups = []
        for g in GROUPS:
            listed = []
            for kind, b in cat.items():
                if b.group != g:
                    continue
                fields = []
                for f in b.fields:
                    d = {"name": f.name, "title": tr(f.title), "missing": f.name in self.missing(kind)}
                    if f.secret:
                        d.update(secret=True, set=bool(self.value(kind, f.name)))
                    else:
                        d["value"] = self.value(kind, f.name)
                        if f.name == "model" and self.choices.get(kind):
                            d["choices"] = self.choices[kind]
                    fields.append(d)
                gaps = self.missing(kind)
                detail = (tr("Signed in as {email}", email=self.email) if kind == "chatgpt" and self.email else
                          tr("Not signed in") if "login" in gaps else self._needs(kind, gaps) if gaps else
                          self._spent(kind) if capped(kind, self.store) else "")
                listed.append({"id": kind, "title": tr(b.title), "detail": detail, "ready": not gaps, "needs": gaps,
                               **({"login": tr(b.login)} if b.login else {}), "fields": fields})
            groups.append({"title": tr(g), "providers": listed})
        said = name(use, self.config(use), self.store) if use in cat else tr("none yet, pick one below")
        account = {"signed_in": signed_in(self.plan_store), "email": self.email, "waiting": self.signin is not None}
        return {"use": use, "name": said, "note": self.note, "tone": self.tone, "account": account,
                "models": self._models(use), "groups": groups}

    def _models(self, use: str) -> list[dict]:
        """What the menu offers to pick a model from: the models of the provider in use (its list, or the one it is
        set to), then those of each provider with a list (the ChatGPT plan once signed in), then the one each other
        provider with all it needs is set to (an API with its key), the one in use ticked."""
        out, cat = [], self.catalog()
        for kind in dict.fromkeys([use, *LISTED, *cat]):
            if kind not in cat:
                continue
            now = self.value(kind, "model")
            names = self.choices.get(kind) or ([now] if now and (kind == use or not self.missing(kind)) else [])
            out += [{"provider": kind, "title": tr(cat[kind].title), "model": m, "on": kind == use and m == now}
                    for m in names]
        return out

    def _spent(self, kind: str) -> str:
        """What a paid provider has spent so far against its cap, for the menu; empty before its first call."""
        if not ledger(kind, store=self.store).path.exists():
            return ""
        return tr("spent ${spent} of ${cap}", spent=f"{ledger(kind, store=self.store).spent():.2f}",
                  cap=f"{cap_of(self.value(kind, 'cap') or 0):.2f}")

    def _needs(self, kind: str, gaps: list[str]) -> str:
        """What a provider still needs, named for the menu."""
        titles = [tr(next(f.title for f in self.catalog()[kind].fields if f.name == m)) for m in gaps if m != "login"]
        return tr("still to fill in: {fields}", fields=tr(", ").join(titles))

    # ------------------------------------------------------------------ the inbox

    def start(self) -> None:
        threading.Thread(target=self._run, daemon=True).start()

    def stop(self) -> None:
        self.over = True

    def _post(self, note: str | None = None, tone: str = "") -> None:
        if note is not None:
            self.note, self.tone = note, tone if note else ""
            if note:
                self.say(note)
                chat = getattr(self.desk, "chat", None)
                if callable(chat):
                    chat("note", note, tone=tone)
        try:
            self.desk.providers(self.status())
        except Exception as ex:          # the menu misses one update; the next one carries all of it
            self.say(f"the menu missed an update: {type(ex).__name__}: {ex}")

    def _run(self) -> None:
        try:
            got = self.desk.inbox(-1)
        except Exception as ex:
            self.say(f"cannot read the menu: {type(ex).__name__}: {ex}")
            return
        if got is None:                  # an agent without a menu to read
            return
        seq = got[0]
        self._list_plan()
        if self.value("server", "url"):  # its models, to pick from in the menu
            self._list("server")
        self._post()
        while not self.over:
            try:
                got = self.desk.inbox(seq)
            except Exception:
                time.sleep(1.0)          # the agent went away for a moment (a restart): read on
                continue
            if got is None:
                return
            seq, events = got
            for e in events:
                try:
                    self.handle(e)
                except Exception as ex:
                    self.say(traceback.format_exc())
                    self._post(tr("Something went wrong: {error}", error=f"{type(ex).__name__}: {ex}"), "error")

    def handle(self, e: dict) -> None:
        kind = e.get("provider", "")
        what = e.get("kind")
        if what == "signin":
            self._signed(e.get("query") or {})
            return
        if kind not in self.catalog():
            return
        if what == "login":
            self._login()
        elif what in ("set", "use"):
            refused = self._set(kind, e.get("set") or {})
            if refused:
                self._post(refused, "error")
            elif what == "use" or kind == self.settings["use"] or e.get("use"):
                self._use(kind)
            else:
                self._post("")

    def _set(self, kind: str, values: dict) -> str:
        """Keep what the user typed; what was refused, in words (empty when nothing was)."""
        names = {f.name for f in self.catalog()[kind].fields}
        given = {k: str(v).strip() for k, v in values.items() if k in names}
        refused = next((w for k, v in given.items() if (w := wrong(kind, k, v))), "")
        if refused:
            return refused
        if not given:
            return ""
        for k in given:                  # what the user types now counts over what the run was started with
            self.given.get(kind, {}).pop(k, None)
        self.settings = {**keep(kind, given, store=self.store, say=self.say), "use": self.settings["use"]}
        listed = kind in LISTED or kind in defined(self.store)[0]
        if (listed and "key" in given) or (kind == "server" and given.keys() & {"url", "key"}):
            self._list(kind)        # the models it serves, now that it can be asked
        return ""

    def _use(self, kind: str, signed: str = "") -> None:
        """Hand the run a planner on `kind`; `signed`, the account just signed in as, goes in the same note."""
        gaps = self.missing(kind)
        if gaps:
            title = tr(self.catalog()[kind].title)
            self._post(tr("{provider} is not signed in", provider=title) if "login" in gaps else
                       tr("{provider}: {needs}", provider=title, needs=self._needs(kind, gaps)), "error")
            return
        planner = self.make(kind, self.config(kind))
        self.settings = keep(kind, {}, use=True, store=self.store, say=self.say)
        said = name(kind, self.config(kind), self.store)
        self.use(planner, said)
        self._post(tr("Signed in as {email}. The model is now {name}; Pick a model in the menu changes it",
                      email=signed, name=said) if signed else
                   tr("The model is now {name}, from the next request on", name=said), "ok")

    # ------------------------------------------------------------------ signing in

    def _login(self) -> None:
        self.signin = chatgpt.SignIn(self.plan_store)
        try:
            self.desk.sign_in(self.signin.url, self.signin.port, self.signin.path)
        except Exception as ex:          # the agent could not listen for the answer, or open the page
            self.signin = None
            why = str(ex)
            self._post(sign_in_failed_line(f"{why}; {chatgpt.PORT_HELD}" if "in use" in why else why), "error")
            return
        self._post(tr("Sign in to ChatGPT in the browser, allow it, then come back here"), "wait")

    def _signed(self, query: dict) -> None:
        s, self.signin = self.signin, None
        if s is None:
            return
        try:
            g = s.finish(query)
        except chatgpt.SignInError as ex:
            self._post(sign_in_failed_line(ex), "error")
            return
        if chatgpt.PLAN_SCOPE not in g.get("scopes", []):
            self._post(tr("This sign-in did not allow this app to use the ChatGPT plan (it takes Plus or Pro, and "
                          "agreeing on the consent page)"), "error")
            return
        self._list_plan()
        listed = self.choices.get("chatgpt", [])
        if not self.value("chatgpt", "model") and listed:      # the plan's first, as its catalog orders them
            self.settings = {**keep("chatgpt", {"model": listed[0]}, store=self.store, say=self.say),
                             "use": self.settings["use"]}
        if self.value("chatgpt", "model"):
            self._use("chatgpt", signed=self.email or tr("your ChatGPT account"))
        else:
            self._post(tr("Signed in as {email}, but the plan lists no model to use", email=self.email), "error")

    def _list_plan(self) -> None:
        """The signed-in plan's account and models, for the menu."""
        if not signed_in(self.plan_store):
            return
        self.email = read_secret(self.plan_store).get("email", "")
        try:
            self.choices["chatgpt"] = chatgpt.ChatGPTClient("", chatgpt.Session(self.plan_store)).models()
        except Exception as ex:
            self.say(f"the plan's models were not listed: {type(ex).__name__}: {ex}")

    def _list(self, kind: str) -> None:
        """The models an API serves with the user's key, for the menu: of a built-in one, those Kalino has prices
        for (the ones whose spending can be capped); of the user's own server, all of them, the best first."""
        if kind == "server":             # the model is the server's to say: one it serves, its best unless picked
            found = local_models((self.value(kind, "url"),), timeout=5.0, key=self.value(kind, "key"))
            self.choices[kind] = ranked([m for _, m, _ in found])
            if self.choices[kind] and self.value(kind, "model") not in self.choices[kind]:
                self.settings = {**keep(kind, {"model": self.choices[kind][0]}, store=self.store, say=self.say),
                                 "use": self.settings["use"]}
            return
        try:
            served = ChatClient("", self.value(kind, "key"), api_url(kind, self.config(kind), self.store)).models()
            self.choices[kind] = [m for m in served if priced(m)] if kind in PAID else served
        except Exception as ex:
            self.say(f"{self.catalog()[kind].title}'s models were not listed: {type(ex).__name__}: {ex}")
