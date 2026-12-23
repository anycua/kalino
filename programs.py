"""The programs a wheel carries beside the Python, compiled from this checkout: the desktop's agent, and kalino-hear with
the ONNX Runtime library it loads. The platforms wheels are made for are listed once, in pyproject.toml
(tool.kalino.wheels), each by its wheel's tag. The library is Microsoft's own, as ONNX Runtime's wheel on PyPI has it.
The licences of what is linked into the programs go along. Standard library only: a build has nothing else."""
from __future__ import annotations

import hashlib
import io
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tomllib
import urllib.request
import zipfile
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parent
EARS = "crates/voice"                    # kalino-hear's crate; an agent's is client/ and its system
TAG = re.compile(r"(macosx|win|manylinux)_(?:(\d+)_(\d+)_)?(\w+)")
SYSTEMS = {"macosx": "mac", "win": "win", "manylinux": "linux"}     # a tag's: the folder in client/ and in the package
LIBRARIES = ("onnxruntime.dll", "libonnxruntime.so", "libonnxruntime.dylib")
LICENCE_FILE = re.compile(r"(?i)(?:un)?licen[cs]e|copying|copyright|notice")
# Licences under which a crate's code may go out inside any program, with the licence's text beside it
FREE = {"0BSD", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "BSL-1.0", "CC0-1.0", "CDLA-Permissive-2.0", "IJG", "ISC",
        "MIT", "MIT-0", "Unicode-3.0", "Unlicense", "Zlib"}


class Platform(NamedTuple):
    """What a wheel is made for, as its tag says it, and what pyproject.toml lists for it."""
    system: str                          # mac, win or linux
    machine: str                         # arm64, amd64, aarch64 or x86_64
    since: tuple[int, int] = (0, 0)      # the oldest macOS or glibc it runs on; a Windows tag names none
    rust: str = ""                       # Rust's name for the platform
    onnxruntime: str = ""                # ONNX Runtime's wheel on PyPI
    library: str = ""                    # the SHA-256 of the library in it


def named(tag: str, **listed: str) -> Platform:
    """The platform a wheel's tag names."""
    system, major, minor, machine = TAG.fullmatch(tag).groups(default="0")
    return Platform(SYSTEMS[system], machine, (int(major), int(minor)), **listed)


def wheels() -> dict[str, Platform]:
    """The platforms wheels are made for, by tag."""
    project = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    return {tag: named(tag, **listed) for tag, listed in project["tool"]["kalino"]["wheels"].items()}


def here() -> Platform:
    """This machine's platform: one wheels are made for, or another."""
    system = {"darwin": "mac", "win32": "win"}.get(sys.platform, "linux")
    machine = platform.machine().lower()                     # Windows says AMD64
    return next((p for p in wheels().values() if (p.system, p.machine) == (system, machine)), Platform(system, machine))


def _swift() -> Path:
    """The Mac agent, compiled by Swift."""
    if not shutil.which("swift"):
        raise SystemExit("Building the Mac agent needs Swift: xcode-select --install")
    source = ROOT / "client" / "mac"
    # -Xlinker -S: no debug information, so the program names no folder of the machine it was built on
    subprocess.run(["swift", "build", "-c", "release", "-Xlinker", "-S"], cwd=source, check=True)
    return source / ".build" / "release" / "kalino-agent"


def _cargo(crate: str, p: Platform, release: bool) -> Path:
    """A crate's program, compiled by cargo: for this machine as it is; for a release, for all its wheel's tag
    promises. There cargo-zigbuild links Linux's and Windows' with Zig, which has every glibc's symbols."""
    cmd, env = ["cargo", "build"], dict(os.environ)
    since = "{}.{}".format(*p.since)
    if release and p.system == "mac":
        cmd += ["--target", p.rust]
        env["MACOSX_DEPLOYMENT_TARGET"] = since
    elif release:
        cmd = ["cargo", "zigbuild", "--target", f"{p.rust}.{since}" if p.system == "linux" else p.rust]
    # a panic names its source file, this checkout's or one that cargo and rustup keep in the home folder: not by where
    # they are on this machine, which has its user's name in it
    env["CARGO_ENCODED_RUSTFLAGS"] = f"--remap-path-prefix={Path.home()}=~\x1f--remap-path-prefix={ROOT}=kalino"
    built = subprocess.run([*cmd, "--release", "--locked", "--message-format", "json-render-diagnostics"],
                           cwd=ROOT / crate, env=env, stdout=subprocess.PIPE, text=True, encoding="utf-8")
    if built.returncode:
        raise SystemExit(f"{crate} did not compile (see above); an old Rust is brought up to date by: rustup update")
    return next(Path(exe) for line in built.stdout.splitlines() if (exe := json.loads(line).get("executable")))


def _get(url: str) -> bytes:
    with urllib.request.urlopen(url, timeout=60) as r:
        return r.read()


def _from_pypi(project: str, wheel_name: str) -> bytes:
    """A wheel of a project on PyPI, checked against the SHA-256 PyPI gives for it."""
    version = wheel_name.split("-")[1]
    listed = json.loads(_get(f"https://pypi.org/pypi/{project}/{version}/json"))["urls"]
    file = next((f for f in listed if f["filename"] == wheel_name), None)
    if file is None:
        raise SystemExit(f"PyPI has no {wheel_name}")
    wheel = _get(file["url"])
    if hashlib.sha256(wheel).hexdigest() != file["digests"]["sha256"]:
        raise SystemExit(f"{wheel_name} did not come as PyPI has it (its SHA-256 is another)")
    return wheel


def _onnxruntime(p: Platform) -> dict[str, bytes]:
    """ONNX Runtime's library for the platform, under the name kalino-hear loads it by, and its licence files, by their
    places in the package: out of its wheel on PyPI, checked against the SHA-256 PyPI gives for the wheel and the one
    pyproject.toml has for the library."""
    version = p.onnxruntime.split("-")[1]
    wheel = _from_pypi("onnxruntime", p.onnxruntime)
    out = {}
    with zipfile.ZipFile(io.BytesIO(wheel)) as z:
        for name in z.namelist():
            file_name = name.rpartition("/")[2].replace(f".{version}", "")       # libonnxruntime.so.1.32.0
            if file_name in LIBRARIES:
                out[f"hear/{file_name}"] = data = z.read(name)
                if (sha := hashlib.sha256(data).hexdigest()) != p.library:
                    raise SystemExit(f"{p.onnxruntime}: {name} is not the one pyproject.toml has; its SHA-256 is {sha}")
            elif name in ("onnxruntime/LICENSE", "onnxruntime/ThirdPartyNotices.txt"):
                out[f"licenses/onnxruntime-{file_name}"] = z.read(name)
    if len(out) != 3:
        raise SystemExit(f"{p.onnxruntime}: the library and its two licence files are not all there: {sorted(out)}")
    return out


def _tree(crate: str, p: Platform, edges: str, *more: str, check: bool = True) -> list[str]:
    """`cargo tree` of a crate's program for the platform, a package a line (name and version, a path after Kalino's
    own), with the features a build for that target turns on. Unchecked, nothing where cargo says no."""
    said = subprocess.run(["cargo", "tree", "-e", edges, "--target", p.rust, "--locked", "--prefix", "none",
                           "--format", "{p}", *more], cwd=ROOT / crate, stdout=subprocess.PIPE,
                          stderr=None if check else subprocess.DEVNULL, check=check, text=True)
    return [line.removesuffix(" (*)") for line in said.stdout.splitlines() if line.strip()] if said.returncode == 0 else []


def _linked(crate: str, p: Platform) -> dict[str, dict]:
    """The crates linked into a crate's program, by name and version: those its build for the platform reaches by
    what it runs on and what that does, with the features that build turns on. Build scripts and macros work while it
    compiles and are no part of it. Not cargo metadata's graph, which turns on every feature any target or test asks
    for: it named crates no build links (libdbus's, ndarray), and Cargo.lock keeps some no build uses."""
    linked = {tuple(line.split()[:2]) for line in _tree(crate, p, "normal,no-proc-macro")}
    said = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked"],
                                     cwd=ROOT / crate, stdout=subprocess.PIPE, check=True).stdout)
    return {f"{c['name']} {c['version']}": c for c in said["packages"]
            if c["source"] and (c["name"], f"v{c['version']}") in linked}           # without one: Kalino's own


def _compiled_c(crates: list[str], p: Platform) -> list[str]:
    """The crates of those linked into the programs that compile C into them (with the cc crate), by name and version:
    their own licence texts go along, as every linked crate's do."""
    linked = {name for crate in crates for name in _linked(crate, p)}
    building = {" ".join(line.split()[:2]).replace(" v", " ", 1) for crate in crates
                for line in _tree(crate, p, "normal,build", "--invert", "cc", "--depth", "1", check=False)}
    return sorted(linked & building)


def free(licence: str) -> bool:
    """Whether a licence, an SPDX expression as crates write it, is one of FREE or lets one of them be picked."""
    return all(any(name.strip("() ") in FREE for name in re.split(r" OR |/", part)) for part in licence.split(" AND "))


def _licences(crates: list[str], p: Platform, release: bool) -> str:
    """The licences of all the crates linked into the programs, each text once. A text that a crate comes without is
    kept beside the crate of ours that uses it (sonora-LICENSE, for sonora-aec3). One found nowhere stops the build,
    and so does a licence that is not FREE."""
    linked = {name: c for crate in crates for name, c in _linked(crate, p).items()}
    if wrong := [f"{name} ({c['license']})" for name, c in linked.items() if not free(c["license"] or "")]:
        raise SystemExit(f"a wheel may not carry these crates, or programs.FREE lacks their licence: {', '.join(wrong)}")
    texts: dict[str, list[str]] = {}             # by its words, a text (its line breaks vary) and after it whose it is

    def add(name: str, file: Path) -> None:
        text = file.read_text(encoding="utf-8", errors="replace").strip()
        texts.setdefault(" ".join(text.split()), [text]).append(f"{name}: {file.name}")

    for name, c in sorted(linked.items()):
        files = [f for f in sorted(Path(c["manifest_path"]).parent.iterdir()) if f.is_file() and LICENCE_FILE.match(f.name)]
        files = files or [f for crate in crates for f in (ROOT / crate).glob("*-LICENSE")
                          if name.startswith(f.name.removesuffix("LICENSE"))]
        if not files:
            raise SystemExit(f"{name} comes without its licence's text")
        for f in files:
            add(name, f)
    zigged = release and p.system != "mac"      # linked by Zig: its own code, LLVM's libunwind, MinGW-w64's on Windows
    if zigged:
        zig = Path(shutil.which("zig")).resolve().parent
        add("Zig", zig / "LICENSE")
        add("libunwind (LLVM's, which Zig links in to unwind)", zig / "lib" / "libunwind" / "LICENSE.TXT")
        if p.system == "win":
            add("MinGW-w64", zig / "lib" / "libc" / "mingw" / "COPYING")
    listed = "".join(f"  {name}: {c['license']}\n" for name, c in sorted(linked.items()))
    c_code = [f"{name}'s" for name in _compiled_c(crates, p)] + (["LLVM's libunwind, which Zig links in"] if zigged else [])
    c_code = f"C and C++ linked into them: {', '.join(c_code)}.\n" if c_code else ""
    return ("Kalino's programs in Rust are linked with these crates, and with Rust's standard library (The Rust Project\n"
            f"Developers, Apache-2.0 OR MIT). The licences follow, each text once.\n{c_code}\n{listed}"
            + "".join(f"\n{'=' * 80}\n{chr(10).join(whose)}\n{'-' * 80}\n{text}\n" for text, *whose in texts.values()))


def _copy(program: Path, folder: Path) -> None:
    folder.mkdir(parents=True, exist_ok=True)
    shutil.copy(program, folder / program.name)


def put(package: Path, p: Platform, release: bool = False) -> None:
    """The programs for a platform and their licences, put into the package in the folder `package`. There is no build
    without the agent. kalino-hear is left out where its library is not listed, and on a Mac without Rust, for its
    stand-in in Python (kalino[ears]); a release is not made without it."""
    agent, crates, rust = f"client/{p.system}", [], release or shutil.which("cargo")
    if p.system == "mac":
        _copy(_swift(), package / "mac")
    elif rust:
        _copy(_cargo(agent, p, release), package / p.system)
        crates.append(agent)
    else:
        raise SystemExit("Building Kalino's agent needs Rust: https://rustup.rs")
    if rust and p.library:
        _copy(_cargo(EARS, p, release), package / "hear")
        crates.append(EARS)
        for name, data in _onnxruntime(p).items():
            (package / name).parent.mkdir(parents=True, exist_ok=True)
            (package / name).write_bytes(data)
        (package / "licenses" / "rust-crates.txt").write_text(_licences(crates, p, release), encoding="utf-8")
    else:
        why = "it needs Rust: https://rustup.rs" if p.library else f"there is none for {p.system} on {p.machine}"
        print(f"kalino-hear is left out ({why}). kalino[ears] hears with Python in its place.", file=sys.stderr)
