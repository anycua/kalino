"""The parts of a screenshot that changed since the screen the model was last shown, on the grid the model reads
pictures in, each cut out as a picture of its own (the planner's delta frames, see planner/vlm.py).

Qwen's vision encoder turns each 32x32 square of a picture into one token, so a whole 1920x1080 screenshot costs
about 2040 tokens of prefill at every step, though an action usually changes a small part of the screen. A delta
frame sends the changed parts alone, each with a margin of one square around it and cut no smaller than the
processor's least picture (256x256 pixels; a smaller one would be enlarged), and the model reads them against the
screen it was last shown. When the parts cover more than a given share of the screen, the whole picture goes.

A square has changed when any of its pixels differs at all. The screen the model was last shown is kept as the
pixels it was sent: the whole picture as decoded, the parts cut losslessly (PNG) from the same. A part of the screen
that stayed as it was reads back the same, for a PNG, and for a JPEG as the agent writes it (no chroma subsampling,
so every 8x8 block is coded on its own and the same block decodes to the same pixels).
"""
from __future__ import annotations

import base64
import io
import struct
from dataclasses import dataclass
from pathlib import Path

import numpy as np
from PIL import Image

TILE = 32        # the square of pixels one token covers (16-pixel patches, merged 2x2)
MIN_SIDE = 256   # the processor enlarges a picture of fewer than 256x256 pixels: no part is cut smaller
MOST_PARTS = 6   # a change scattered over more parts than this goes as the whole picture


def data_url(obs) -> str:
    """An observation's picture as a data URL, its type told by the file's suffix (.jpg for JPEG, else PNG)."""
    if not obs.image:
        raise RuntimeError(f"observation {obs.obs_id} carries no screen picture")
    path = Path(obs.image)
    kind = "jpeg" if path.suffix.lower() in (".jpg", ".jpeg") else "png"
    return f"data:image/{kind};base64," + base64.b64encode(path.read_bytes()).decode()


def picture_size(data: bytes) -> tuple[int, int]:
    """Width and height of a PNG or a JPEG, from its header."""
    if data[:8] == b"\x89PNG\r\n\x1a\n":
        return struct.unpack(">II", data[16:24])
    if data[:2] == b"\xff\xd8":
        i = 2
        while i + 9 < len(data):
            if data[i] != 0xFF:
                raise ValueError("a JPEG without its frame header")
            marker, length = data[i + 1], struct.unpack(">H", data[i + 2:i + 4])[0]
            if 0xC0 <= marker <= 0xCF and marker not in (0xC4, 0xC8, 0xCC):       # a start of frame
                h, w = struct.unpack(">HH", data[i + 5:i + 9])
                return w, h
            i += 2 + length
    raise ValueError("neither a PNG nor a JPEG")


@dataclass(frozen=True)
class Part:
    box: tuple[int, int, int, int]   # left, top, right, bottom in the picture's pixels (right and bottom exclusive)
    url: str                         # the part as a PNG data URL


def pixels_of(url: str) -> np.ndarray:
    """A data URL's picture as an RGB array (height, width, 3)."""
    with Image.open(io.BytesIO(base64.b64decode(url.partition(",")[2]))) as im:
        return np.asarray(im.convert("RGB"))


GLANCE = 8         # a glance at the screen: its picture shrunk this many times each way, in grey
GLANCE_DIFF = 24   # a glance's pixel differs when its grey moved by more than this
GLANCE_SAME = 0.001  # two glances show the same screen when fewer than this share of their pixels differ


def glance(picture: str) -> np.ndarray:
    """A screen picture (a data URL, or the path of its file) shrunk GLANCE times each way, in grey: enough to tell
    whether the screen came back to where it was (a JPEG decodes straight at that size)."""
    raw = base64.b64decode(picture.partition(",")[2]) if picture.startswith("data:") else open(picture, "rb").read()
    with Image.open(io.BytesIO(raw)) as im:
        size = (max(1, im.width // GLANCE), max(1, im.height // GLANCE))
        im.draft("L", size)
        return np.asarray(im.convert("L").resize(size), dtype=np.uint8)


def same_screen(a: np.ndarray | None, b: np.ndarray | None) -> bool:
    """Whether two glances show the same screen: a blinking caret or the clock's digits do not tell them apart, a
    tile moved in a game or a menu opened does. Unknown (None) counts as the same."""
    if a is None or b is None:
        return True
    if a.shape != b.shape:
        return False
    return float((np.abs(a.astype(np.int16) - b) > GLANCE_DIFF).mean()) < GLANCE_SAME


def png_bytes(pixels: np.ndarray) -> bytes:
    """An RGB array as a PNG: lossless, quick to write."""
    out = io.BytesIO()
    Image.fromarray(pixels).save(out, format="PNG", compress_level=1)
    return out.getvalue()


def jpeg_bytes(pixels: np.ndarray) -> bytes:
    """An RGB array as a JPEG the way the agents write theirs: quality 95, no chroma subsampling."""
    out = io.BytesIO()
    Image.fromarray(pixels).save(out, format="JPEG", quality=95, subsampling=0)
    return out.getvalue()


def png_url(pixels: np.ndarray) -> str:
    """An RGB array as a PNG data URL: lossless, so the part shows exactly the pixels it was cut from."""
    return "data:image/png;base64," + base64.b64encode(png_bytes(pixels)).decode()


def shrunk(url: str, width: int) -> str:
    """A picture (data URL) shrunk to `width` pixels wide as a JPEG data URL, resampled as Qwen's processor does and
    written as the agent writes its JPEGs (quality 95, no chroma subsampling); the same picture in gives the same
    bytes out. A picture no wider than `width` comes back as it is."""
    with Image.open(io.BytesIO(base64.b64decode(url.partition(",")[2]))) as im:
        w, h = im.size
        if w <= width:
            return url
        small = im.convert("RGB").resize((width, round(h * width / w)), Image.BICUBIC)
    return "data:image/jpeg;base64," + base64.b64encode(jpeg_bytes(np.asarray(small))).decode()


def enlarged(url: str, box: tuple[int, int, int, int], side: int, most: float = 4.0) -> str:
    """Part of a picture (data URL; `box`: left, top, right, bottom in its pixels) as a JPEG data URL, resized until
    its longer side is `side` pixels, or `most` times its own size when that comes first."""
    with Image.open(io.BytesIO(base64.b64decode(url.partition(",")[2]))) as im:
        part = im.convert("RGB").crop(box)
    w, h = part.size
    k = min(side / max(w, h), most)
    if k != 1:
        part = part.resize((max(1, round(w * k)), max(1, round(h * k))), Image.LANCZOS)
    return "data:image/jpeg;base64," + base64.b64encode(jpeg_bytes(np.asarray(part))).decode()


def changed(before: np.ndarray, after: np.ndarray) -> np.ndarray:
    """Which squares differ in any pixel, as a boolean grid; a partial last row or column counts as a square."""
    h, w, c = after.shape
    gh, gw = -(-h // TILE), -(-w // TILE)
    d = np.zeros((gh * TILE, gw * TILE * c), bool)
    d[:h, :w * c] = (before != after).reshape(h, w * c)
    return d.reshape(gh, TILE, gw, TILE * c).any(axis=(1, 3))


def _cut(data: bytes, parts: list[int] | None) -> list[bytes]:
    """Bytes holding several pictures one after another, cut apart by their lengths (one picture: no lengths)."""
    if not parts:
        return [data]
    ends = np.cumsum(parts).tolist()
    if ends[-1] != len(data):
        raise ValueError(f"parts add up to {ends[-1]} bytes, {len(data)} came")
    return [data[a:b] for a, b in zip([0] + ends[:-1], ends)]


def _rgb(data: bytes) -> np.ndarray:
    """A picture's bytes (PNG, WebP, JPEG) as an RGB array."""
    with Image.open(io.BytesIO(data)) as im:
        return np.asarray(im.convert("RGB"))


class Canvas:
    """The screen as an agent last sent it in squares (the Mac agent's /observe?tiles=1, client/mac/Tiles.swift), kept
    whole and padded to whole squares, so the squares that changed since can be put back in. `frame` names that
    picture to the agent, the base for the next (0: none yet, which gets every square)."""

    def __init__(self) -> None:
        self.frame = 0
        self._pixels: np.ndarray | None = None
        self._size = (0, 0)

    def put(self, answer: dict, strip: bytes) -> np.ndarray:
        """The picture an answer in squares makes, as an RGB array: its squares (`strip`, a picture of them side by
        side, as many to a row as the picture has columns) put into the picture before. The answer's "tiles" lists
        them row by row ("all": every one), "size" is the picture's [width, height], "frame" its name; "parts",
        when there, the lengths of the bands across the strip that its bytes hold one after another."""
        w, h = answer["size"]
        gw, gh = -(-w // TILE), -(-h // TILE)
        tiles = answer["tiles"]
        if tiles == "all":
            self._pixels = np.zeros((gh * TILE, gw * TILE, 3), np.uint8)
            tiles = range(gw * gh)
        elif (self._pixels is None or self._pixels.shape[:2] != (gh * TILE, gw * TILE)
              or answer.get("base", self.frame) != self.frame):
            self.frame = 0
            raise ValueError("squares came for a picture this canvas does not hold")
        if len(tiles):
            s = np.concatenate([_rgb(b) for b in _cut(strip, answer.get("parts"))])
            rows, cols = s.shape[0] // TILE, s.shape[1] // TILE
            squares = s.reshape(rows, TILE, cols, TILE, 3).swapaxes(1, 2).reshape(rows * cols, TILE, TILE, 3)
            at = np.asarray(tiles)
            self._pixels.reshape(gh, TILE, gw, TILE, 3).swapaxes(1, 2)[at // gw, at % gw] = squares[:len(at)]
        self.frame = int(answer["frame"])
        self._size = (w, h)
        return self._pixels[:h, :w]

    def pixels(self) -> np.ndarray:
        """The picture as it now stands, an RGB array (a view: copy it to keep it)."""
        w, h = self._size
        return self._pixels[:h, :w]


def _groups(grid: np.ndarray) -> list[tuple[int, int, int, int]]:
    """Boxes in squares (left, top, right, bottom, exclusive) around the changed squares with a margin of one:
    squares whose margins meet share a box."""
    gh, gw = grid.shape
    grown = np.zeros_like(grid)
    for dy in (-1, 0, 1):
        for dx in (-1, 0, 1):
            src = grid[max(0, -dy):gh - max(0, dy), max(0, -dx):gw - max(0, dx)]
            grown[max(0, dy):gh - max(0, -dy), max(0, dx):gw - max(0, -dx)] |= src
    seen = np.zeros_like(grown)
    out = []
    for y0, x0 in zip(*np.nonzero(grown)):
        if seen[y0, x0]:
            continue
        seen[y0, x0] = True
        stack, box = [(y0, x0)], [x0, y0, x0 + 1, y0 + 1]
        while stack:
            y, x = stack.pop()
            box = [min(box[0], x), min(box[1], y), max(box[2], x + 1), max(box[3], y + 1)]
            for ny in (y - 1, y, y + 1):
                for nx in (x - 1, x, x + 1):
                    if 0 <= ny < gh and 0 <= nx < gw and grown[ny, nx] and not seen[ny, nx]:
                        seen[ny, nx] = True
                        stack.append((ny, nx))
        out.append(tuple(int(v) for v in box))
    return out


def _widen(lo: int, hi: int, least: int, limit: int) -> tuple[int, int]:
    """The span [lo, hi) grown evenly to at least `least` pixels, in whole squares, kept within [0, limit)."""
    while hi - lo < least and (lo > 0 or hi < limit):
        lo, hi = max(0, lo - TILE), min(limit, hi + TILE)
    return lo, hi


def boxes(grid: np.ndarray, width: int, height: int) -> list[tuple[int, int, int, int]]:
    """Pixel boxes around the changed squares: each group with its margin, grown to at least MIN_SIDE a side
    within the picture, and boxes that then overlap joined into one."""
    found = []
    for l, t, r, b in _groups(grid):
        x0, x1 = _widen(l * TILE, min(r * TILE, width), MIN_SIDE, width)
        y0, y1 = _widen(t * TILE, min(b * TILE, height), MIN_SIDE, height)
        found.append((x0, y0, x1, y1))
    joined = True
    while joined:
        joined = False
        for i in range(len(found)):
            for j in range(i + 1, len(found)):
                a, c = found[i], found[j]
                if a[0] < c[2] and c[0] < a[2] and a[1] < c[3] and c[1] < a[3]:
                    found[i] = (min(a[0], c[0]), min(a[1], c[1]), max(a[2], c[2]), max(a[3], c[3]))
                    del found[j]
                    joined = True
                    break
            if joined:
                break
    return sorted(found, key=lambda b: (b[1], b[0]))


def changed_parts(before: np.ndarray | None, after: np.ndarray, most: float) -> list[Part] | None:
    """The parts of `after` that differ from `before`, each a picture of its own; [] when nothing changed. None
    when the whole picture should go: no picture before, a different size, more than MOST_PARTS parts, or parts
    covering more than `most` of the screen."""
    if before is None or before.shape != after.shape:
        return None
    h, w = after.shape[:2]
    grid = changed(before, after)
    if grid.sum() * TILE * TILE > most * w * h:
        return None                        # the squares alone cover too much: no need to cut
    found = boxes(grid, w, h)
    if len(found) > MOST_PARTS or sum((r - l) * (b - t) for l, t, r, b in found) > most * w * h:
        return None
    return [Part(box, png_url(np.ascontiguousarray(after[box[1]:box[3], box[0]:box[2]]))) for box in found]
