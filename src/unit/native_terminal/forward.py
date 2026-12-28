"""Interactive pane fixture for a forwarded native attachment.

Echoes keys, focus, bracketed paste, SGR mouse and resizes as visible markers in a scroll
region below a fixed graphics area, and runs numbered commands (cmd-<n> files next to this
script) that issue host queries or emit graphics and effects. Every marker starts with a
running sequence number ("<seq>:"), so a test can tell fresh output from a repeat, and each
command's markers also carry the command's number.
"""
import base64
import fcntl
import os
from pathlib import Path
import re
import select
import signal
import struct
import termios
import time
import tty
import zlib

root = Path(__file__).parent
TOP = 10  # Input and size markers scroll below the fixed scene.
resized = False
pending = b""
sequence = 0
reported = None


def out(data):
    os.write(1, data.encode() if isinstance(data, str) else data)


def size():
    return struct.unpack("HHHH", fcntl.ioctl(1, termios.TIOCGWINSZ, bytes(8)))


def mark(text, *, prefix="\r\n"):
    global sequence
    sequence += 1
    out(f"{prefix}{sequence:04}:{text}")


def on_winch(*_):
    global resized
    resized = True


def park(rows=None):
    """Reset the scrolling markers below the scene.

    A shrink removes unused rows at the bottom first. Text in the last row makes it scroll rows
    off the top, together with the scene, instead.
    """
    if rows is None:
        rows = size()[0]
    out(f"\033[{TOP};{rows}r\033[{TOP};1H\033[J\033[{rows};1H-\033[{TOP};1H")


def report_size():
    """Report a changed size. Repeated signals for one size must not erase later markers."""
    global reported
    current = size()
    if current == reported:
        return
    reported = current
    rows, cols, width, height = current
    park(rows)
    mark(f"SIZE-{rows}x{cols}-{width}x{height}")


def read_input(timeout):
    global pending
    ready, _, _ = select.select([0], [], [], timeout)
    if ready:
        pending += os.read(0, 65536)


def reply(pattern, query, label):
    """Write `query` and wait for a reply matching `pattern` (bytes), or none."""
    global pending
    out(query)
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        found = re.search(pattern, pending, re.S)
        if found:
            pending = pending[:found.start()] + pending[found.end():]
            mark(f"{label}-{found.group(0).hex()}")
            return
        read_input(0.05)
    mark(f"{label}-NONE")


def transmit(n, width, height, params):
    rgba = bytes((n % 256, 72, 13, 255)) * (width * height)
    payload = base64.b64encode(zlib.compress(rgba, 1))
    for start in range(0, len(payload), 4096):
        more = int(start + 4096 < len(payload))
        head = f"a=T,f=32,s={width},v={height},{params}C=1,o=z," if start == 0 else ""
        out(f"\033_G{head}q=2,m={more};".encode() + payload[start:start + 4096] + b"\033\\")


def run(n, command):
    if command == "reply":
        # The queries the pane grid forwards to the host: cell size, then text area size.
        reply(rb"\033\[6;\d+;\d+t", "\033[16t", f"REPLY16-{n}")
        reply(rb"\033\[4;\d+;\d+t", "\033[14t", f"REPLY14-{n}")
    elif command == "clip":
        reply(rb"\033\]52;[^\007\033]*(\007|\033\\)", "\033]52;c;?\007", f"CLIP-{n}")
    elif command == "scene":
        # A Kitty image with an explicit placement and a Sixel low in the fixed area, where
        # a few rows scrolled off the top by a shrink still leave them on screen.
        out("\0337\033[6;3H")
        transmit(1, 32, 32, "i=1,p=1,")
        out("\033[6;30H\033P0;1q#1;2;100;0;0#1" + "-".join(["!32~"] * 6) + "\033\\")
        # Resize reports clear from TOP even when only the pixels change.
        mark(f"SCENE-{n}", prefix=f"\033[{TOP - 1};1H")
        out("\0338")
    elif command == "effects":
        out("\007")
        mark(f"BELL-{n}")
        out("\033]9;forwarded-note\007")
        mark(f"NOTE-{n}")
        copied = base64.b64encode(b"forwarded-copy").decode()
        out(f"\033]52;c;{copied}\007")
        mark(f"COPY-{n}")
    elif command == "park":
        park()
        mark(f"PARKED-{n}")


def consume():
    """Turn complete input sequences into markers, keeping a partial one pending."""
    global pending
    while pending:
        if pending.startswith(b"\033[200~"):
            end = pending.find(b"\033[201~")
            if end < 0:
                return
            mark("PASTE-" + pending[6:end].decode(errors="replace"))
            pending = pending[end + 6:]
            continue
        found = re.match(rb"\033\[<(\d+);(\d+);(\d+)([Mm])", pending)
        if found:
            button, col, row, kind = found.groups()
            label = "MOUSE" if kind == b"M" else "MOUSE-UP"
            mark(f"{label}-{button.decode()}-{row.decode()}-{col.decode()}")
            pending = pending[found.end():]
            continue
        # A three-digit column can split a mouse event past the short
        # escape-sequence check below. Keep an incomplete report together.
        if re.fullmatch(rb"\033\[<\d*(?:;\d*){0,2}", pending):
            return
        if pending.startswith((b"\033[I", b"\033[O")):
            mark("FOCUS-IN" if pending[2:3] == b"I" else "FOCUS-OUT")
            pending = pending[3:]
            continue
        if pending.startswith(b"\033") and len(pending) < 8 and not re.search(rb"[A-Za-z~]", pending[1:]):
            return  # An escape sequence still arriving.
        run_end = 1
        while run_end < len(pending) and pending[run_end:run_end + 1] != b"\033":
            run_end += 1
        mark("KEY-" + pending[:run_end].hex())
        pending = pending[run_end:]


def main():
    global resized
    tty.setraw(0)
    signal.signal(signal.SIGWINCH, on_winch)
    # Focus reporting, bracketed paste and SGR mouse reporting.
    out("\033[?1004h\033[?2004h\033[?1000h\033[?1006h\033[2J")
    report_size()
    mark("READY")
    deadline = time.monotonic() + 600
    done = 0
    while time.monotonic() < deadline:
        if resized:
            resized = False
            report_size()
        command = root / f"cmd-{done + 1}"
        if command.exists():
            done += 1
            run(done, command.read_text().strip())
            continue
        try:
            read_input(0.02)
        except InterruptedError:
            continue
        consume()


if __name__ == "__main__":
    main()
