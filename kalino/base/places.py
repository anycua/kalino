"""Where Kalino keeps things on this machine: settings and sign-ins (each file readable by the user alone), and the
records of each run (screenshots, trace, timings); and where an agent listens."""
from __future__ import annotations

import json
import os
from pathlib import Path

CONFIG = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config") / "kalino"
DATA = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local" / "share") / "kalino"
PRICES_FILE = CONFIG / "prices.json"     # the user's prices for models Kalino has none for (models/spend.py)
AGENT_TOKEN = CONFIG / "agent.token"     # the agent's token: this computer's, or a copy of another's
AGENT_PORT = 28765                       # kalino-agent's port unless started with --port


def write_private(path: Path, data: dict) -> None:
    """A settings or sign-in file: written whole in one step, readable by the user alone (its folder too)."""
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    tmp = path.with_name(path.name + f".{os.getpid()}.tmp")
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump(data, f, indent=1)
    os.replace(tmp, path)


def read_private(path: Path) -> dict:
    """What write_private wrote; {} when there is no such file."""
    return json.loads(path.read_text()) if path.exists() else {}
