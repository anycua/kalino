"""The open microphone's listener on this machine, open models only: Silero VAD 6.3 (MIT) hears whether someone is
speaking, Smart Turn v3.2 (BSD-2-Clause) whether they have finished their turn. Both run on the CPU through ONNX
Runtime. The weights come from Hugging Face at pinned revisions, into its usual cache, and are checked by SHA-256.

Silero takes 512 samples at a time (32 ms) and keeps its state between them, so each utterance gets a fresh stream;
a 160 ms window counts as speech by its loudest chunk. Smart Turn hears the last 8 s up to now (zeros in front when
shorter), as log-mel features computed here the way Whisper's feature extractor does (a test checks them
against it).

Jev-Tiny's answer to "is someone speaking" stays up about half a second after a speaker stops; Silero's drops at once.
The same rule on Silero therefore waits PAUSE windows, 0.96 s, before it asks Smart Turn: on the 600 synthesized and
100 recorded requests that cuts speakers off and leaves turns unclosed about as often as
Jev-Tiny's J48 does (13 + 0 against 8 + 6 on the recordings, 56 + 0 against 76 + 2 on the synthesized lines), and
closes the turn about 0.2 s later at the median.
"""
from __future__ import annotations

import hashlib
import json
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import NamedTuple
from urllib.parse import urlsplit

import numpy as np
import onnxruntime as ort
from huggingface_hub import constants, hf_hub_download, try_to_load_from_cache
from huggingface_hub.errors import LocalEntryNotFoundError
from huggingface_hub.utils import tqdm

from ..base.places import DATA, read_private, write_private
from .endpoint import HOLD, PAUSE, SR, THETA, Endpointer
from .hearing import UNREACHED

MODELS = json.loads(Path(__file__).with_name("models.json").read_text("utf-8"))   # shared with crates/voice


class File(NamedTuple):
    """A file of one of MODELS: where it is, how big, and its SHA-256."""
    repo: str
    revision: str
    name: str
    bytes: int
    sha256: str


def spec(model: str, name: str) -> File:
    m = MODELS[model]
    return File(m["repo"], m["revision"], name, **m["files"][name])


SILERO = spec("silero", "silero_vad.onnx")
SMART_TURN = spec("smart_turn", "smart-turn-v3.2-gpu.onnx")
VAD_STEP = 512         # Silero's step at 16 kHz
CONTEXT = 64           # samples of the previous step it sees again
SECONDS = 8            # Smart Turn hears the last 8 s
N_FFT, HOP, MELS = 400, 160, 80
CHECKED = DATA / "checked.json"         # model files whose SHA-256 was checked: path -> [size, mtime_ns, sha]


def cached(file: File) -> bool:
    """Whether a model file is in the Hugging Face cache already (fetch then reads no network)."""
    return isinstance(try_to_load_from_cache(file.repo, file.name, revision=file.revision), str)


def _told(came: Callable[[int], None]) -> type:
    """huggingface_hub's progress bar for one file, shown nowhere: `came` hears how many bytes there are so far."""
    class Bar(tqdm):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **{**kwargs, "disable": True})
            self.so_far = int(kwargs.get("initial") or 0)
            came(self.so_far)

        def update(self, n=1):
            self.so_far += int(n or 0)
            came(self.so_far)
    return Bar


def _amiss(path: Path, sha256: str) -> str:
    """What is wrong with a model file, by its SHA-256; empty when nothing is. Read once: the file, its size and its
    time are kept in CHECKED, so the recognizer's 987 MB are not read again at every start; a file changed since
    (another size or time) is read again."""
    real = path.resolve()
    st = real.stat()
    mark = [st.st_size, st.st_mtime_ns, sha256]
    try:
        seen = read_private(CHECKED)
    except (OSError, ValueError):            # unreadable: everything is checked again
        seen = {}
    if seen.get(str(real)) == mark:
        return ""
    got = hashlib.sha256(real.read_bytes()).hexdigest()
    if got != sha256:
        return f"SHA-256 {got[:12]}, expected {sha256[:12]}"
    try:
        write_private(CHECKED, {**seen, str(real): mark})
    except OSError:                          # not kept: checked again next time
        pass
    return ""


def fetch(file: File, came: Callable[[int], None] = lambda n: None) -> Path:
    """A model file of a pinned revision from the Hugging Face cache, fetched into it when it is not there (`came` hears
    how much has come), and checked by its SHA-256. One that is not what it should be goes, and is fetched once more:
    left there, it would stop every start after this one."""
    for last in (False, True):
        try:
            path = Path(hf_hub_download(file.repo, file.name, revision=file.revision, tqdm_class=_told(came)))
        except LocalEntryNotFoundError as e:             # what the library says when the Hub does not answer
            raise RuntimeError(f"{UNREACHED} {urlsplit(constants.ENDPOINT).netloc} ({e.__cause__ or e})") from None
        why = _amiss(path, file.sha256)
        if not why:
            return path
        path.resolve().unlink(missing_ok=True)
        path.unlink(missing_ok=True)
        if last:
            raise RuntimeError(f"{file.repo}/{file.name}@{file.revision[:7]}: {why}")
    raise AssertionError("unreachable")


def _session(path: Path) -> ort.InferenceSession:
    so = ort.SessionOptions()
    so.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    so.inter_op_num_threads = so.intra_op_num_threads = 1
    return ort.InferenceSession(str(path), sess_options=so, providers=["CPUExecutionProvider"])


def _hz_to_mel(f: np.ndarray) -> np.ndarray:
    """Slaney's mel scale: linear below 1 kHz, logarithmic above."""
    f = np.asarray(f, dtype=np.float64)
    return np.where(f >= 1000.0, 15.0 + np.log(np.maximum(f, 1e-10) / 1000.0) * (27.0 / np.log(6.4)), 3.0 * f / 200.0)


def _mel_to_hz(m: np.ndarray) -> np.ndarray:
    m = np.asarray(m, dtype=np.float64)
    return np.where(m >= 15.0, 1000.0 * np.exp(np.log(6.4) / 27.0 * (m - 15.0)), 200.0 * m / 3.0)


def mel_filters(mels: int = MELS) -> np.ndarray:
    """(201, mels) triangular filters on Slaney's scale with Slaney's area normalization, 0 to 8 kHz."""
    fft_freqs = np.linspace(0, SR // 2, 1 + N_FFT // 2)
    freqs = _mel_to_hz(np.linspace(_hz_to_mel(0.0), _hz_to_mel(SR / 2), mels + 2))
    diff = np.diff(freqs)
    slopes = freqs[None, :] - fft_freqs[:, None]
    bank = np.maximum(0.0, np.minimum(-slopes[:, :-2] / diff[:-1], slopes[:, 2:] / diff[1:]))
    return bank * (2.0 / (freqs[2:mels + 2] - freqs[:mels]))[None, :]


_FILTERS = mel_filters()
_WINDOW = np.hanning(N_FFT + 1)[:-1]          # periodic Hann


def mel_frames(x: np.ndarray, filters: np.ndarray, a: int = 0, b: int | None = None) -> np.ndarray:
    """Whisper's log-mel of float audio before its floor and scaling: log10 of the mel power, (mels, frames), of
    frames a to b. A frame is a 25 ms Hann window every 10 ms, centred, the audio reflected at both ends; b defaults
    to all frames but the last, which Whisper drops."""
    x = np.pad(np.asarray(x, dtype=np.float64), N_FFT // 2, mode="reflect")
    windows = np.lib.stride_tricks.sliding_window_view(x, N_FFT)[::HOP]
    b = len(windows) - 1 if b is None else b
    spec = np.abs(np.fft.rfft(windows[a:b] * _WINDOW, axis=1).astype(np.complex64), dtype=np.float64) ** 2
    return np.log10(np.maximum(1e-10, filters.T @ spec.T))


def features(pcm: np.ndarray) -> np.ndarray:
    """Smart Turn's input from 16 kHz int16 audio up to now: (1, 80, 800) normalized log-mel of the last 8 s."""
    n = SECONDS * SR
    x = pcm[-n:].astype(np.float32) / 32768.0
    x = np.pad(x, (n - len(x), 0))
    x = (x - x.mean()) / np.sqrt(x.var() + 1e-7)
    mel = mel_frames(x, _FILTERS).astype(np.float32)
    mel = np.maximum(mel, mel.max() - 8.0)
    return ((mel + 4.0) / 4.0)[None]


@dataclass
class Listener:
    """The two models, loaded once and shared by every utterance."""
    vad: ort.InferenceSession
    turn: ort.InferenceSession

    @classmethod
    def load(cls) -> "Listener":
        return cls(_session(fetch(SILERO)), _session(fetch(SMART_TURN)))

    def finished(self, pcm: np.ndarray) -> float:
        """Smart Turn's probability that the speaker has finished, from 16 kHz int16 audio up to now."""
        return float(self.turn.run(None, {"input_features": features(pcm)})[0].reshape(-1)[0])


class VadStream:
    """Silero over one utterance: 512-sample steps, its state carried from one to the next."""

    def __init__(self, session: ort.InferenceSession):
        self.session = session
        self.state = np.zeros((2, 1, 128), dtype=np.float32)
        self.context = np.zeros((1, CONTEXT), dtype=np.float32)
        self.rest = np.zeros(0, dtype=np.float32)

    def __call__(self, samples: np.ndarray) -> list[float]:
        """Float samples in [-1, 1] recorded since the last call; the speech probability of each whole step."""
        x = np.concatenate([self.rest, samples.astype(np.float32)])
        out = []
        for i in range(0, len(x) - VAD_STEP + 1, VAD_STEP):
            step = np.concatenate([self.context, x[None, i:i + VAD_STEP]], axis=1)
            prob, self.state = self.session.run(None, {"input": step, "state": self.state,
                                                       "sr": np.array(SR, dtype=np.int64)})
            self.context = step[:, -CONTEXT:]
            out.append(float(prob[0, 0]))
        self.rest = x[len(out) * VAD_STEP:]
        return out


class LocalEndpointer(Endpointer):
    """The endpointer with the open models on this machine."""

    def __init__(self, listener: Listener, need: int = PAUSE, theta: float = THETA, hold: int = HOLD):
        super().__init__(need, theta, hold)
        self.listener = listener
        self.vad = VadStream(listener.vad)

    def speech(self, window: bytes) -> float:
        probs = self.vad(np.frombuffer(window, dtype=np.int16).astype(np.float32) / 32768.0)
        return max(probs) if probs else 0.0

    def done(self, audio: bytes) -> float:
        return self.listener.finished(np.frombuffer(audio, dtype=np.int16))
