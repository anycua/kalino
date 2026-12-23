"""Spoken requests for the live runtime: a recording played into a streaming recognizer as a microphone would, or a
live microphone heard turn by turn.

The clip is cut to its speech and padded with LEAD seconds of silence before the first sound. The audio goes to a
QVoice gateway in CHUNK-second buffers on the wall clock, each once it would have been recorded, so the recognizer
decodes on its live cadence. Every partial and the final are handed on as they arrive. The turn closes in one of
two ways. Push to talk: the key comes up RELEASE seconds after the last sound and "finish" goes out then. Open
microphone: there is no key; the microphone keeps recording (TAIL seconds of silence after the speech) and
the endpointer (kalino.voice.endpoint), fed the same buffers on its own thread, says when the user has finished;
"finish" goes out then.

A live microphone (hear) is listened to all the time. Its turns are heard by the gateway itself where it can (kalino-hear:
crates/voice/src/gateway.rs has the messages): all of the microphone goes to it over one connection, and it says when
someone begins to speak, the words as they come and the final. With a gateway that only knows utterances (QVoice)
they are told here (kalino.voice.turns), and each gets a session of its own. The microphone is a kalino-agent's /mic
(AgentMic, the Mac's) or recordings played at their own pace (ClipMic, a stand-in).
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
from typing import Callable, Iterable, Iterator, Protocol

import websockets
from websockets.sync.client import ClientConnection, connect

from ..base.places import AGENT_PORT
from .endpoint import PAUSE, SR, Endpointer
from .turns import Began, Brought, Over, Turns

LEAD = 0.3
RELEASE = 0.3
TAIL = 3.0           # open microphone: silence recorded after the speech, longer than the endpointer's HOLD
MARGIN = 0.05        # kept around the speech so soft onsets and endings stay in
CHUNK = 0.1
FINAL_WITHIN = 30.0  # seconds a gateway may take over a final
# How a gateway's connection is opened: it is on this machine, or at this end of a tunnel, so it is reached past whatever
# proxy the user's environment names; and its messages may be of any size.
OPENED = {"proxy": None, "max_size": None}
BACK_AFTER = 1.0          # live microphone: seconds until a gateway that has gone is tried again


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


class Heard(Protocol):
    """Where the words go as they are heard: all of them so far; `final`, once the turn is over; `lull`, when the user
    has fallen silent and they are, as far as anyone can tell yet, all of them."""
    def __call__(self, text: str, final: bool, lull: bool = False) -> None: ...


def _start(context: str, words: Iterable[str] = ()) -> dict:
    """The message that opens a session: the context the recognizer reads, or (kalino-hear) the words it names."""
    words = list(words)
    return {"type": "start", "context": context, "language": "Chinese", **({"hotwords": words} if words else {})}


def speak(url: str, clip: Clip, heard: Heard, context: str = "", endpointer: Endpointer | None = None,
          words: Iterable[str] = ()) -> dict:
    """Play `clip` into the gateway at `url` and report what it hears: by push to talk, or into an open microphone
    when an `endpointer` is given. Returns when the recording started (on the monotonic clock) and, in seconds
    from then, when speech ended, the turn closed and the final arrived; `endpointed` says whether the endpointer
    closed the turn (else the recording ran out first). Blocks until the final (run it on a thread)."""
    return asyncio.run(_speak(url, clip, heard, _start(context, words), endpointer))


async def _speak(url: str, clip: Clip, heard: Heard, start: dict, endpointer: Endpointer | None) -> dict:
    audio, end, stop = clip.audio(TAIL if endpointer else RELEASE)
    step = int(CHUNK * SR) * 2
    loop = asyncio.get_running_loop()
    over = asyncio.Event()                   # the endpointer has closed the turn
    fired: list[float] = []
    buffers: queue.Queue = queue.Queue()
    async with websockets.connect(url, **OPENED) as ws:
        await _ready(ws, start)
        t0 = time.monotonic()
        final: list = []

        async def receive() -> None:
            last = ""
            async for raw in ws:
                m = json.loads(raw)
                if m["type"] == "partial":
                    heard(m["text"], False, m["text"] == last)       # said again as it was: the words hold still
                    last = m["text"]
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
        await asyncio.wait_for(rx, timeout=FINAL_WITHIN)
    return {"started": t0, "speech_end": end, "closed": closed, "endpointed": endpointed,
            "final": final[0] if final else None}


async def _ready(ws, start: dict) -> dict:
    """Open a session; what the gateway answers once it is ready."""
    await ws.send(json.dumps(start))
    ready = json.loads(await ws.recv())
    if ready.get("type") != "ready":
        raise RuntimeError(ready.get("message") or f"gateway answered {ready}")
    return ready


class HearEndpointer(Endpointer):
    """The two questions put to a kalino-hear, over a connection (judge_at) kept for the next turns too."""

    def __init__(self, ws: ClientConnection):
        super().__init__(PAUSE)
        self.ws = ws
        self._ask({"type": "judge"})

    def _ask(self, what: dict | bytes) -> dict:
        self.ws.send(what if isinstance(what, bytes) else json.dumps(what))
        m = json.loads(self.ws.recv(timeout=10))
        if m["type"] == "error":
            raise RuntimeError(m["message"])
        return m

    def speech(self, window: bytes) -> float:
        return self._ask(window)["p"]

    def done(self, audio: bytes) -> float:           # of the windows it has heard: all the audio so far
        return self._ask({"type": "done"})["p"]


def judge_at(url: str) -> ClientConnection:
    """A connection to a kalino-hear for HearEndpointers to ask over (a context: closed at its end)."""
    return connect(url, **OPENED)


def hears_turns(url: str) -> bool:
    """Whether the gateway at `url` hears turns itself (kalino-hear). A QVoice gateway does not know the question, and
    one that is not there cannot say."""
    try:
        with connect(url, open_timeout=3, **OPENED) as ws:
            ws.send(json.dumps({"type": "judge"}))
            return json.loads(ws.recv(timeout=3)).get("type") == "ready"
    except (OSError, ValueError, websockets.WebSocketException):      # a timeout is an OSError
        return False


Utterance = Callable[[], tuple[Heard, Callable[[dict], None]]]    # a new utterance: where its words go, and its end


class AgentMic:
    """The microphone of a kalino-agent (its /mic): 16 kHz mono 16-bit samples, 0.1 s a piece, as they are recorded.
    With `played` (where the agent's /health has it), two channels: left the microphone, right what the computer plays
    meanwhile, for the ears to take the one out of the other."""

    def __init__(self, url: str, token: str = "", played: bool = False):
        u = urllib.parse.urlsplit(url if "//" in url else "http://" + url)
        self.host, self.port, self.token = u.hostname or "127.0.0.1", u.port or AGENT_PORT, token
        self.channels = 2 if played else 1

    def __iter__(self) -> Iterator[bytes]:
        conn = http.client.HTTPConnection(self.host, self.port, timeout=30)
        try:
            conn.request("GET", "/mic?played=1" if self.channels == 2 else "/mic", headers={"Authorization": f"Bearer {self.token}"} if self.token else {})
            r = conn.getresponse()
            if r.status != 200:
                raise RuntimeError(f"the agent's microphone answered {r.status}: {r.read()[:200]!r}")
            while piece := r.read(int(CHUNK * SR) * 2 * self.channels):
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


def hear(url: str, mic: Iterable[bytes], endpointer: Callable[[], Endpointer] | None, context: str,
         utterance: Utterance, stop: threading.Event | None = None, words: Iterable[str] = (),
         log: list | None = None, channels: int = 1) -> None:
    """Listen to `mic` (pieces of `channels`, see AgentMic) until it ends or `stop` is set, a turn at a time. The gateway at `url` hears the turns, or, given
    an `endpointer` for each, they are told here and each goes to the gateway on its own session. For each,
    `utterance()` is called as it starts and gives where its words go (partials, then the final)
    and what to call with its timing at its end: when it opened (monotonic), and in seconds from then when the
    last window of speech ended, when it was closed and when the final came. `log` gets each turn's windows as the
    endpointer judged them."""
    stop, log = stop or threading.Event(), [] if log is None else log
    start, failed = _start(context, words), []
    if channels > 1:
        start["channels"] = channels

    async def listen() -> None:
        loop, pieces = asyncio.get_running_loop(), asyncio.Queue()

        def put(piece: bytes | None) -> None:
            try:
                loop.call_soon_threadsafe(pieces.put_nowait, piece)
            except RuntimeError:                 # the listening has ended meanwhile
                stop.set()

        def record() -> None:
            try:
                for piece in mic:
                    put(piece)
                    if stop.is_set():
                        break
            except Exception as ex:              # the microphone broke: listening ends, and says why
                failed.append(ex)
            finally:
                put(None)

        threading.Thread(target=record, daemon=True).start()
        if endpointer is None:
            await _microphone(url, pieces, start, utterance, stop, log)
        else:
            await _turns(url, pieces, start, Turns(endpointer), utterance, stop, log)

    asyncio.run(listen())
    if failed:
        raise failed[0]


class _Turn:
    """A turn under way, told to the runtime: its words as they come, then its timing, or what lost it."""

    def __init__(self, utterance: Utterance, now: float = 0.0):
        self.heard, self._done = utterance()
        self.t0, self.now = time.monotonic(), now    # when it opened, on this clock and in the microphone's audio
        self.timing: dict = {}
        self.words = ""                              # as last heard

    def since(self) -> float:
        return round(time.monotonic() - self.t0, 3)

    def so_far(self, text: str, lull: bool = False) -> None:
        self.words = text
        self.heard(text, False, lull)

    def over(self, speech_end: float, endpointed: bool) -> None:
        self.timing = {"speech_end": round(speech_end - self.now, 3), "closed": self.since(), "endpointed": endpointed}

    def final(self, text: str, ended: bool) -> None:
        at = self.since()
        self.heard(text, True)
        self._done({"started": self.t0, **self.timing, "final": at, "ended": ended})

    def lost(self, error: Exception, ended: bool = False) -> None:
        self._done({"started": self.t0, "speech_end": None, "closed": self.since(), "endpointed": False, "final": None,
                    "ended": ended, "error": f"{type(error).__name__}: {error}"})


async def _microphone(url: str, pieces: asyncio.Queue, start: dict, utterance: Utterance, stop: threading.Event,
                      log: list) -> None:
    """The turns the gateway hears: all of the microphone goes to it over one connection. When the gateway goes, the
    turn under way is lost (or one is told as lost, so that the user learns of it), and it is tried again until it is
    back; what is said meanwhile is not heard. Once `stop` is set nothing more is told."""
    ended = told = False                         # the microphone has ended; the gateway's going has been told

    async def send(ws) -> None:
        nonlocal ended
        while (piece := await pieces.get()) is not None and not stop.is_set():
            await ws.send(piece)
        ended = True
        await ws.send(json.dumps({"type": "finish"}))

    while not ended:
        turn: _Turn | None = None
        try:
            async with websockets.connect(url, ping_timeout=FINAL_WITHIN, **OPENED) as ws:
                if not (await _ready(ws, {**start, "turns": True})).get("turns"):
                    raise RuntimeError("the gateway does not hear turns")
                sending = asyncio.create_task(send(ws))
                try:
                    async for raw in ws:
                        m = json.loads(raw)
                        if m["type"] == "began":
                            turn, told = _Turn(utterance, m["now"]), False
                        elif m["type"] == "error" and turn is None:
                            raise RuntimeError(m["message"])
                        elif turn is None:
                            continue
                        elif m["type"] in ("partial", "lull"):
                            turn.so_far(m["text"], m["type"] == "lull")
                        elif m["type"] == "over":
                            turn.over(m["speech_end"], m["endpointed"])
                            log.append(m["windows"])
                        elif m["type"] == "final":
                            turn.final(m["text"], ended)
                            turn = None
                        elif m["type"] == "error":
                            turn.lost(RuntimeError(m["message"]), ended)
                            turn = None
                finally:
                    sending.cancel()
                    await asyncio.gather(sending, return_exceptions=True)
            if turn is not None or not ended:
                raise ConnectionError("the gateway closed the connection")
        except Exception as ex:
            if stop.is_set():                    # the listening is over: the gateway may go
                return
            if turn is None and not told:
                turn = _Turn(utterance)
            if turn is not None:
                turn.lost(ex, ended)
            told = True
            await asyncio.sleep(0 if ended else BACK_AFTER)
            while not pieces.empty():            # said while nobody heard it
                ended = pieces.get_nowait() is None or ended
        ended = ended or stop.is_set()


async def _turns(url: str, pieces: asyncio.Queue, start: dict, turns: Turns, utterance: Utterance,
                 stop: threading.Event, log: list) -> None:
    """The turns told here, each on its own session with the gateway: `turns` hears the microphone on a thread, so what
    it asks may take a while; the pieces of a turn go to the gateway before they are judged. A session that fails
    costs that turn alone, and is said."""
    turn = ws = receiving = None

    async def open_session(began: Began) -> None:
        nonlocal ws, receiving
        ws = await websockets.connect(url, **OPENED)
        await _ready(ws, start)
        turn.t0 = time.monotonic()
        receiving = asyncio.create_task(_words(ws, turn))
        await ws.send(began.audio)

    async def close_session(over: Over, ended: bool) -> None:
        turn.over(over.speech_end, over.endpointed)
        await ws.send(json.dumps({"type": "finish"}))
        turn.final(await asyncio.wait_for(receiving, FINAL_WITHIN), ended)

    async def attempt(step, last: bool, ended: bool = False) -> None:
        nonlocal turn, ws, receiving
        try:
            await step
        except Exception as ex:
            turn.lost(ex, ended)
            last = True
        if last:
            if receiving is not None:
                receiving.cancel()
            if ws is not None:
                await ws.close()
            turn = ws = receiving = None

    while not stop.is_set():
        piece = await pieces.get()
        if piece is not None and turn is not None:
            await attempt(ws.send(piece), last=False)
        step = Brought(over=turns.end()) if piece is None else await asyncio.to_thread(turns.feed, piece)
        if step.began is not None:
            turn = _Turn(utterance, step.began.now)
            await attempt(open_session(step.began), last=False)
        if step.lull and turn is not None:       # the words as the gateway last gave them: it is not asked for more
            turn.so_far(turn.words, lull=True)
        if step.over is not None:
            log.append(step.over.windows)
            if turn is not None:
                await attempt(close_session(step.over, piece is None), last=True, ended=piece is None)
        if piece is None:
            return


async def _words(ws, turn: _Turn) -> str:
    """The partials of a session, handed on as they come; its final."""
    async for raw in ws:
        m = json.loads(raw)
        if m["type"] == "partial":               # said again as it was: the words hold still
            turn.so_far(m["text"], lull=m["text"] == turn.words)
        elif m["type"] == "final":
            return m["text"]
        elif m["type"] == "error":
            raise RuntimeError(m["message"])
    raise ConnectionError("the gateway closed the session before its final")
