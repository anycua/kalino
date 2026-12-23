"""Open microphone: has the user finished? A listener hears the audio as it is recorded, 160 ms at a time.

Every window it is asked whether someone is speaking now. Once a pause has lasted NEED windows it is also asked, of
all the audio so far, whether the speaker has finished their turn; the turn ends when it says so (THETA), or after
HOLD quiet windows whatever it says. These are the J48 numbers, measured on 600 synthesized and 100 recorded
requests: asking after the pause cut speakers off about half as often as waiting out the same silence on the
recordings. `Endpointer` keeps that rule; a subclass answers the two questions. By default open models on this machine
answer them (Silero VAD and Smart Turn: crates/voice, or kalino.voice.listen in Python); `JevEndpointer` asks
Jev-Tiny, served by Flide (System One API). Jev-Tiny's weights are CC BY-NC-SA 4.0: not for commercial use.
"""
from __future__ import annotations

import base64
import io
import json
import time
import urllib.request
import uuid
import wave

SR = 16000
WINDOW = 2560          # samples: 160 ms
QUIET = 0.35           # a window whose speech probability is below this is silence
LULL = 2               # quiet windows that make a lull (0.32 s): the user may have finished (turns)
NEED = 3               # quiet windows before asking whether the turn is over (0.48 s)
PAUSE = 6              # the same with Silero, whose answer drops at once (0.96 s; kalino.voice.listen says why)
THETA = 0.5
HOLD = 9               # quiet windows that end the turn whatever the model says (1.44 s)
SPEECH = {"speech": {"type": "noul", "instructions": "Is human speech active now?",
                     "criteria": {"true": "Human speech is active now.", "false": "No human speech is active now."}}}
DONE = {"done": {"type": "noul",
                 "instructions": "Has the speaker finished their current conversational turn by the end of this audio?",
                 "criteria": {"true": "The speaker has finished their turn.",
                              "false": "The speaker has not finished their turn."}}}


def _wav(pcm: bytes) -> str:
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes(pcm)
    return base64.b64encode(buf.getvalue()).decode("ascii")


class Endpointer:
    """Feed it the audio as it is recorded; it says when the turn is over. Keeps a log of every window.
    A subclass answers `speech` (the probability that someone is speaking in this window) and `done` (the
    probability that the speaker has finished their turn, from all the audio so far)."""

    def __init__(self, need: int = NEED, theta: float = THETA, hold: int = HOLD):
        self.need, self.theta, self.hold = need, theta, hold
        self.audio = bytearray()
        self.done_to = 0               # bytes already judged, a whole number of windows
        self.run = 0
        self.armed = False
        self.log: list[dict] = []      # per window: end (s), speech, done (or None), ms

    def speech(self, window: bytes) -> float:
        raise NotImplementedError

    def done(self, audio: bytes) -> float:
        raise NotImplementedError

    @property
    def lull(self) -> bool:
        """Whether the last windows were quiet, LULL of them or more, after speech."""
        return self.run >= LULL

    def feed(self, pcm: bytes) -> bool:
        """Little-endian 16-bit samples recorded since the last call; True once the turn is over."""
        self.audio += pcm
        while len(self.audio) - self.done_to >= 2 * WINDOW:
            self.done_to += 2 * WINDOW
            if self._window():
                return True
        return False

    def _window(self) -> bool:
        t0 = time.perf_counter()
        speech = self.speech(bytes(self.audio[self.done_to - 2 * WINDOW:self.done_to]))
        if speech >= QUIET:
            self.armed = True
        self.run = self.run + 1 if self.armed and speech < QUIET else 0
        done = None
        over = False
        if self.armed and self.run >= self.need:
            if self.run >= self.hold:
                over = True
            else:
                done = self.done(bytes(self.audio[:self.done_to]))
                over = done >= self.theta
        self.log.append({"t": round(self.done_to / 2 / SR, 3), "speech": round(speech, 4),
                         "done": None if done is None else round(done, 4),
                         "ms": round((time.perf_counter() - t0) * 1000, 1)})
        return over


class JevEndpointer(Endpointer):
    """The two questions put to Jev-Tiny over Flide's System One API: whether someone is speaking, on a live stream
    that keeps its own state, and whether the turn is over, of all the audio so far."""

    def __init__(self, url: str, key: str = "", need: int = NEED, theta: float = THETA, hold: int = HOLD,
                 timeout: float = 10.0):
        super().__init__(need, theta, hold)
        self.url = url.rstrip("/") + "/v1/systemone"
        self.key, self.timeout = key, timeout
        self.stream = f"osd-{uuid.uuid4().hex}"

    def _ask(self, body: dict) -> dict:
        req = urllib.request.Request(self.url, data=json.dumps(body).encode(),
                                     headers={"Content-Type": "application/json",
                                              **({"Authorization": f"Bearer {self.key}"} if self.key else {})})
        with urllib.request.urlopen(req, timeout=self.timeout) as r:
            return json.loads(r.read())

    def speech(self, window: bytes) -> float:
        reply = self._ask({"audio": [_wav(window)], "questions": SPEECH, "streaming": True, "stream_id": self.stream})
        return float(reply["stream"]["steps"][0]["answer"]["noul"])

    def done(self, audio: bytes) -> float:
        return float(self._ask({"audio": [_wav(audio)], "questions": DONE})["answers"]["done"]["noul"])
