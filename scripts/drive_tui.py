#!/usr/bin/env -S uv run --quiet --script
# /// script
# dependencies = ["pyte==0.8.2"]
# ///
"""Types keys into the real search screen and prints what it shows.

    scripts/drive_tui.py DATA_DIR KEY...

Keys are text, or UP, DOWN, TAB, BACKTAB, ESC, ENTER, OPT-UP, OPT-DOWN, or PASTE:text.
Browser tabs are never read (ROVE_NO_TABS), so no macOS permission prompts appear.
ENTER opens the selected file, so press it only on the demo folder.
"""

import fcntl
import os
import pty
import select
import struct
import sys
import termios
import time
from pathlib import Path

import pyte

COLUMNS, ROWS = 120, 34
SPECIAL = {
    "UP": b"\x1b[A",
    "DOWN": b"\x1b[B",
    "TAB": b"\t",
    "BACKTAB": b"\x1b[Z",
    "ESC": b"\x1b",
    "ENTER": b"\r",
    "OPT-UP": b"\x1b[1;3A",
    "OPT-DOWN": b"\x1b[1;3B",
}


def main() -> None:
    data_dir, *keys = sys.argv[1:]
    binary = Path(__file__).resolve().parent.parent / "target/release/rove"
    screen = pyte.Screen(COLUMNS, ROWS)
    stream = pyte.ByteStream(screen)
    pid, fd = pty.fork()
    if pid == 0:
        os.environ |= {"TERM": "xterm-256color", "ROVE_NO_TABS": "1"}
        os.execv(binary, [binary, "--data-dir", data_dir, "tui"])
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLUMNS, 0, 0))

    def pump(seconds: float) -> None:
        end = time.time() + seconds
        while time.time() < end:
            if select.select([fd], [], [], 0.05)[0]:
                try:
                    stream.feed(os.read(fd, 65536))
                except OSError:
                    return

    pump(0.8)
    for key in keys:
        if key in SPECIAL:
            chunks = [SPECIAL[key]]
        elif key.startswith("PASTE:"):
            chunks = [b"\x1b[200~" + key[6:].encode() + b"\x1b[201~"]
        else:
            chunks = [bytes([b]) for b in key.encode()]
        for chunk in chunks:
            os.write(fd, chunk)
            pump(0.03)
        pump(0.6)
    print("\n".join(line.rstrip() for line in screen.display))
    os.write(fd, b"\x03")
    pump(0.3)
    os.waitpid(pid, 0)


if __name__ == "__main__":
    main()
