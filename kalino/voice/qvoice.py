"""Spoken requests for the live runtime: a recording played into a streaming recognizer as a microphone would, or a
live microphone heard utterance by utterance.

The clip is cut to its speech and padded with LEAD seconds of silence before the first sound. The audio goes to a
QVoice gateway in CHUNK-second buffers on the wall clock, each once it would have been recorded, so the recognizer
decodes on its live cadence. Every partial and the final are handed on as they arrive. The turn closes in one of
two ways. Push to talk: the key comes up RELEASE seconds after the last sound and "finish" goes out then. Open
microphone: there is no key; the microphone keeps recording (TAIL seconds of silence after the speech) and a
the endpointer (kalino.voice.endpoint), fed the same buffers on its own thread, says when the user has finished; "finish" goes out then.

A live microphone (hear) is listened to all the time: an endpointer hears the silence until someone speaks, and
then a recognizer session opens with the last PREROLL seconds before the first sound, takes the audio as it comes
and closes when the endpointer says the user has finished. Then the next utterance is waited for. The microphone is
a kalino-agent's /mic (AgentMic, the Mac's) or recordings played at their own pace (ClipMic, a stand-in).
"""
from __future__ import annotations

import asyncio
import http.client
import json
import queue
import threading
import time
import urllib.parse
import wave
from array import array
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Iterable, Iterator

import websockets

from ..base.places import MAC_AGENT_PORT
from .endpoint import QUIET, SR, Endpointer

LEAD = 0.3
RELEASE = 0.3
PREROLL = 0.48       # live microphone: audio before the first sound that goes to the recognizer with it
LONGEST = 30.0       # live microphone: an utterance is closed after this long whatever the endpointer says
FORGET = 10.0        # live microphone: silence kept while waiting for speech, at most
TAIL = 3.0           # open microphone: silence recorded after the speech, longer than the endpointer's HOLD
MARGIN = 0.05        # kept around the speech so soft onsets and endings stay in
CHUNK = 0.1


@dataclass(frozen=True)
class Clip:
    """A clip and where speech sits in it, in seconds."""
    path: Path
    speech_start: float
    speech_end: float

    def audio(self, after: float = RELEASE) -> tuple[bytes, float, float]:
        """Little-endian 16-bit samples from the start of the recording to `after` seconds past the last sound, and
        when speech ends and the recording stops, in seconds from its start."""
        with wave.open(str(self.path), "rb") as w:
            if (w.getframerate(), w.getnchannels(), w.getsampwidth()) != (SR, 1, 2):
                raise ValueError(f"{self.path}: want 16 kHz mono 16-bit")
            pcm = array("h", w.readframes(w.getnframes()))
        a = max(0, int((self.speech_start - MARGIN) * SR))
        b = min(len(pcm), int((self.speech_end + MARGIN) * SR))
        end = LEAD + self.speech_end - a / SR
        stop = end + after
        out = array("h", bytes(2 * int(LEAD * SR))) + pcm[a:b]
        total = int(round(stop * SR))
        out = (out + array("h", bytes(2 * max(0, total - len(out)))))[:total]
        return out.tobytes(), round(end, 3), round(stop, 3)


Heard = Callable[[str, bool], None]          # (text so far, final)


def speak(url: str, clip: Clip, heard: Heard, context: str = "", endpointer: Endpointer | None = None) -> dict:
    """Play `clip` into the gateway at `url` and report what it hears: by push to talk, or into an open microphone
    when an `endpointer` is given. Returns when the recording started (on the monotonic clock) and, in seconds
    from then, when speech ended, the turn closed and the final arrived; `endpointed` says whether the endpointer
    closed the turn (else the recording ran out first). Blocks until the final (run it on a thread)."""
    return asyncio.run(_speak(url, clip, heard, context, endpointer))


async def _speak(url: str, clip: Clip, heard: Heard, context: str, endpointer: Endpointer | None) -> dict:
    audio, end, stop = clip.audio(TAIL if endpointer else RELEASE)
    step = int(CHUNK * SR) * 2
    loop = asyncio.get_running_loop()
    over = asyncio.Event()                   # the endpointer has closed the turn
    fired: list[float] = []
    buffers: queue.Queue = queue.Queue()
    async with websockets.connect(url, max_size=None) as ws:
        await ws.send(json.dumps({"type": "start", "context": context, "language": "Chinese"}))
        ready = json.loads(await ws.recv())
        if ready.get("type") != "ready":
            raise RuntimeError(f"gateway answered {ready}")
        t0 = time.monotonic()
        final: list = []

        async def receive() -> None:
            async for raw in ws:
                m = json.loads(raw)
                if m["type"] == "partial":
                    heard(m["text"], False)
                elif m["type"] == "final":
                    final.append(round(time.monotonic() - t0, 3))
                    heard(m["text"], True)
                    return
                elif m["type"] == "error":
                    raise RuntimeError(m["message"])

        def judge() -> None:                 # may fall behind the recording, never holds it up
            while (pcm := buffers.get()) is not None:
                if endpointer.feed(pcm):
                    fired.append(round(time.monotonic() - t0, 3))
                    loop.call_soon_threadsafe(over.set)
                    return

        if endpointer is not None:
            threading.Thread(target=judge, daemon=True).start()
        rx = asyncio.create_task(receive())
        for k in range(0, len(audio), step):
            piece = audio[k:k + step]
            wait = t0 + (k + len(piece)) / 2 / SR - time.monotonic()     # a buffer goes out once recorded
            if wait > 0:
                try:
                    await asyncio.wait_for(over.wait(), wait)
                except TimeoutError:
                    pass
            if over.is_set():
                break
            await ws.send(piece)
            if endpointer is not None:
                buffers.put(piece)
        buffers.put(None)
        closed = fired[0] if fired else stop
        endpointed = bool(fired) if endpointer is not None else None
        await ws.send(json.dumps({"type": "finish"}))
        await asyncio.wait_for(rx, timeout=30)
    return {"started": t0, "speech_end": end, "closed": closed, "endpointed": endpointed,
            "final": final[0] if final else None}


Utterance = Callable[[], tuple[Heard, Callable[[dict], None]]]    # a new utterance: where its words go, and its end


class AgentMic:
    """The microphone of a kalino-agent (its /mic): 16 kHz mono 16-bit samples, 0.1 s a piece, as they are recorded."""

    def __init__(self, url: str, token: str = ""):
        u = urllib.parse.urlsplit(url if "//" in url else "http://" + url)
        self.host, self.port, self.token = u.hostname or "127.0.0.1", u.port or MAC_AGENT_PORT, token

    def __iter__(self) -> Iterator[bytes]:
        conn = http.client.HTTPConnection(self.host, self.port, timeout=30)
        try:
            conn.request("GET", "/mic", headers={"Authorization": f"Bearer {self.token}"} if self.token else {})
            r = conn.getresponse()
            if r.status != 200:
                raise RuntimeError(f"the agent's microphone answered {r.status}: {r.read()[:200]!r}")
            while piece := r.read(int(CHUNK * SR) * 2):
                yield piece
        finally:
            conn.close()


class ClipMic:
    """A stand-in microphone: recordings (16 kHz mono 16-bit) played one after another at the pace they were
    recorded, `gap` seconds of silence before each and `tail` after the last."""

    def __init__(self, paths: Iterable[Path], gap: float = 1.0, tail: float = 4.0):
        self.paths, self.gap, self.tail = [Path(p) for p in paths], gap, tail

    def __iter__(self) -> Iterator[bytes]:
        audio = bytearray()
        for path in self.paths:
            with wave.open(str(path), "rb") as w:
                if (w.getframerate(), w.getnchannels(), w.getsampwidth()) != (SR, 1, 2):
                    raise ValueError(f"{path}: want 16 kHz mono 16-bit")
                audio += bytes(2 * int(self.gap * SR)) + w.readframes(w.getnframes())
        audio += bytes(2 * int(self.tail * SR))
        step = int(CHUNK * SR) * 2
        t0 = time.monotonic()
        for k in range(0, len(audio), step):
            piece = bytes(audio[k:k + step])
            wait = t0 + (k + len(piece)) / 2 / SR - time.monotonic()     # a buffer comes once recorded
            if wait > 0:
                time.sleep(wait)
            yield piece


def hear(url: str, mic: Iterable[bytes], endpointer: Callable[[], Endpointer], context: str,
         utterance: Utterance, stop: threading.Event | None = None) -> None:
    """Listen to `mic` until it ends or `stop` is set: every utterance goes to the gateway at `url` on its own
    session. For each, `utterance()` is called as it starts and gives where its words go (partials, then the final)
    and what to call with its timing at its end: when it opened (monotonic), and in seconds from then when the
    last window of speech ended, when the endpointer closed it and when the final came."""
    pieces: queue.Queue = queue.Queue()
    stop = stop or threading.Event()
    failed: list[Exception] = []

    def record() -> None:
        try:
            for piece in mic:
                pieces.put(piece)
                if stop.is_set():
                    break
        except Exception as ex:                  # the microphone broke: listening ends, and says why
            failed.append(ex)
        finally:
            pieces.put(None)

    threading.Thread(target=record, daemon=True).start()
    asyncio.run(_hear(url, pieces, endpointer, context, utterance, stop))
    if failed:
        raise failed[0]


async def _next(pieces: queue.Queue) -> bytes | None:
    """The next piece of audio (None once the microphone has ended), without holding up the event loop."""
    return await asyncio.get_running_loop().run_in_executor(None, pieces.get)


async def _hear(url: str, pieces: queue.Queue, endpointer: Callable[[], Endpointer], context: str,
                utterance: Utterance, stop: threading.Event) -> None:
    keep = int(PREROLL * SR) * 2
    while not stop.is_set():
        e = endpointer()
        while not e.armed:                       # silence: the endpointer arms at the first window of speech
            piece = await _next(pieces)
            if piece is None or stop.is_set():
                return
            e.feed(piece)
            if not e.armed and len(e.audio) > FORGET * SR * 2:
                e = endpointer()
        heard, done = utterance()
        opened = time.monotonic()
        try:
            timing = await _utterance(url, bytes(e.audio[-keep:]), pieces, e, heard, context)
        except Exception as ex:                  # this utterance is lost; the microphone goes on with the next
            timing = {"started": opened, "speech_end": None, "closed": round(time.monotonic() - opened, 3),
                      "endpointed": False, "final": None, "ended": False, "error": f"{type(ex).__name__}: {ex}"}
        done(timing)
        if timing.get("ended"):
            return


async def _utterance(url: str, first: bytes, pieces: queue.Queue, e: Endpointer, heard: Heard,
                     context: str) -> dict:
    """One utterance on its own recognizer session: `first` (the audio from just before the first sound), then the
    microphone as it comes, until the endpointer (already armed by `first`) says the user has finished."""
    loop = asyncio.get_running_loop()
    over = asyncio.Event()
    fired: list[float] = []
    buffers: queue.Queue = queue.Queue()
    ended = False
    async with websockets.connect(url, max_size=None) as ws:
        await ws.send(json.dumps({"type": "start", "context": context, "language": "Chinese"}))
        ready = json.loads(await ws.recv())
        if ready.get("type") != "ready":
            raise RuntimeError(f"gateway answered {ready}")
        t0 = time.monotonic()
        final: list = []

        async def receive() -> None:
            async for raw in ws:
                m = json.loads(raw)
                if m["type"] == "partial":
                    heard(m["text"], False)
                elif m["type"] == "final":
                    final.append(round(time.monotonic() - t0, 3))
                    heard(m["text"], True)
                    return
                elif m["type"] == "error":
                    raise RuntimeError(m["message"])

        def judge() -> None:                     # may fall behind the microphone, never holds it up
            while (pcm := buffers.get()) is not None:
                if e.feed(pcm):
                    fired.append(round(time.monotonic() - t0, 3))
                    loop.call_soon_threadsafe(over.set)
                    return

        base = len(e.audio) / 2 / SR             # the endpointer's audio before this moment, in seconds
        threading.Thread(target=judge, daemon=True).start()
        rx = asyncio.create_task(receive())
        await ws.send(first)
        waiting = asyncio.create_task(over.wait())
        while not over.is_set() and time.monotonic() - t0 < LONGEST:
            getting = asyncio.ensure_future(_next(pieces))
            await asyncio.wait({getting, waiting}, return_when=asyncio.FIRST_COMPLETED)
            if not getting.done():               # the endpointer closed the turn first: the piece on its way
                piece = await getting            # belongs to what comes after this utterance
                if piece is None:
                    ended = True
                else:
                    _push_front(pieces, piece)
                break
            piece = getting.result()
            if piece is None:
                ended = True
                break
            await ws.send(piece)
            buffers.put(piece)
        waiting.cancel()
        buffers.put(None)
        closed = fired[0] if fired else round(time.monotonic() - t0, 3)
        await ws.send(json.dumps({"type": "finish"}))
        await asyncio.wait_for(rx, timeout=30)
    spoken = [w["t"] for w in list(e.log) if w["speech"] >= QUIET]
    return {"started": t0, "speech_end": round(spoken[-1] - base, 3) if spoken else None, "closed": closed,
            "endpointed": bool(fired), "final": final[0] if final else None, "ended": ended}


def _push_front(pieces: queue.Queue, piece: bytes) -> None:
    """Put a piece back at the head of the queue, for the next utterance's listening."""
    with pieces.mutex:
        pieces.queue.appendleft(piece)
        pieces.not_empty.notify()
