"""Speech recognition on this machine's CPU: Qwen3-ASR-0.6B (Apache-2.0) as sherpa-onnx exports it, run through ONNX
Runtime, behind a gateway that speaks QVoice's protocol, so `kalino live --qvoice ws://127.0.0.1:8895/ws` hears
with it. The weights come from Hugging Face at a pinned revision into its usual cache and are checked by SHA-256.

An utterance is decoded again whenever STEP seconds of new audio have come and the last decode is done; each decode
gives a partial, and the one after the speaker has finished gives the final. Three things keep a decode cheap:
- The convolutional front end works on BLOCK-frame (1 s) blocks of the log-mel features, each on its own, so a
  block whose frames are final is computed once. Whisper's features are floored at the loudest frame less 80 dB; a
  block is computed again when a louder frame moves the floor across one of its values.
- The prompt before the audio (the system text with the context, the user's turn header) is prefilled once per
  context and its keys and values are copied into each utterance.
- The last decode's tokens go in as a draft after the prompt: one decoder pass scores them all, the tokens it agrees
  with are kept, and greedy decoding goes on from the first one it does not. Speech that goes on mostly extends the
  transcript, so the final is mostly checked rather than generated token by token.
The audio encoder attends within 8 s windows and the decoder reads the audio through it, so the encoder and the
prefill of the audio tokens run again at each decode. A decode still running when the speaker finishes is
abandoned (ONNX Runtime's terminate flag) and the final starts at once.

Two things keep the words steady and right:
- Past UNFIXED seconds of audio a partial keeps the last one's tokens but its last ROLLBACK, as Qwen3-ASR's own
  streaming does, so the start of a long utterance stops changing. The final reads the whole utterance afresh.
- A context of the form HOTWORDS + "Preview, Downloads" (`context`) names words the speaker may say. The model reads it in its
  prompt, and the final is rescored with it: where a hotword's first token comes within HOT_MARGIN logits of the
  token written, the transcript with the hotword there is scored against the transcript as written, and wins by
  HOT_BONUS.

    python -m kalino hear [--port 8895] [--threads 4]

Protocol (QVoice's): the client sends {"type": "start", "context": text, "language": "Chinese"} and gets
{"type": "ready"}; then 16 kHz mono 16-bit audio as binary messages, and {"type": "finish"} when the speaker is done.
The gateway sends {"type": "partial", "text"} as the words come and {"type": "final", "text"} after "finish";
{"type": "error", "message"} if something went wrong.
"""
from __future__ import annotations

import asyncio
import json
import re
import threading
import unicodedata
from collections.abc import Iterable
from pathlib import Path

import numpy as np
import onnxruntime as ort
import websockets
from tokenizers import Regex, Tokenizer, decoders, models, pre_tokenizers

from ..base import lang
from .endpoint import SR
from .listen import HOP, N_FFT, cached, fetch, mel_filters, mel_frames

ASR_REPO = "csukuangfj2/sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25"
ASR_REVISION = "68818b2313fe77bd06f6a7c5068ff3ef59d02b8a"
ASR_FILES = {
    "conv_frontend.onnx": "d22dc4423e0940e49884e903d2ea2f7e5567c14fc1aed97e4e26d6b8f208ef9e",
    "encoder.int8.onnx": "60748d3e6744a57c9c91e1b17424a6c2990567e8adceb0783940c03ed98fa9d9",
    "decoder.int8.onnx": "4f6885be5959ae26af3089d38ee7972c5fafbeeb1cf8d5e76eab6d8b61ca5771",
    "tokenizer/vocab.json": "ca10d7e9fb3ed18575dd1e277a2579c16d108e32f27439684afa0e10b1440910",
    "tokenizer/merges.txt": "8831e4f1a044471340f7c0a83d7bd71306a5b867e95fd870f74d0c5308a904d5",
}
BINS = 128                 # mel bins
BLOCK = 100                # log-mel frames per block of the convolutional front end (1 s)
STEP = 0.4                 # seconds of new audio before the next partial decode
FIRST = 0.5                # no decode before this much audio
UNFIXED = 4.0              # past this much audio a partial keeps the last one's tokens but its last ROLLBACK
ROLLBACK = 5
CONTEXT_LANGUAGE = "zh"    # the context the recognizer was measured with is written in it (QVoice's, read the same way)
HOTWORDS = lang.called("Hotwords: ", CONTEXT_LANGUAGE)   # a context that starts so names words the speaker may say
_COMMAS = re.escape(lang.marks("comma", "list comma"))
_COLONS = lang.marks("colon")
HOT_MARGIN = 5.0           # a hotword is tried where its first token is within this many logits of the token written
HOT_BONUS = 3.0            # the log-probability a transcript with a hotword put in is given
ECHO = 4                   # this many hotwords in a row, in the context's order, are the context recited
HOT_LIMIT = 32             # a context names at most this many words (111 hard takes, final rescored: 94 exact with 8
                           # to 32 words, 88 with 56)
GATEWAY_PORT = 8895
IM_START, IM_END, EOT = 151644, 151645, 151643
AUDIO_START, AUDIO_END, AUDIO_PAD, ASR_TEXT = 151669, 151670, 151676, 151704
SPLIT = (r"(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+"
         r"|\s+(?!\S)|\s+")  # Qwen's pre-tokenizer


class Cancelled(Exception):
    """A decode was abandoned because the speaker finished while it ran."""


def context(words: Iterable[str]) -> str:
    """The context that names these words to the recognizer, the first HOT_LIMIT of them; empty for none."""
    words = list(dict.fromkeys(w.strip() for w in words if w.strip()))[:HOT_LIMIT]
    return HOTWORDS + ", ".join(words) if words else ""


def hotwords(context: str) -> list[str]:
    """The words a context of `context`'s form names; none for any other context."""
    if not context.startswith(HOTWORDS):
        return []
    return [w.strip() for w in re.split(rf"[{_COMMAS}]", context[len(HOTWORDS):]) if w.strip()]


def recited(text: str, words: list[str]) -> list[tuple[int, int]]:
    """Where the text recites its context, as (start, end) spans to cut: runs of ECHO or more of the hotwords back to
    back in the context's order (a sentence rarely names four of them in just that order; a recitation always does),
    found as QVoice's gateway finds them. A run's first word stays (it is usually said, and the model latched onto
    the list after it); a run behind the HOTWORDS label goes whole, label and all."""
    if len(words) < ECHO:
        return []
    index = {w: i for i, w in enumerate(words)}
    alt = re.compile("|".join(re.escape(w) for w in sorted(words, key=len, reverse=True)))
    sep = re.compile(rf"[\s{_COMMAS}]*")
    found = [(m.start(), m.end(), index[m.group()]) for m in alt.finditer(text)]
    label = HOTWORDS.rstrip(_COLONS)
    spans, i = [], 0
    while i < len(found):
        j = i
        while j + 1 < len(found) and found[j + 1][2] == found[j][2] + 1 \
                and sep.fullmatch(text[found[j][1]:found[j + 1][0]]):
            j += 1
        if j - i + 1 >= ECHO:
            head = text.rfind(label, 0, found[i][0])
            whole = head >= 0 and re.fullmatch(rf"[{re.escape(_COLONS)}\s]*", text[head + len(label):found[i][0]])
            spans.append((head if whole else found[i][1], sep.match(text, found[j][1]).end()))
        i = j + 1
    return spans


def unrecited(text: str, words: list[str]) -> str:
    """The text without its recitations of the context."""
    for a, b in reversed(recited(text, words)):
        text = text[:a] + text[b:]
    return re.sub(r" {2,}", " ", text).strip()


def sounds(text: str) -> int:
    """About how many syllables the text is said in: one for each Han character or digit, one for each vowel group of
    a word in Latin letters (a short all-capital word is said letter by letter)."""
    n = 0
    for w in re.findall(r"[A-Za-z]+|[0-9]|[\u3400-\u9fff]", text):
        if w.isascii() and w.isalpha():
            n += len(w) if w.isupper() and len(w) <= 5 else max(1, len(re.findall(r"[aeiouy]+", w.lower())))
        else:
            n += 1
    return n


def _letters(text: str) -> str:
    """The letters and digits of the text, lower-cased: what two transcripts that differ in spacing and punctuation
    alone have in common."""
    return "".join(c for c in text.lower() if unicodedata.category(c)[0] in "LN")


def _total(row: np.ndarray) -> float:
    top = float(row.max())
    return top + float(np.log(np.exp(row - top).sum()))


def _logp(row: np.ndarray, token: int) -> float:
    """The log-probability of `token` under a row of logits."""
    return float(row[token]) - _total(row)


def _ended(row: np.ndarray) -> float:
    """The log-probability that the transcript ends here."""
    return float(np.logaddexp(row[IM_END], row[EOT])) - _total(row)


def conv_tokens(frames: int) -> int:
    """Audio tokens the front end makes of this many frames: 13 per whole block, fewer for the rest."""
    def after(n: int) -> int:
        for _ in range(3):
            n = (n - 1) // 2 + 1
        return n
    whole, rest = divmod(frames, BLOCK)
    return whole * after(BLOCK) + (after(rest) if rest else 0)


def final_blocks(samples: int) -> int:
    """How many whole blocks of frames no later audio changes: a block's last frame reads N_FFT // 2 samples past its
    centre."""
    last = (BLOCK - 1) * HOP + N_FFT // 2
    return 0 if samples < last else (samples - last) // (BLOCK * HOP) + 1


def downloaded() -> bool:
    """Whether the model's files are on this machine already (download() fetches nothing then)."""
    return all(cached((ASR_REPO, ASR_REVISION, name, sha)) for name, sha in ASR_FILES.items())


def download() -> dict[str, Path]:
    """The model's files, fetched once into the Hugging Face cache (the pinned revision, each checked by SHA-256)."""
    return {name: fetch((ASR_REPO, ASR_REVISION, name, sha)) for name, sha in ASR_FILES.items()}


class Qwen3ASR:
    """The model, loaded once and shared by every utterance (ONNX Runtime sessions take concurrent runs)."""

    def __init__(self, threads: int = 4):
        paths = download()

        def session(name: str) -> ort.InferenceSession:
            so = ort.SessionOptions()
            so.intra_op_num_threads = threads
            so.inter_op_num_threads = 1
            so.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
            # No memory arena: it keeps what decoding once took, 1.81 G after 12 utterances where 1.39 G is left
            # without it (peak 1.80 against 1.58 G), for about 13 ms more an utterance (0.48 against 0.50 s): a 16G
            # Mac with its apps open is short of the difference. Prepacked weights stay: without them 200 M less, but
            # decoding a quarter slower.
            so.enable_cpu_mem_arena = False
            so.enable_mem_pattern = False
            return ort.InferenceSession(str(paths[name]), sess_options=so, providers=["CPUExecutionProvider"])

        self.conv = session("conv_frontend.onnx")
        self.encoder = session("encoder.int8.onnx")
        self.decoder = session("decoder.int8.onnx")
        self.outputs = [o.name for o in self.decoder.get_outputs()]
        self.layers = sum(i.name.startswith("cache_key_") for i in self.decoder.get_inputs())
        cache = next(i for i in self.decoder.get_inputs() if i.name == "cache_key_0")
        self.kv_shape = tuple(cache.shape[2:])                  # (kv heads, head dim)
        tok = Tokenizer(models.BPE.from_file(str(paths["tokenizer/vocab.json"]), str(paths["tokenizer/merges.txt"])))
        tok.pre_tokenizer = pre_tokenizers.Sequence([
            pre_tokenizers.Split(Regex(SPLIT), behavior="isolated", invert=False),
            pre_tokenizers.ByteLevel(add_prefix_space=False, use_regex=False)])
        tok.decoder = decoders.ByteLevel()
        self.tok = tok
        self.filters = mel_filters(BINS)
        self.nothing = np.zeros((1, 1, 1024), dtype=np.float32)      # audio for a decoder pass without audio tokens
        self._prompts: dict[str, tuple[int, list[np.ndarray]]] = {}
        self._lock = threading.Lock()

    def ids(self, text: str) -> list[int]:
        return self.tok.encode(text, add_special_tokens=False).ids

    def text(self, ids: list[int]) -> str:
        return self.tok.decode(ids, skip_special_tokens=True).rstrip("�").strip()

    def whole(self, ids: list[int], n: int) -> int:
        """The length of the longest prefix of ids, n tokens at most, that does not end inside a character."""
        n = max(0, min(n, len(ids)))
        while n and self.tok.decode(ids[:n], skip_special_tokens=True).endswith("�"):
            n -= 1
        return n

    def spellings(self, words: Iterable[str]) -> list[tuple[str, list[int]]]:
        """Each word with its tokens as the model may write it: as it is, and after a space when it starts with a Latin
        letter or a digit."""
        out: list[tuple[str, list[int]]] = []
        for w in words:
            for v in [w] + ([" " + w] if w[0].isascii() and w[0].isalnum() else []):
                ids = self.ids(v)
                if ids and all(ids != x for _, x in out):
                    out.append((w, ids))
        return out

    def kv(self, rows: int) -> list[np.ndarray]:
        return [np.zeros((1, rows, *self.kv_shape), dtype=np.float32) for _ in range(2 * self.layers)]

    def run(self, ids: list[int], audio: np.ndarray, kv: list[np.ndarray], pos: int,
            ro: ort.RunOptions | None = None) -> np.ndarray:
        """One decoder pass over `ids` at positions pos..; writes their keys and values into `kv` (which must have room)
        and returns the logits, one row per id."""
        n = len(ids)
        feed = {"input_ids": np.asarray([ids], dtype=np.int64), "audio_features": audio,
                "attention_mask": np.ones((1, n), dtype=np.int64),
                "cache_position": np.arange(pos, pos + n, dtype=np.int64)}
        keep = max(1, pos)                     # the graph reads rows before cache_position[0] (at least one)
        for i in range(self.layers):
            feed[f"cache_key_{i}"] = kv[2 * i][:, :keep]
            feed[f"cache_value_{i}"] = kv[2 * i + 1][:, :keep]
        out = dict(zip(self.outputs, self.decoder.run(self.outputs, feed, run_options=ro)))
        for i in range(self.layers):
            kv[2 * i][:, pos:pos + n] = out[f"key_delta_{i}"]
            kv[2 * i + 1][:, pos:pos + n] = out[f"value_delta_{i}"]
        return out["logits"][0]

    def prompt(self, context: str) -> tuple[int, list[np.ndarray]]:
        """The prompt up to the first audio token for this context, prefilled: its length and its keys and values."""
        with self._lock:
            got = self._prompts.get(context)
        if got is None:
            ids = ([IM_START] + self.ids("system\n" + context) + [IM_END] + self.ids("\n") + [IM_START]
                   + self.ids("user\n") + [AUDIO_START])
            kv = self.kv(len(ids))
            self.run(ids, self.nothing, kv, 0)
            got = (len(ids), kv)
            with self._lock:
                if len(self._prompts) >= 8:
                    self._prompts.pop(next(iter(self._prompts)))
                self._prompts[context] = got
        return got


class Spoken:
    """One turn's audio and what has been decoded of it. `add` may be called while a decode runs (on another
    thread); a decode reads the audio as it stood when it began."""

    def __init__(self, model: Qwen3ASR, context: str = "", language: str = "Chinese"):
        self.model = model
        self.pcm = bytearray()
        self.lock = threading.Lock()
        self.prompt_len, prefix = model.prompt(context)
        self.kv = model.kv(self.prompt_len + 256)
        for mine, theirs in zip(self.kv, prefix):
            mine[:, :self.prompt_len] = theirs
        self.answer = ([AUDIO_END, IM_END] + model.ids("\n") + [IM_START] + model.ids("assistant\n")
                       + (model.ids(f"language {language}") + [ASR_TEXT] if language else []))
        self.raw: list[np.ndarray] = []          # each final block's log-mel before the floor, (BINS, BLOCK)
        self.convs: list[tuple[float, np.ndarray]] = []      # each final block's front-end output and its floor
        self.draft: list[int] = []
        self.decoded = 0                          # samples the last decode began with
        self.words = hotwords(context)
        self.hot = model.spellings(self.words)
        self._ro = ort.RunOptions()

    def add(self, pcm: bytes) -> None:
        with self.lock:
            self.pcm += pcm

    def samples(self) -> int:
        with self.lock:
            return len(self.pcm) // 2

    def due(self) -> bool:
        """Whether a partial decode would see enough new audio."""
        n = self.samples()
        return n >= FIRST * SR and n - self.decoded >= STEP * SR

    def cancel(self) -> None:
        self._ro.terminate = True

    def _audio(self, x: np.ndarray, ro: ort.RunOptions) -> np.ndarray:
        """The encoder's output for audio x, (1, tokens, 1024)."""
        m = self.model
        for c in range(len(self.raw), final_blocks(len(x))):
            self.raw.append(mel_frames(x, m.filters, c * BLOCK, (c + 1) * BLOCK))
        whole = len(self.raw) * BLOCK
        frames = len(x) // HOP
        tail = mel_frames(x, m.filters, whole, frames) if frames > whole else np.zeros((BINS, 0))
        top = max([r.max() for r in self.raw] + ([tail.max()] if tail.size else []))
        floor = top - 8.0

        def front(raw: np.ndarray) -> np.ndarray:
            feats = ((np.maximum(raw, floor) + 4.0) / 4.0).T.astype(np.float32)[None]
            out = m.conv.run(["conv_output"], {"input_features": feats}, run_options=ro)[0][0]
            return out[:conv_tokens(raw.shape[1])]

        parts = []
        for c, raw in enumerate(self.raw):
            if c < len(self.convs):
                was, out = self.convs[c]
                if was != floor and raw.min() < max(was, floor):
                    out = front(raw)
                self.convs[c] = (floor, out)
            else:
                self.convs.append((floor, front(raw)))
            parts.append(self.convs[c][1])
        if tail.size:
            parts.append(front(tail))
        tokens = np.concatenate(parts)[None]
        mask = np.ones(tokens.shape[:2], dtype=np.bool_)
        return m.encoder.run(["audio_features"], {"input_features": tokens, "feature_attention_mask": mask},
                             run_options=ro)[0]

    def decode(self, final: bool = False) -> str:
        """Decode the audio so far; the text. Raises Cancelled if `cancel` was called while a partial decode ran."""
        m = self.model
        ro = ort.RunOptions() if final else self._ro
        if final:
            self._ro.terminate = True             # a partial still running stops
        with self.lock:
            pcm = bytes(self.pcm)
        x = np.frombuffer(pcm, dtype=np.int16).astype(np.float32) / 32768.0
        self.decoded = len(x)
        if len(x) < N_FFT:
            return m.text(self.draft) if final else ""
        try:
            audio = self._audio(x, ro)
            most = 16 + int(12 * len(x) / SR)
            ids = [AUDIO_PAD] * audio.shape[1] + self.answer
            start = self.prompt_len
            at = start + len(ids)                  # the position of the transcript's first token
            self._room(at + max(len(self.draft), most) + 8, start)
            draft = self.draft[:most]
            fixed = 0 if final or len(x) < UNFIXED * SR else m.whole(draft, len(draft) - ROLLBACK)
            logits = m.run(ids + draft, audio, self.kv, start, ro)
            rows = list(logits[len(ids) - 1:])     # rows[k] scores the transcript's token k
            kept = fixed
            while kept < len(draft) and int(np.argmax(rows[kept])) == draft[kept]:
                kept += 1
            out, rows = draft[:kept], rows[:kept + 1]
            nxt = int(np.argmax(rows[-1]))
            while nxt not in (IM_END, EOT) and len(out) < most and not recited(m.text(out), self.words):
                out.append(nxt)
                rows.append(m.run([nxt], m.nothing, self.kv, at + len(out) - 1, ro)[-1])
                nxt = int(np.argmax(rows[-1]))
            text = m.text(out)
            cut = recited(text, self.words)
            if cut:                                # the context recited: the tokens before it stay, the rest goes
                kept = len(out)
                while kept and len(m.text(out[:kept])) > cut[0][0]:
                    kept -= 1
                tail = text[cut[-1][1]:] if final else ""
                out, rows = out[:kept], rows[:kept + 1]
            if final and self.hot:
                out = self._hotwords(out, rows, at, ro)
            text = unrecited(m.text(out) + tail, self.words) if cut else m.text(out)
        except Exception as e:
            if ro.terminate:
                raise Cancelled() from e
            raise
        self.draft = out
        return text

    def _hotwords(self, out: list[int], rows: list[np.ndarray], at: int, ro: ort.RunOptions) -> list[int]:
        """The transcript with hotwords put in where the model nearly wrote them. Where a hotword's first token is
        within HOT_MARGIN logits of token k, the transcript with the hotword at k, in place of the tokens from k said in
        as many syllables (or a token more or fewer), is scored against the transcript as it stands, each whole and
        ended. The one with the hotword gets HOT_BONUS, unless the tokens it replaces hold a hotword too (Safari for
        Finder: then the model alone decides). Positions are taken right to left, so the keys and values before each
        one are still those of the transcript."""
        m = self.model
        known = {_letters(w) for w, _ in self.hot}
        tried: dict[int, list[tuple[str, list[int]]]] = {}
        for k in range(len(out)):
            for word, h in self.hot:
                if out[k:k + len(h)] != h and rows[k][h[0]] >= rows[k][out[k]] - HOT_MARGIN:
                    tried.setdefault(k, []).append((word, h))
        for k in sorted(tried, reverse=True):
            written = _letters(m.text(out))
            alts: list[tuple[list[int], float]] = []
            for word, h in tried[k]:
                n = sounds(word)
                end = next((j for j in range(k + 1, len(out) + 1) if sounds(m.text(out[k:j])) >= n), len(out))
                for j in sorted({end - 1, end, end + 1}):
                    alt = out[:k] + h + out[j:]
                    if k < j <= len(out) and all(alt != a for a, _ in alts) and _letters(m.text(alt)) != written:
                        replaced = _letters(m.text(out[k:j]))
                        alts.append((alt, 0.0 if any(w in replaced for w in known) else HOT_BONUS))
            if not alts:
                continue
            best, chosen = self._score(rows[k], out[k:], at + k, ro), None
            for alt, bonus in alts:
                score = self._score(rows[k], alt[k:], at + k, ro) + bonus
                if score > best:
                    best, chosen = score, alt
            if chosen is not None:
                out = chosen
        return out

    def _score(self, first: np.ndarray, seq: list[int], pos: int, ro: ort.RunOptions) -> float:
        """The log-probability of `seq` written from position `pos` on and then ended; `first` is the row of logits
        that scores its first token."""
        self._room(pos + len(seq), pos)
        r = self.model.run(seq, self.model.nothing, self.kv, pos, ro)
        return _logp(first, seq[0]) + sum(_logp(r[i], seq[i + 1]) for i in range(len(seq) - 1)) + _ended(r[-1])

    def _room(self, rows: int, keep: int) -> None:
        """Make the keys and values hold `rows` positions, keeping the first `keep`."""
        if rows > self.kv[0].shape[1]:
            grown = self.model.kv(rows + 256)
            for new, old in zip(grown, self.kv):
                new[:, :keep] = old[:, :keep]
            self.kv = grown


async def _session(ws, model: Qwen3ASR) -> None:
    start = json.loads(await ws.recv())
    if start.get("type") != "start":
        await ws.send(json.dumps({"type": "error", "message": f"expected start, got {start.get('type')}"}))
        return
    utt = await asyncio.to_thread(Spoken, model, start.get("context", ""), start.get("language", "Chinese"))
    await ws.send(json.dumps({"type": "ready"}))
    shown = ""
    busy: asyncio.Task | None = None

    async def partial() -> None:
        nonlocal shown
        try:
            text = await asyncio.to_thread(utt.decode)
        except Cancelled:
            return
        if text and text != shown:
            shown = text
            await ws.send(json.dumps({"type": "partial", "text": text}, ensure_ascii=False))

    async for msg in ws:
        if isinstance(msg, bytes):
            utt.add(msg)
            if (busy is None or busy.done()) and utt.due():
                busy = asyncio.create_task(partial())
            continue
        if json.loads(msg).get("type") == "finish":
            if busy is not None and not busy.done():
                utt.cancel()
                await busy
            text = await asyncio.to_thread(utt.decode, True)
            await ws.send(json.dumps({"type": "final", "text": text}, ensure_ascii=False))
            return


async def _serve(host: str, port: int, model: Qwen3ASR, ready: asyncio.Event | None) -> None:
    async def handler(ws) -> None:
        try:
            await _session(ws, model)
        except websockets.ConnectionClosed:
            pass
        except Exception as e:                # noqa: BLE001 (the client is told, the gateway goes on)
            try:
                await ws.send(json.dumps({"type": "error", "message": f"{type(e).__name__}: {e}"}))
            except websockets.ConnectionClosed:
                pass

    async with websockets.serve(handler, host, port, max_size=None):
        if ready is not None:
            ready.set()
        await asyncio.Future()


def serve_gateway(host: str = "127.0.0.1", port: int = GATEWAY_PORT, threads: int = 4) -> None:
    """Load the model and answer QVoice's protocol at ws://host:port (any path) until stopped."""
    model = Qwen3ASR(threads)
    print(f"Speech recognition (Qwen3-ASR-0.6B, {threads} CPU threads) on ws://{host}:{port}/ws", flush=True)
    asyncio.run(_serve(host, port, model, None))
