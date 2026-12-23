"""Secrets (API keys, the ChatGPT sign-in) in the system's keychain, through keyring: the macOS Keychain, a Linux
desktop's Secret Service (GNOME Keyring, KWallet), the Windows Credential Manager. A secret file's content (a JSON
object) is kept there under the file's path, as one item of the service SERVICE, and the file itself is not written.
Where no keychain takes it (a Linux with no desktop session, a Mac's keychain locked over SSH), the file is written
instead, readable by the user alone, and the writer is told why. A file left from before (or by such a write) is read
first and goes once a keychain takes what it holds.
"""
from __future__ import annotations

import json
from pathlib import Path

import keyring
from keyring.errors import NoKeyringError

from .places import read_private, write_private

SERVICE = "kalino"


def read_secret(path: Path) -> dict:
    """What write_secret kept for this path: the file's content when there is the file, else the keychain's; {} when
    neither holds anything (or no keychain can be read)."""
    if path.exists():
        return read_private(path)
    try:
        return json.loads(keyring.get_password(SERVICE, str(path)) or "{}")
    except Exception:                    # no keychain here, or it would not answer: nothing kept in it
        return {}


def write_secret(path: Path, data: dict) -> str:
    """Keep `data` for this path in the keychain, and the file is removed; when no keychain takes it, in the file
    (readable by the user alone). Why the keychain did not take it, or empty when it did."""
    try:
        keyring.set_password(SERVICE, str(path), json.dumps(data))
    except Exception as e:
        write_private(path, data)
        return f"{type(e).__name__}: {e}"
    path.unlink(missing_ok=True)
    return ""


def forget_secret(path: Path) -> str:
    """Nothing kept for this path any more, in the keychain or the file: looked at again once it is deleted, since a
    keychain may turn the deletion down (one locked, as over SSH, answers neither). Why something is or may be kept
    still; empty when nothing is."""
    path.unlink(missing_ok=True)
    why = ""
    try:
        keyring.delete_password(SERVICE, str(path))
    except Exception as e:               # nothing was kept there, there is no keychain, or it will not: seen below
        why = f"{type(e).__name__}: {e}"
    try:
        kept = keyring.get_password(SERVICE, str(path))
    except NoKeyringError:               # no keychain here at all: nothing was ever put in one
        return ""
    except Exception as e:
        return f"{type(e).__name__}: {e}"
    return "" if kept is None else why or "the keychain still gives it"
