"""kalino-hear in Python, for an install without it: the recognizer and the turns of an open microphone behind QVoice's
protocol, so `kalino live --qvoice ws://127.0.0.1:8895/ws` hears with it. Its arguments and messages are kalino-hear's
own (crates/voice/src/main.rs; the protocol is told in gateway.rs there).

    python -m kalino.voice.gateway [--host 127.0.0.1] [--port 8895] [--threads 4] [--turns-only]
    python -m kalino.voice.gateway fetch [--turns-only]
"""
from __future__ import annotations

import argparse
import asyncio
import json
import sys
import time

import numpy as np
import websockets
from huggingface_hub import constants as hf_constants
from huggingface_hub.utils import logging as hf_logging

from ..desktop import own
from . import recognizer
from .listen import SILERO, SMART_TURN, File, Listener, LocalEndpointer, cached, fetch, spec
from .turns import Brought, Turns

GATEWAY_PORT = 8895
TELLS_EVERY = 0.25       # seconds at least between two lines on how much of a file has come


def fetch_models(turns_only: bool) -> None:
    """The models, fetched when missing, with a JSON line ({"file", "done", "total"}, in bytes) for each file that is to
    come before any does, then on how much of it has."""
    hf_logging.set_verbosity_error()     # its output is a log: no notes from the Hub (unauthenticated requests),
    hf_constants.HF_HUB_DISABLE_SYMLINKS_WARNING = True  # no word that Windows copies where links are not allowed
    words = [] if turns_only else [spec("recognizer", name) for name in recognizer.ASR_FILES]
    files = [*words, SILERO, SMART_TURN]

    def tell(file: File, done: int) -> None:
        print(json.dumps({"file": file.name, "done": done, "total": file.bytes}), flush=True)

    for file in files:
        if not cached(file):
            tell(file, 0)
    for file in files:
        said = 0.0

        def came(done: int, file: File = file) -> None:
            nonlocal said
            if time.monotonic() - said >= TELLS_EVERY or done >= file.bytes:
                said = time.monotonic()
                tell(file, done)
        fetch(file, came)


class _Utterance:
    """An utterance under way: its audio, the decode running beside the connection, what the client was told. One decode
    runs at a time while audio keeps coming: the words so far whenever enough of it has come; in a lull at once, as the
    final would have them, which are the final unless the user speaks on."""

    def __init__(self, ws, spoken: recognizer.Spoken):
        self.ws, self.spoken = ws, spoken
        self.n = 0                                # the last decode begun
        self.running: asyncio.Task | None = None  # what it gives is still wanted
        self.lulled, self.whole, self.shown = False, "", ""       # whole: the words heard out in this lull
        self.over = False                         # nothing more is told but the final

    @classmethod
    async def begin(cls, ws, model: recognizer.Qwen3ASR, start: dict) -> _Utterance:
        context = start.get("context") or recognizer.context(start.get("hotwords") or ())
        return cls(ws, await asyncio.to_thread(recognizer.Spoken, model, context, start.get("language", "Chinese")))

    async def add(self, pcm: bytes) -> None:
        self.spoken.add(pcm)
        if self.running is not None and self.running.done():
            await self._ended()
        if self.running is None and not self.lulled and self.spoken.due():
            self._decode(False)

    async def lull(self, lull: bool) -> None:
        """The user fell silent: the words so far are heard out at once. Or they spoke on: what was heard out is not
        all."""
        self.lulled, self.whole = lull, ""
        if self.running is not None:
            self.spoken.cancel(self.n)
            await asyncio.wait({self.running})
            self.running.exception()              # a failed one is no news now
            self.running = None
        if lull:
            self._decode(True)

    async def last(self) -> str:
        """The speaker is done: the final."""
        self.over = True
        if not self.lulled:                       # cut short: by the client, at the longest, or by the microphone's end
            await self.lull(True)
        if self.running is not None:
            await self._ended()
        return self.whole

    def _decode(self, final: bool) -> None:
        self.n += 1
        self.running = asyncio.create_task(self._told(final, self.n))

    async def _ended(self) -> None:
        running, self.running = self.running, None
        await running

    async def _told(self, final: bool, n: int) -> None:
        """One decode, its words told to the client."""
        try:
            text = await asyncio.to_thread(self.spoken.decode, final, n)
        except recognizer.Cancelled:
            return
        if final:
            self.whole = text
        if not self.over and (final or text and text != self.shown):
            self.shown = text
            await _say(self.ws, "lull" if final else "partial", text=text)


async def _say(ws, kind: str, **fields) -> None:
    await ws.send(json.dumps({"type": kind, **fields}, ensure_ascii=False))


async def _spoken(ws, model: recognizer.Qwen3ASR, start: dict) -> None:
    """One utterance, its end told by the client: start, audio, finish."""
    utt = await _Utterance.begin(ws, model, start)
    await _say(ws, "ready")
    async for msg in ws:
        if isinstance(msg, bytes):
            await utt.add(msg)
        elif json.loads(msg).get("type") == "finish":
            await _say(ws, "final", text=await utt.last())
            return


async def _microphone(ws, start: dict, model: recognizer.Qwen3ASR | None, listener: Listener) -> None:
    """An open microphone: every turn heard in it, until the client says it has ended."""
    if model is not None:                        # the context read now: the first turn does not wait for it
        await _Utterance.begin(ws, model, start)
    turns, utt = Turns(lambda: LocalEndpointer(listener)), None
    channels = int(start.get("channels", 1))     # kalino-hear takes what the computer plays (the right of two) out of
    await _say(ws, "ready", turns=True)          # the microphone; this hears that as it is

    async def failed(e: Exception) -> None:      # this turn is lost, the microphone goes on
        nonlocal utt
        utt = None
        await _say(ws, "error", message=f"{type(e).__name__}: {e}")

    async for msg in ws:
        ending = not isinstance(msg, bytes) and json.loads(msg).get("type") == "finish"
        if not ending and not isinstance(msg, bytes):
            continue
        if channels > 1 and not ending:
            msg = np.frombuffer(msg, "<i2")[::channels].tobytes()
        step = Brought(over=turns.end()) if ending else await asyncio.to_thread(turns.feed, msg)
        if step.began is not None:
            await _say(ws, "began", at=step.began.at, now=step.began.now)
        try:
            if step.began is not None and model is not None:
                utt = await _Utterance.begin(ws, model, start)
                await utt.add(step.began.audio)
            elif utt is not None and not ending:
                await utt.add(msg)
            if utt is not None and step.lull is not None:
                await utt.lull(step.lull)
        except Exception as e:                   # noqa: BLE001 (said)
            await failed(e)
        if (over := step.over) is not None and (utt is not None or model is None):
            await _say(ws, "over", at=over.at, now=over.now, speech_end=over.speech_end, endpointed=over.endpointed,
                       windows=over.windows)
            try:                                 # turns alone: no words
                await _say(ws, "final", text=await utt.last() if utt is not None else "")
                utt = None
            except Exception as e:               # noqa: BLE001 (said)
                await failed(e)
        if ending:
            return


async def _judge(ws, listener: Listener) -> None:
    """The two questions alone, answered of the windows as they come."""
    judge, audio = LocalEndpointer(listener), bytearray()
    await _say(ws, "ready")
    async for msg in ws:
        if isinstance(msg, bytes):
            audio += msg
            await _say(ws, "speech", p=judge.speech(msg))
        elif json.loads(msg).get("type") == "done":
            await _say(ws, "done", p=judge.done(bytes(audio)))
        else:
            judge, audio = LocalEndpointer(listener), bytearray()
            await _say(ws, "ready")


async def _serve(host: str, port: int, model: recognizer.Qwen3ASR | None, listener: Listener) -> None:
    async def client(ws) -> None:
        start = json.loads(await ws.recv())
        if start.get("type") == "judge":
            await _judge(ws, listener)
        elif start.get("type") != "start":
            await _say(ws, "error", message=f"expected start, got {start.get('type')}")
        elif start.get("turns"):
            await _microphone(ws, start, model, listener)
        elif model is None:
            raise RuntimeError("this gateway hears turns alone, no words")
        else:
            await _spoken(ws, model, start)

    async def handler(ws) -> None:
        try:
            await client(ws)
        except websockets.ConnectionClosed:
            pass
        except Exception as e:                   # noqa: BLE001 (the client is told, the gateway goes on)
            try:
                await _say(ws, "error", message=f"{type(e).__name__}: {e}")
            except websockets.ConnectionClosed:
                pass

    async with websockets.serve(handler, host, port, max_size=None):
        await asyncio.Future()


def _main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="python -m kalino.voice.gateway", description=__doc__.split("\n\n")[0])
    ap.add_argument("what", nargs="?", choices=("serve", "fetch"), default="serve")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=GATEWAY_PORT)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--turns-only", action="store_true")
    args = ap.parse_args(argv)
    own.follow_parent()                          # started by kalino start: gone with it
    try:
        fetch_models(args.turns_only)
        if args.what == "fetch":
            return 0
        listener = Listener.load()
        model = None if args.turns_only else recognizer.Qwen3ASR(args.threads)
        print(("The turns of a microphone, without speech recognition," if model is None else
               f"Speech recognition (Qwen3-ASR-0.6B, {args.threads} CPU threads)")
              + f" on ws://{args.host}:{args.port}/ws", flush=True)
        asyncio.run(_serve(args.host, args.port, model, listener))
    except KeyboardInterrupt:
        return 130
    except Exception as e:                       # noqa: BLE001 (the last line of its log says why it ended)
        print(f"kalino-hear: {type(e).__name__}: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(_main())
