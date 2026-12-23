"""The wheel of one platform: the Python in pyproject.toml's packages, and that platform's programs (programs.py). Built
from a checkout (uv tool install .) it is this machine's, its programs compiled for this machine by Rust and, on a Mac,
Swift. A release names the platform, by a tag of pyproject.toml's tool.kalino.wheels:

    uv build --wheel --config-setting=--build-option=--plat-name=manylinux_2_28_x86_64
"""
from __future__ import annotations

import shutil
import sys
from pathlib import Path

import truststore
from setuptools import Distribution, setup
from setuptools.command.bdist_wheel import bdist_wheel
from setuptools.command.build_py import build_py

sys.path.insert(0, str(Path(__file__).resolve().parent))       # a build runs this file without its folder there
import programs  # noqa: E402


class PlatformWheel(Distribution):
    """A package with programs in it: its wheel is for one platform."""

    def has_ext_modules(self) -> bool:
        return True


class BdistWheel(bdist_wheel):
    """The wheel, its programs run by any Python 3 (setuptools would name this one)."""

    def get_tag(self) -> tuple[str, str, str]:
        return "py3", "none", super().get_tag()[2]


class BuildPy(build_py):
    """setuptools' build_py, and one platform's programs. An editable install has none put in: a checkout runs what is
    built in its own folders (kalino.desktop.own, kalino.voice.hearing)."""

    def run(self) -> None:
        super().run()
        if self.editable_mode:
            return
        package = Path(self.build_lib) / "kalino"
        for folder in ("mac", "win", "linux", "hear", "licenses"):     # an earlier build's, for another platform maybe
            shutil.rmtree(package / folder, ignore_errors=True)
        named = programs.wheels().get(self.get_finalized_command("bdist_wheel").plat_name)
        programs.put(package, named or programs.here(), release=named is not None)


truststore.inject_into_ssl()             # ONNX Runtime's library is fetched trusting what this machine trusts
setup(distclass=PlatformWheel, cmdclass={"bdist_wheel": BdistWheel, "build_py": BuildPy})
