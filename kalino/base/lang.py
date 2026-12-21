"""The user's language, and what everything is called in it. The code is written in English; every word in another
language is in a languages file, under that language: the lines Kalino shows (each keyed by its English), what a
computer set to that language calls things (an app, a folder), the words people say for a concept (stop, resume), the
patterns that find words, punctuation. The core's file is languages.json beside this module; the agents read the same
file (the Mac's is given its path, the Windows one builds it in). The language is picked once per process:
KALINO_LANG, else "lang" in the settings file, else English, whatever the system is set to (as Claude Code and Codex
show English). What users say is understood in every language, whatever the one shown.
"""
from __future__ import annotations

import functools
import json
import os
import re
from pathlib import Path

from .places import CONFIG, read_private

SETTINGS = CONFIG / "settings.json"
FILE = Path(__file__).with_name("languages.json")
SOURCE = "en"                        # the language the code is written in, the key of each line and name


class Texts:
    """A languages file: each language's lines, names, words, patterns, marks and numbers. A file that adds to
    another (`under`) reads there whatever it has no entry for."""

    def __init__(self, file: Path, under: Texts | None = None):
        self.file = file
        self.under = under
        self.by_language: dict[str, dict] = json.loads(file.read_text("utf-8"))

    def _entry(self, section: str, key: str) -> dict:
        """The key's entry in each language that has one (code -> value), from the first file down that has it."""
        found = {code: by[section][key] for code, by in self.by_language.items() if key in by.get(section, {})}
        return found or (self.under._entry(section, key) if self.under else {})

    def _every(self, section: str, key: str) -> tuple[str, ...]:
        entry = self._entry(section, key)
        if not entry:
            raise KeyError(f"no {section} entry {key!r} in {self.file.name}")
        return tuple(dict.fromkeys(v for code in LANGUAGES for v in entry.get(code, ())))

    def tr(self, line: str, /, **values) -> str:
        """A line in the user's language, its {names} filled in."""
        out = self._entry("lines", line).get(current(), line)
        return out.format(**values) if values else out

    def called(self, english: str, code: str = "") -> str:
        """What `english` names is called in a language, the user's unless given: the first name the file has for
        it there (as a computer set to that language shows it), else the English."""
        return (self._entry("names", english).get(code or current()) or [english])[0]

    def translations(self, english: str) -> tuple[str, ...]:
        """What it is called in the languages other than English."""
        return tuple(dict.fromkeys(n for by in self._entry("names", english).values() for n in by))

    def names(self, english: str) -> tuple[str, ...]:
        """Everything it is called: the English, then the other languages' names."""
        return (english, *self.translations(english))

    def words(self, concept: str) -> tuple[str, ...]:
        """The words for a concept in every language."""
        return self._every("words", concept)

    def marks(self, *kinds: str) -> str:
        """The punctuation marks of these kinds in every language, as one string."""
        return "".join(dict.fromkeys(m for kind in kinds for m in self._every("marks", kind)))

    def numbers(self) -> dict[str, int]:
        """The numbers' names in every language, each with its value."""
        return {n: int(value) for by in self.by_language.values() for value, ns in by.get("numbers", {}).items()
                for n in ns}

    def pattern(self, concept: str, **fill: str) -> re.Pattern:
        """A concept's patterns in every language as one, each {name} in them filled in: a match is any language's,
        its groups each language's in turn."""
        def filled(p: str) -> str:
            for k, v in fill.items():
                p = p.replace("{" + k + "}", v)
            return p
        return re.compile("|".join(f"(?:{filled(p)})" for p in self._every("patterns", concept)))


CORE = Texts(FILE)
LANGUAGES = (SOURCE, *(code for code in CORE.by_language if code != SOURCE))
SCRIPTS = {code: re.compile(by["script"]) for code, by in CORE.by_language.items() if "script" in by}
LOCALES = tuple(by["locale"] for by in CORE.by_language.values() if "locale" in by)   # a menu's Name[zh_CN]
tr, called, translations, names = CORE.tr, CORE.called, CORE.translations, CORE.names
words, marks, pattern = CORE.words, CORE.marks, CORE.pattern


def code_of(setting: str) -> str:
    """The language a setting names: "zh" of "zh_CN.UTF-8", "zh-Hant" or "zh"."""
    return re.split(r"[_.\-@]", setting.lower(), maxsplit=1)[0]


@functools.cache
def current() -> str:
    for v in (os.environ.get("KALINO_LANG", ""), str(read_private(SETTINGS).get("lang", ""))):
        if code_of(v) in LANGUAGES:
            return code_of(v)
    return SOURCE


def use(code: str) -> None:
    """Show lines in this language from now on (a run whose cases were recorded in it)."""
    os.environ["KALINO_LANG"] = code
    current.cache_clear()


def agent_env() -> dict[str, str]:
    """What an agent is started with to speak as the core does: the user's language and the file."""
    return {"KALINO_LANG": current(), "KALINO_TEXTS": str(FILE)}


def in_language(text: str) -> bool:
    """The text is written in the user's language (a model's own line that can be shown as it is): in its script, or,
    for a language written in Latin letters, in no other language's script."""
    own = SCRIPTS.get(current())
    return bool(own.search(text)) if own else not any(s.search(text) for s in SCRIPTS.values())
