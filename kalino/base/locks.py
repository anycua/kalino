"""A lock on a file that one process holds at a time, on every system: flock on a Mac and Linux, msvcrt.locking on
Windows (which locks the file's first byte, the same for every process that locks it). It ends when the file is
closed."""
from __future__ import annotations

import time
from typing import IO

try:
    import fcntl
except ImportError:                     # Windows
    fcntl = None
try:
    import msvcrt
except ImportError:                     # a Mac and Linux
    msvcrt = None

RETRY = 0.05            # seconds between tries on Windows, which cannot wait for a lock as long as it takes


def hold(f: IO, wait: bool = True) -> None:
    """Hold the lock of `f`, a file open for writing or appending; raises OSError when `wait` is False and another
    process holds it."""
    if fcntl is not None:
        fcntl.flock(f, fcntl.LOCK_EX | (0 if wait else fcntl.LOCK_NB))
        return
    f.seek(0)
    while True:
        try:
            msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
            return
        except OSError:
            if not wait:
                raise
            time.sleep(RETRY)
