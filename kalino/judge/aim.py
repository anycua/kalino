"""Where a click goes that names what it clicks: onto the thing of that name near its point, when the point misses
it. The things are read from the desktop's accessibility tree (their text, title or description, and frame); no
picture is read."""
from __future__ import annotations

from collections.abc import Sequence

from ..base.protocol import Element

# How far a click that names what it clicks may be moved onto the thing of that name, as a share of the screen's width
# (12-21, the Mac: DeepSeek clicked 70 points over a page's "next page" button three times, and in the gap between
# two sort tabs; 4% of that 2304-point screen is 92 points).
REACH = 0.04


def _spelled(text: str) -> str:
    return " ".join(text.split()).casefold()


def reads_as(name: str, e: Element) -> bool:
    """Whether a control's label or value reads as the name a click gave what it clicks: the same, spaces and case
    aside, or one holding the other where the shorter is at least two letters and a third of the longer."""
    n = _spelled(name)
    for t in (_spelled(e.label), _spelled(e.value)):
        if not n or not t:
            continue
        short, long = sorted((n, t), key=len)
        if t == n or (len(short) >= 2 and short in long and 3 * len(short) >= len(long)):
            return True
    return False


def aim(x: float, y: float, name: str, near: Sequence[Element], reach: float) -> tuple[int, int, Element] | None:
    """Where a click at (x, y) that names what it clicks goes instead: the middle of the one thing within `reach`
    that reads as the name (one read twice, a button and its text, counts once, as the smaller). None where the point
    lies on such a thing already, or none lies within reach, or another of that name lies not half as far again."""
    found = sorted((e for e in near if e.frame is not None and e.frame.w > 0 and e.frame.h > 0 and reads_as(name, e)),
                   key=lambda e: e.frame.w * e.frame.h)
    kept: list[Element] = []
    for e in found:
        if not any(e.frame.overlaps(k.frame) for k in kept):
            kept.append(e)
    if not kept:
        return None
    if any(e.frame.contains(x, y) for e in found):
        return None
    ranked = sorted((e.frame.distance(x, y), i) for i, e in enumerate(kept))
    d, i = ranked[0]
    if d > reach or (len(ranked) > 1 and ranked[1][0] < 1.5 * d):
        return None
    cx, cy = kept[i].frame.center()
    return round(cx), round(cy), kept[i]
