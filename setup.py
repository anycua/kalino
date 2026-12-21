"""Built from a checkout on a Mac, the package gets the Mac agent too: client/mac is compiled with Swift and the program
put in kalino/mac, so `uv tool install .` is the whole install. Elsewhere, or with kalino/mac/kalino-agent there
already, the build is setuptools' own; everything else about the package is in pyproject.toml."""
from __future__ import annotations

import platform
import shutil
import subprocess
from pathlib import Path

from setuptools import setup
from setuptools.command.build_py import build_py

ROOT = Path(__file__).resolve().parent
SOURCE = ROOT / "client" / "mac"
AGENT = ROOT / "kalino" / "mac" / "kalino-agent"


class BuildPy(build_py):
    """setuptools' build_py, with the Mac agent compiled first when it is missing on a Mac."""

    def run(self) -> None:
        if platform.system() == "Darwin" and not AGENT.exists() and (SOURCE / "Package.swift").exists():
            if not shutil.which("swift"):
                raise SystemExit("Building the Mac agent needs Swift: xcode-select --install")
            # -Xlinker -S: no debug information, so the program names no folder of the machine it was built on
            subprocess.run(["swift", "build", "-c", "release", "-Xlinker", "-S"], cwd=SOURCE, check=True)
            AGENT.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(SOURCE / ".build" / "release" / "kalino-agent", AGENT)
        super().run()


setup(cmdclass={"build_py": BuildPy})
