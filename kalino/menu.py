"""The menu on the agent's side (the Mac's menu bar, the tray on Windows), as the core sees it: the providers and their
settings (providers.py) put into it, what the user picks and types there read from its inbox, the ChatGPT sign-in done
through it, and the live run handed a new planner when another model is picked, there or by kalino login in another
terminal. A value the user types goes to the agent's inbox, comes here, and is kept as kalino login keeps it. A secret
never goes back to the menu: it shows only whether one is set.
"""
from __future__ import annotations

import threading
import time
import traceback
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

from .base.lang import tr
from .base.lexicon import sign_in_failed_line
from .base.protocol import Decision, Plan
from .base.vault import read_secret
from .desktop import offers
from .models import chatgpt
from .models.server import local_models, ranked
from .models.spend import cap_of, priced
from .planner.brief import ModelPlanner
from .providers import (GROUPS, PAID, PROVIDERS_FILE, Provider, SettingsError, all_settings, capped, catalog, defined,
                        gaps, keep, layered, ledger, listed, name, saved, signed_in, use_of, wrong)

LISTS = ("chatgpt", "openai")       # providers whose models the menu lists to pick from
FOLLOWS = 1.0                       # seconds between two looks at the settings file


@dataclass
class NoModel(ModelPlanner):
    """The planner while no model is picked: each request is answered with `how` to pick one (own.System.pick, the
    system's whose menu it is); the one the user picks takes over."""
    how: str

    def __call__(self, req: Plan) -> Decision:
        return Decision("say", text=tr("No model yet: {how}, and ask again.", how=tr(self.how)))


class Providers:
    """The settings, the menu's inbox and the switch. `make(kind, settings)` makes a planner; `use(planner, name)`
    hands it to the run. The run's own provider (from its command line) is `first`: its settings count for this run,
    over the kept ones, and are not kept. With `follow` (its NoModel) the run also goes over to what another terminal puts
    in use: kalino login's model there, or after kalino logout this one, which has none. The menu may not be there (a
    desktop without an inbox): then that is all there is to it."""

    def __init__(self, desk, make: Callable[[str, dict], object], use: Callable[[object, str], None],
                 first: tuple[str, dict], store: Path = PROVIDERS_FILE, plan_store: Path = chatgpt.STORE,
                 say: Callable[[str], None] = print, follow: NoModel | None = None):
        self.desk, self.make, self.use, self.say, self.none = desk, make, use, say, follow
        self.store, self.plan_store = store, plan_store
        self.known: tuple[str, dict] = "", {}
        self.known = self._kept()        # the provider in use, as the settings file had it last
        self.turn = threading.Lock()     # one change at a time: the menu's, or another terminal's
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
        for kind in dict.fromkeys([use, *LISTS, *cat]):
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
        if self.none:
            threading.Thread(target=self._follow, daemon=True).start()

    def stop(self) -> None:
        self.over = True

    def _post(self, note: str | None = None, tone: str = "") -> None:
        if note is not None:
            self.note, self.tone = note, tone if note else ""
            if note:
                self.say(note)
                if offers(self.desk, "chat"):
                    self.desk.chat("note", note, tone=tone)
        if not offers(self.desk, "providers"):
            return
        try:
            self.desk.providers(self.status())
        except Exception as ex:          # the menu misses one update; the next one carries all of it
            self.say(f"the menu missed an update: {type(ex).__name__}: {ex}")

    def _run(self) -> None:
        if not offers(self.desk, "inbox"):
            return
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
                with self.turn:
                    try:
                        self.handle(e)
                    except Exception as ex:
                        self.say(traceback.format_exc())
                        self._post(tr("Something went wrong: {error}", error=f"{type(ex).__name__}: {ex}"), "error")
                    self.known = self._kept()            # its own doing: nothing to go over to

    # ------------------------------------------------------------------ another terminal

    def _kept(self) -> tuple[str, dict]:
        """The provider in use by the settings file, with its settings; ("", {}) for none. As it was known, while the
        file cannot be read (written by hand, half done)."""
        try:
            kind = use_of(self.store)
            return (kind, saved(kind, self.store)) if kind in catalog(self.store) else ("", {})
        except SettingsError:
            return self.known

    def _follow(self) -> None:
        seen = None
        while not self.over:
            now = self.store.stat().st_mtime_ns if self.store.exists() else 0
            if now != seen:
                seen = now
                with self.turn:
                    self._catch_up()
            time.sleep(FOLLOWS)

    def _catch_up(self) -> None:
        """Goes over to the provider in use by the settings file, when that is another one than it was, or has other
        settings now."""
        kind, cfg = self._kept()
        if (kind, cfg) == self.known:
            return
        self.known = kind, cfg
        self.settings = {**all_settings(self.store), "use": self.settings["use"]}
        if kind:
            self.given.pop(kind, None)   # what the user has just set counts over what this run was started with
            self._use(kind)
            return
        self.settings["use"], self.given = "", {}
        self.use(self.none, "")
        self._post(tr("Logged out. To go on: {how}.", how=tr(self.none.how)), "wait")

    # ------------------------------------------------------------------ what the user does in the menu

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
        lists = kind in LISTS or kind in defined(self.store)[0]
        if (lists and "key" in given) or (kind == "server" and given.keys() & {"url", "key"}):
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
        got = listed(kind, self.config(kind), self.store)
        if got.why:
            self.say(f"{self.catalog()[kind].title}'s models were not listed: {got.why}")
            return
        self.choices[kind] = [m for m in got.models if priced(m)] if kind in PAID else got.models
